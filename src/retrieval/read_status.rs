//! Sets or clears the `\Seen` flag of one message, then reads it back.

use super::errors::{failure, ErrorCode, Result};
use super::gateway::Budgets;
use super::identifiers::{decode_message_reference, MessageReference};
use super::imap_gateway::open;
use super::imap_operation::{ImapOperation, ImapOptions};
use super::schemas::{success, validate, READ_STATUS_INPUT};
use crate::config::AccountConfigRepository;
use crate::imap::Session;
use crate::operation::{begin, CancellationToken, MAX_TIMEOUT_MS};
use serde_json::{json, Value};

pub struct ReadStatusService {
    repository: AccountConfigRepository,
    imap: ImapOptions,
}

async fn change(session: &mut Session, reference: &MessageReference, read: bool) -> Result<()> {
    let (mailbox, uid_validity) = open(session, &reference.folder, false).await?;
    reference.assert_mailbox(&reference.account, &mailbox.path, uid_validity.into())?;
    if mailbox.read_only == Some(true) {
        return Err(ErrorCode::CapabilityDisabled);
    }
    if !session.set_seen(&mailbox, reference.uid, read).await? {
        return Err(ErrorCode::NetworkError);
    }
    // UID STORE can succeed even when the message no longer exists.
    let row = session.fetch_one(reference.uid, "(UID FLAGS)").await?.ok_or(ErrorCode::MessageNotFound)?;
    let flags = row.flags.ok_or(ErrorCode::NetworkError)?;
    let is_read = flags.iter().any(|flag| flag.eq_ignore_ascii_case("\\Seen"));
    (is_read == read).then_some(()).ok_or(ErrorCode::NetworkError)
}

impl ReadStatusService {
    pub fn new(repository: AccountConfigRepository) -> Self {
        Self::with(repository, ImapOptions::default())
    }
    pub fn with(repository: AccountConfigRepository, imap: ImapOptions) -> Self {
        Self { repository, imap }
    }
    pub async fn set(&self, input: &Value, read: bool, cancel: &CancellationToken) -> Value {
        self.run(input, read, cancel).await.map_or_else(failure, success)
    }
    async fn run(&self, input: &Value, read: bool, cancel: &CancellationToken) -> Result<Value> {
        let request = validate(&READ_STATUS_INPUT, input)?;
        let (id, account) =
            (request["id"].as_str().unwrap_or_default(), request["account"].as_str().unwrap_or_default());
        let reference = decode_message_reference(id, account)?;
        let context = begin(cancel, request["timeoutMs"].as_u64().unwrap_or_default(), MAX_TIMEOUT_MS)?;
        context.check()?;
        let config = self.repository.read()?;
        let account = config.find(account).ok_or(ErrorCode::AccountNotConfigured)?;
        if account.imap().is_none_or(|profile| profile.allow_read_status != Some(true)) {
            return Err(ErrorCode::CapabilityDisabled);
        }
        let imap = ImapOperation::new(account, self.imap.clone())?;
        imap.run(&context, &Budgets::default(), async |session| change(session, &reference, read).await).await?;
        Ok(json!({ "account": account.id, "id": id, "read": read }))
    }
}
