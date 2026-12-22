use super::schemas::{MOVE_CLAIM, MOVE_RECEIPT};
use crate::config::files::{is_active, publish_record, read_bounded, RECORD_BYTE_LIMIT};
use crate::retrieval::errors::{ErrorCode, Result};
use crate::schema::Schema;
use crate::submission::journal::record_name;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn read(path: &Path, schema: &Schema) -> Result<Option<(Value, i64)>> {
    let Some(file) = read_bounded(path, RECORD_BYTE_LIMIT)? else { return Ok(None) };
    let value = serde_json::from_str(&file.text).map_err(|_| ErrorCode::InvalidConfig)?;
    Ok(Some((schema.parse(&value).map_err(|_| ErrorCode::InvalidConfig)?, file.modified_ms)))
}
fn with_account(value: &Value, account: &str) -> Value {
    let mut value = value.clone();
    value["account"] = account.into();
    value
}

/// One move request. `history` names the stored records; receipts carry the requested account.
pub struct MoveJournal {
    path: PathBuf,
    identity: Value,
    history: String,
}
impl MoveJournal {
    /// `identity` holds the account, message ID, request ID, and action.
    pub fn new(root: &Path, identity: Value, history: &str) -> Self {
        let request = identity["requestId"].as_str().unwrap_or_default();
        let path = root.join("moves").join(record_name(history, request));
        Self { path, identity, history: history.to_owned() }
    }
    fn result_path(&self) -> PathBuf {
        self.path.with_extension("result")
    }
    fn same(&self, record: &Value, keys: &[&str]) -> bool {
        keys.iter().all(|key| record[*key] == self.identity[*key])
    }

    pub async fn replay(&self) -> Result<Option<Value>> {
        let Some((claim, claimed_ms)) = read(&self.path, &MOVE_CLAIM)? else { return Ok(None) };
        if claim["account"] != *self.history || !self.same(&claim, &["requestId"]) {
            return Err(ErrorCode::InvalidConfig);
        }
        if !self.same(&claim, &["id", "action"]) {
            return Err(ErrorCode::RequestIdConflict);
        }
        let mut receipt = read(&self.result_path(), &MOVE_RECEIPT)?;
        if receipt.is_none() {
            // Claims are never rewritten, so the file's time is when the owner claimed.
            let running = is_active(claim["owner"].as_str().unwrap_or_default(), claimed_ms).await?;
            // The owner may have finished while its process was being inspected.
            receipt = read(&self.result_path(), &MOVE_RECEIPT)?;
            if receipt.is_none() {
                return Err(if running { ErrorCode::RequestInProgress } else { ErrorCode::MoveUnknown });
            }
        }
        let receipt = receipt.map(|(receipt, _)| receipt).unwrap_or_default();
        if receipt["account"] != *self.history || !self.same(&receipt, &["requestId", "action", "id"]) {
            return Err(ErrorCode::InvalidConfig);
        }
        Ok(Some(with_account(&receipt, self.identity["account"].as_str().unwrap_or_default())))
    }
    pub fn claim(&self, owner: &str) -> Result<bool> {
        let mut claim = with_account(&self.identity, &self.history);
        claim["owner"] = owner.into();
        publish_record(&self.path, &claim.to_string())
    }
    pub fn complete(&self, receipt: &Value) -> Result<()> {
        let receipt =
            MOVE_RECEIPT.parse(&with_account(receipt, &self.history)).map_err(|_| ErrorCode::InternalError)?;
        if !publish_record(&self.result_path(), &receipt.to_string())? {
            return Err(ErrorCode::InvalidConfig);
        }
        Ok(())
    }
}
