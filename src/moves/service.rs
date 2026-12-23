//! Moves one message to the server's archive or trash folder, at most once per request ID.

use super::journal::MoveJournal;
use super::schemas::{MOVE_IDENTITY, MOVE_INPUT};
use crate::accounts::model::Capability;
use crate::config::files::Owner;
use crate::config::AccountConfigRepository;
use crate::imap::{Folder, Session};
use crate::operation::{begin, CancellationToken, MAX_TIMEOUT_MS};
use crate::retrieval::errors::{failure, ErrorCode, Result};
use crate::retrieval::gateway::Budgets;
use crate::retrieval::identifiers::{decode_message_reference, encode_message_reference, MessageReference};
use crate::retrieval::imap_gateway::open;
use crate::retrieval::imap_operation::{ImapOperation, ImapOptions};
use crate::retrieval::schemas::{success, validate};
use crate::schema::js_length;
use serde_json::{json, Value};
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MoveAction {
    Archive,
    Trash,
}
impl MoveAction {
    pub fn name(self) -> &'static str {
        match self {
            MoveAction::Archive => "archive",
            MoveAction::Trash => "trash",
        }
    }
}

pub struct MoveService {
    repository: AccountConfigRepository,
    imap: ImapOptions,
}

/// The one selectable folder with the special use that the action needs.
fn destination(folders: Vec<Folder>, action: MoveAction) -> Result<String> {
    if folders.len() > Budgets::default().scanned_candidates {
        return Err(ErrorCode::BudgetExceeded);
    }
    let role = format!("\\{}", action.name());
    let mut matching = folders.into_iter().filter(|folder| {
        let has = |name: &str| folder.attributes.iter().any(|flag| flag.eq_ignore_ascii_case(name));
        has(&role) && !has("\\noselect") && !has("\\nonexistent")
    });
    let folder = matching.next().ok_or(ErrorCode::MailboxNotFound)?.path;
    if matching.next().is_some() {
        return Err(ErrorCode::DestinationAmbiguous);
    }
    if folder.is_empty() || js_length(&folder) > 1024 {
        return Err(ErrorCode::InvalidPayload);
    }
    Ok(folder)
}

/// One validated request.
struct Move<'a> {
    action: MoveAction,
    /// The account, message ID, request ID, and action. Receipts repeat it.
    identity: Value,
    reference: MessageReference,
    owner: &'a Owner,
    /// Set once the claim is on disk. Every later failure may have moved the message.
    claimed: &'a Cell<bool>,
}
impl Move<'_> {
    fn receipt(&self, folder: &str, destination_id: Option<&str>) -> Value {
        let mut receipt = self.identity.clone();
        receipt["folder"] = folder.into();
        receipt["destinationId"] = destination_id.into();
        receipt
    }
    async fn perform(&self, session: &mut Session, journal: &MoveJournal) -> Result<Value> {
        if !session.can_move() {
            return Err(ErrorCode::MoveUnsupported);
        }
        let folder = destination(session.list().await?, self.action)?;
        let reference = &self.reference;
        let (mailbox, uid_validity) = open(session, &reference.folder, false).await?;
        reference.assert_mailbox(&reference.account, &mailbox.path, uid_validity.into())?;
        if mailbox.read_only == Some(true) {
            return Err(ErrorCode::CapabilityDisabled);
        }
        if session.fetch_one(reference.uid, "(UID)").await?.is_none() {
            return Err(ErrorCode::MessageNotFound);
        }
        if !journal.claim(&self.owner.id)? {
            return journal.replay().await?.ok_or(ErrorCode::InvalidConfig);
        }
        self.claimed.set(true);
        if mailbox.path == folder {
            return Ok(self.receipt(&folder, self.identity["id"].as_str()));
        }
        let moved = session.move_message(reference.uid, &folder).await?.ok_or(ErrorCode::MoveUnknown)?;
        let destination_id = moved.and_then(|moved| {
            let (_, uid) = *moved.uids.iter().find(|(from, _)| *from == reference.uid)?;
            Some((moved.uid_validity, uid))
        });
        let destination_id = match destination_id {
            Some((uid_validity, uid)) if uid_validity > 0 && uid > 0 => {
                Some(encode_message_reference(&reference.account, &folder, uid_validity.into(), uid.into())?)
            }
            _ => None,
        };
        Ok(self.receipt(&folder, destination_id.as_deref()))
    }
}

impl MoveService {
    pub fn new(repository: AccountConfigRepository) -> Self {
        Self::with(repository, ImapOptions::default())
    }
    pub fn with(repository: AccountConfigRepository, imap: ImapOptions) -> Self {
        Self { repository, imap }
    }
    pub async fn move_message(&self, input: &Value, action: MoveAction, cancel: &CancellationToken) -> Value {
        let claimed = Cell::new(false);
        match self.run(input, action, cancel, &claimed).await {
            Ok(receipt) => success(receipt),
            Err(_) if claimed.get() => failure(ErrorCode::MoveUnknown),
            Err(code) => failure(code),
        }
    }
    async fn run(
        &self,
        input: &Value,
        action: MoveAction,
        cancel: &CancellationToken,
        claimed: &Cell<bool>,
    ) -> Result<Value> {
        let owner = Owner::begin();
        let request = validate(&MOVE_INPUT, input)?;
        let (id, account) = (&request["id"], &request["account"]);
        let identity =
            json!({ "account": account, "id": id, "requestId": request["requestId"], "action": action.name() });
        let identity = validate(&MOVE_IDENTITY, &identity)?;
        let account = account.as_str().unwrap_or_default();
        let reference = decode_message_reference(id.as_str().unwrap_or_default(), account)?;
        let context = begin(cancel, request["timeoutMs"].as_u64().unwrap_or_default(), MAX_TIMEOUT_MS)?;
        context.check()?;
        let config = self.repository.read()?;
        let account = config.find(account).ok_or(ErrorCode::AccountNotConfigured)?;
        let allowed = account.imap().is_some_and(|profile| profile.allow_moves == Some(true));
        if !allowed || !account.can(Capability::Read) {
            return Err(ErrorCode::CapabilityDisabled);
        }

        let journal = MoveJournal::new(&self.repository.root, identity.clone(), account.history_key());
        if let Some(receipt) = context.run(journal.replay()).await? {
            return Ok(receipt);
        }
        let task = Move { action, identity, reference, owner: &owner, claimed };
        let imap = ImapOperation::new(account, self.imap.clone())?;
        let perform = async |session: &mut Session| task.perform(session, &journal).await;
        let result = imap.run(&context, &Budgets::default(), perform).await;
        if claimed.get() {
            journal.complete(result.as_ref().map_err(|code| *code)?)?;
        } else if result.is_err() {
            // Another process may have completed the move during the checks above.
            if let Some(receipt) = journal.replay().await? {
                return Ok(receipt);
            }
        }
        result
    }
}
