//! Submission history. A claim and its terminal receipt each have an immutable, exclusively published file.

use super::schemas::validate_journal_record;
use crate::config::files::{is_active, publish_record, read_bounded, RECORD_BYTE_LIMIT};
use crate::js_date;
use crate::retrieval::errors::{ErrorCode, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}
/// The file name for one account's request. Neither part can be read back from it.
pub fn record_name(account: &str, request_id: &str) -> String {
    sha256_hex(json!([account, request_id]).to_string().as_bytes())
}
pub fn time_of(record: &Value, key: &str) -> i64 {
    record[key].as_str().and_then(js_date::parse_iso).unwrap_or_default()
}
fn in_flight(record: &Value) -> bool {
    record["state"] == "in_flight"
}

pub struct Claim {
    pub claimed: bool,
    pub record: Value,
}

/// Implementations must use cross-process atomic claims and durable, private writes.
#[async_trait(?Send)]
pub trait ExecutionJournal {
    /// Existing IDs return their record without overwriting it; the service checks requestHash.
    async fn claim(&self, record: &Value) -> Result<Claim>;
    /// Compares the owner and moves the record from in_flight to completed.
    async fn complete(&self, record: &Value, owner_id: &str) -> Result<()>;
    async fn get(&self, account: &str, request_id: &str) -> Result<Option<Value>>;
    /// Every record of the account claimed at or after the given time, including other processes'.
    async fn since(&self, account: &str, time: i64) -> Result<Vec<Value>>;
}

fn with_account(record: &Value, account: &str) -> Value {
    let mut record = record.clone();
    record["account"] = account.into();
    if record["state"] == "completed" {
        record["receipt"]["account"] = account.into();
    }
    record
}

/// One account's records: stored under its history name, reported under its current ID.
pub struct AccountHistory {
    pub journal: Rc<dyn ExecutionJournal>,
    pub account: String,
    pub history: String,
}
impl AccountHistory {
    pub async fn get(&self, request_id: &str) -> Result<Option<Value>> {
        let record = self.journal.get(&self.history, request_id).await?;
        Ok(record.map(|record| with_account(&record, &self.account)))
    }
    pub async fn since(&self, time: i64) -> Result<Vec<Value>> {
        self.journal.since(&self.history, time).await
    }
    pub async fn claim(&self, record: &Value) -> Result<Claim> {
        let result = self.journal.claim(&with_account(record, &self.history)).await?;
        Ok(Claim { claimed: result.claimed, record: with_account(&result.record, &self.account) })
    }
    pub async fn complete(&self, record: &Value, owner_id: &str) -> Result<()> {
        self.journal.complete(&with_account(record, &self.history), owner_id).await
    }
}

/// The completed form of a claim whose outcome nobody can vouch for.
pub fn uncertain(claim: &Value) -> Value {
    let completed_at = js_date::to_iso(js_date::now().max(time_of(claim, "startedAt")));
    let mut record = claim.clone();
    if let Some(fields) = record.as_object_mut() {
        fields.shift_remove("ownerId");
        fields.shift_remove("recipients");
    }
    record["updatedAt"] = completed_at.clone().into();
    record["state"] = "completed".into();
    record["receipt"] = json!({
        "account": claim["account"], "requestId": claim["requestId"], "messageId": claim["messageId"], "providerId": null,
        "startedAt": claim["startedAt"], "completedAt": completed_at, "sentCopy": "none", "outcome": "unknown",
        "accepted": [], "rejected": [], "unknown": claim["recipients"],
    });
    record
}

pub struct FileExecutionJournal {
    dir: PathBuf,
}
fn read(path: &Path) -> Result<Option<Value>> {
    let Some(file) = read_bounded(path, RECORD_BYTE_LIMIT)? else { return Ok(None) };
    let value = serde_json::from_str(&file.text).map_err(|_| ErrorCode::InvalidConfig)?;
    validate_journal_record(&value).map(Some).map_err(|_| ErrorCode::InvalidConfig)
}
fn publish(path: &Path, record: &Value) -> Result<bool> {
    publish_record(path, &validate_journal_record(record)?.to_string())
}
fn result_path(path: &Path) -> PathBuf {
    path.with_extension("result")
}
impl FileExecutionJournal {
    pub fn new(root: &Path) -> Self {
        Self { dir: root.join("requests") }
    }
    fn path(&self, account: &str, id: &str) -> PathBuf {
        self.dir.join(record_name(account, id))
    }
}
#[async_trait(?Send)]
impl ExecutionJournal for FileExecutionJournal {
    async fn get(&self, account: &str, request_id: &str) -> Result<Option<Value>> {
        let path = self.path(account, request_id);
        let Some(claim) = read(&path)? else { return Ok(None) };
        let owned = |record: &Value| record["account"] == *account && record["requestId"] == *request_id;
        if !in_flight(&claim) || !owned(&claim) {
            return Err(ErrorCode::InvalidConfig);
        }
        if let Some(done) = read(&result_path(&path))? {
            let matches = ["requestHash", "messageId"].iter().all(|key| done[*key] == claim[*key]);
            if in_flight(&done) || !matches || !owned(&done) {
                return Err(ErrorCode::InvalidConfig);
            }
            return Ok(Some(done));
        }
        if is_active(claim["ownerId"].as_str().unwrap_or_default(), time_of(&claim, "startedAt")).await? {
            // The owner may have finished while its process was being inspected.
            return Ok(Some(read(&result_path(&path))?.unwrap_or(claim)));
        }
        publish(&result_path(&path), &uncertain(&claim))?;
        read(&result_path(&path))
    }
    async fn since(&self, account: &str, time: i64) -> Result<Vec<Value>> {
        let invalid = |_| ErrorCode::InvalidConfig;
        let names = match fs::read_dir(&self.dir) {
            Ok(names) => names,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(vec![]),
            Err(_) => return Err(ErrorCode::InvalidConfig),
        };
        let mut records = vec![];
        for entry in names {
            let name = entry.map_err(invalid)?.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.len() != 64 || !name.bytes().all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9')) {
                continue;
            }
            let path = self.dir.join(name);
            // Claims are never rewritten, so an old file cannot hold a recent claim.
            let stat = fs::symlink_metadata(&path).map_err(invalid)?;
            if stat.mtime() * 1000 + stat.mtime_nsec() / 1_000_000 < time {
                continue;
            }
            let Some(claim) = read(&path)? else { continue };
            if claim["account"] != *account || time_of(&claim, "startedAt") < time {
                continue;
            }
            records.push(read(&result_path(&path))?.unwrap_or(claim));
        }
        Ok(records)
    }
    async fn claim(&self, record: &Value) -> Result<Claim> {
        let (account, id) =
            (record["account"].as_str().unwrap_or_default(), record["requestId"].as_str().unwrap_or_default());
        if publish(&self.path(account, id), record)? {
            return Ok(Claim { claimed: true, record: record.clone() });
        }
        let existing = self.get(account, id).await?.ok_or(ErrorCode::InvalidConfig)?;
        Ok(Claim { claimed: false, record: existing })
    }
    async fn complete(&self, record: &Value, owner_id: &str) -> Result<()> {
        let path =
            self.path(record["account"].as_str().unwrap_or_default(), record["requestId"].as_str().unwrap_or_default());
        let claim = read(&path)?.unwrap_or_default();
        if !in_flight(&claim)
            || claim["ownerId"] != *owner_id
            || claim["requestHash"] != record["requestHash"]
            || !publish(&result_path(&path), record)?
        {
            return Err(ErrorCode::InvalidConfig);
        }
        Ok(())
    }
}
