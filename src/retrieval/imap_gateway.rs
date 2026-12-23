//! Read-only IMAP retrieval. Every mailbox is opened with EXAMINE, and every request uses one
//! connection that lasts no longer than the request.

use super::body::{by_uid, prefetch, read_body, BodyError};
use super::errors::{ErrorCode, Result};
use super::gateway::{BodyFormat, Budgets, GetRequest, RetrievalGateway};
use super::identifiers::{decode_message_reference, encode_search_cursor, Continuation, SearchCursor, SearchRequest};
use super::imap_metadata::{matches_query, metadata, Identity, METADATA_ITEMS};
use super::imap_operation::{ImapOperation, ImapOptions};
use super::schemas::{mailbox_result, FOLDER};
use crate::accounts::model::Account;
use crate::imap::message::{Part, Row};
use crate::imap::{Error, Mailbox, Session};
use crate::operation::Context;
use async_trait::async_trait;
use serde_json::{json, Value};

/// One SEARCH can then return at most this many UIDs, however full the mailbox is.
const UID_WINDOW: u32 = 1000;
const NOT_FOUND: &str = "MESSAGE_NOT_FOUND";
const PARSE_FAILED: &str = "MESSAGE_PARSE_FAILED";

pub struct ImapGateway(ImapOperation);
impl ImapGateway {
    pub fn new(account: &Account, options: ImapOptions) -> Result<Self> {
        ImapOperation::new(account, options).map(Self)
    }
}

/// Opens a folder and returns its UIDVALIDITY with it.
pub async fn open(session: &mut Session, folder: &str, read_only: bool) -> Result<(Mailbox, u32)> {
    let mailbox = session.open(folder, read_only).await.map_err(|error| match error {
        Error::Refused(Some(code)) if code == "NONEXISTENT" => ErrorCode::MailboxNotFound,
        error => error.into(),
    })?;
    let valid = mailbox.uid_validity.and_then(|validity| u32::try_from(validity).ok()).filter(|validity| *validity > 0);
    let uid_validity = valid.ok_or(ErrorCode::NetworkError)?;
    Ok((mailbox, uid_validity))
}
async fn examine(session: &mut Session, folder: &str) -> Result<(Mailbox, u32)> {
    let (mailbox, uid_validity) = open(session, folder, true).await?;
    if mailbox.read_only != Some(true) {
        return Err(ErrorCode::NetworkError);
    }
    Ok((mailbox, uid_validity))
}

enum Scanned {
    Match(Value, Box<Part>),
    Excluded,
    Failed(&'static str),
}
fn scan(row: Option<Row>, identity: &Identity, request: &SearchRequest) -> Scanned {
    let Some(mut row) = row else { return Scanned::Failed(NOT_FOUND) };
    let Some(message) = metadata(&row, identity) else { return Scanned::Failed(PARSE_FAILED) };
    if matches_query(&message, &request.query) {
        Scanned::Match(message, Box::new(row.structure.take().unwrap_or_default()))
    } else {
        Scanned::Excluded
    }
}

/// A page while it is being filled.
struct Page<'a> {
    request: &'a SearchRequest,
    identity: Identity,
    budgets: &'a Budgets,
    /// Fixed by the first page, so that later arrivals cannot shift what follows.
    upper_bound: u32,
    messages: Vec<Value>,
    warnings: Vec<Value>,
}
impl Page<'_> {
    fn is_full(&self) -> bool {
        self.messages.len() == self.request.limit
    }
    fn warn(&mut self, uid: u32, code: &str) -> Result<()> {
        self.warnings.push(json!({ "id": self.identity.reference(uid)?, "code": code }));
        Ok(())
    }
    /// The result so far. A page that ends above UID 1 can be continued from there.
    fn result(&self, last_scanned_uid: Option<u32>) -> Result<Value> {
        let cursor = match last_scanned_uid.filter(|uid| *uid > 1) {
            Some(last_scanned_uid) => Some(encode_search_cursor(&SearchCursor {
                account: self.identity.account.clone(),
                folder: self.identity.folder.clone(),
                uid_validity: self.identity.uid_validity,
                query: self.request.query.clone(),
                initial_uid_upper_bound: self.upper_bound,
                last_scanned_uid,
            })?),
            None => None,
        };
        let data = json!({ "messages": self.messages, "nextCursor": cursor, "hasMore": cursor.is_some() });
        let result = mailbox_result(data, self.warnings.clone());
        self.budgets.check_result(&result)?;
        Ok(result)
    }
}

async fn search(session: &mut Session, request: &SearchRequest, context: &Context, budgets: &Budgets) -> Result<Value> {
    let (mailbox, uid_validity) = examine(session, &request.folder).await?;
    let identity = Identity { account: request.account.clone(), folder: request.folder.clone(), uid_validity };
    let (upper_bound, mut upper) = match &request.continuation {
        Some(Continuation::Imap(cursor)) => {
            cursor.assert_mailbox(&request.account, &request.folder, uid_validity.into())?;
            (cursor.initial_uid_upper_bound, cursor.last_scanned_uid - 1)
        }
        Some(Continuation::Gmail(_)) => return Err(ErrorCode::InvalidCursor),
        // Read before any search or fetch can see new arrivals.
        None => {
            let highest = mailbox.uid_next.and_then(|next| next.checked_sub(1)).and_then(|uid| u32::try_from(uid).ok());
            let highest = highest.ok_or(ErrorCode::NetworkError)?;
            (highest, highest)
        }
    };
    let seen = request.query.get("unread").and_then(Value::as_bool).map(|unread| !unread);
    let mut page = Page { request, identity, budgets, upper_bound, messages: vec![], warnings: vec![] };
    let mut allowance = budgets.scanned_candidates;
    while upper > 0 {
        let lower = upper.saturating_sub(UID_WINDOW - 1).max(1);
        let found = session.search((lower, upper), seen, mailbox.exists).await?.ok_or(ErrorCode::UnsupportedQuery)?;
        if found.iter().any(|uid| !(lower..=upper).contains(uid)) {
            return Err(ErrorCode::NetworkError);
        }
        let mut candidates: Vec<u32> = found.into_iter().rev().collect();
        while !candidates.is_empty() {
            if allowance == 0 {
                return Err(ErrorCode::BudgetExceeded);
            }
            // A page fills only after one match per open slot, so a batch no larger than the open
            // slots reads exactly what a one-at-a-time scan would, in one round trip.
            let size = candidates.len().min(request.limit - page.messages.len()).min(allowance);
            let batch: Vec<u32> = candidates.drain(..size).collect();
            allowance -= size;
            scan_batch(session, &mut page, &batch, context).await?;
            if page.is_full() {
                // Remaining candidates in this window, or a lower window, may match.
                let last = if candidates.is_empty() { Some(lower) } else { batch.last().copied() };
                return page.result(last);
            }
        }
        upper = lower - 1;
    }
    page.result(None)
}
async fn scan_batch(session: &mut Session, page: &mut Page<'_>, batch: &[u32], context: &Context) -> Result<()> {
    let mut rows = by_uid(session.fetch(batch, METADATA_ITEMS).await?, batch);
    let scanned: Vec<(u32, Scanned)> =
        batch.iter().map(|uid| (*uid, scan(rows.remove(uid), &page.identity, page.request))).collect();
    let mut previews = match page.request.preview_bytes {
        Some(bytes) => {
            let matches = scanned.iter().filter_map(|(uid, entry)| match entry {
                Scanned::Match(_, root) => Some((*uid, root.as_ref())),
                _ => None,
            });
            prefetch(session, matches, BodyFormat::Text, bytes).await?
        }
        None => Default::default(),
    };
    for (uid, entry) in scanned {
        match entry {
            Scanned::Excluded => {}
            Scanned::Failed(code) => page.warn(uid, code)?,
            Scanned::Match(mut message, root) => {
                if let Some(bytes) = page.request.preview_bytes {
                    match read_body(session, context, (uid, &root), BodyFormat::Text, bytes, previews.remove(&uid))
                        .await
                    {
                        Ok(body) => {
                            let (text, truncated) =
                                body.map(|body| (body.text.content, body.text.truncated)).unwrap_or_default();
                            message["preview"] = json!({ "text": text, "bytes": text.len(), "truncated": truncated });
                        }
                        Err(BodyError::Missing) => page.warn(uid, NOT_FOUND)?,
                        Err(BodyError::Unreadable) => page.warn(uid, PARSE_FAILED)?,
                        Err(BodyError::Code(code)) => return Err(code),
                    }
                }
                page.messages.push(message);
            }
        }
        // Bounds the output while it is built, warnings included.
        page.result(None)?;
    }
    Ok(())
}

async fn list(session: &mut Session, budgets: &Budgets) -> Result<Value> {
    let listed = session.list().await?;
    if listed.len() > budgets.scanned_candidates {
        return Err(ErrorCode::BudgetExceeded);
    }
    let read = |folder: crate::imap::Folder| {
        let value = json!({ "path": folder.path, "name": folder.name, "delimiter": folder.delimiter, "attributes": folder.attributes });
        FOLDER.parse(&value).map_err(|_| ErrorCode::NetworkError)
    };
    let folders = listed.into_iter().map(read).collect::<Result<Vec<_>>>()?;
    let result = mailbox_result(folders, vec![]);
    budgets.check_result(&result)?;
    Ok(result)
}

async fn get(session: &mut Session, request: &GetRequest, context: &Context, budgets: &Budgets) -> Result<Value> {
    let reference = decode_message_reference(&request.id, &request.account)?;
    let (_, uid_validity) = examine(session, &reference.folder).await?;
    reference.assert_mailbox(&request.account, &reference.folder, uid_validity.into())?;
    let identity = Identity { account: request.account.clone(), folder: reference.folder.clone(), uid_validity };
    let row = session.fetch_one(reference.uid, METADATA_ITEMS).await?.ok_or(ErrorCode::MessageNotFound)?;
    let message = metadata(&row, &identity).ok_or(ErrorCode::InvalidPayload)?;
    let (mut body, mut warnings) = (Value::Null, vec![]);
    if let (Some(format), Some(root)) = (request.body, &row.structure) {
        match read_body(session, context, (reference.uid, root), format, request.max_bytes, None).await {
            Ok(found) => body = found.map_or(Value::Null, |found| found.to_value(format)),
            Err(BodyError::Unreadable) => warnings.push(json!({ "id": request.id, "code": PARSE_FAILED })),
            Err(BodyError::Missing) => return Err(ErrorCode::MessageNotFound),
            Err(BodyError::Code(code)) => return Err(code),
        }
    }
    let result = mailbox_result(json!({ "message": message, "body": body }), warnings);
    budgets.check_result(&result)?;
    Ok(result)
}

#[async_trait(?Send)]
impl RetrievalGateway for ImapGateway {
    async fn list_folders(&self, context: &Context, budgets: &Budgets) -> Result<Value> {
        self.0.run(context, budgets, async |session| list(session, budgets).await).await
    }
    async fn search(&self, request: &SearchRequest, context: &Context, budgets: &Budgets) -> Result<Value> {
        let invalid =
            if request.continuation.is_some() { ErrorCode::InvalidCursor } else { ErrorCode::InvalidArgument };
        if request.account != self.0.account.id {
            return Err(invalid);
        }
        if matches!(request.continuation, Some(Continuation::Gmail(_))) {
            return Err(ErrorCode::InvalidCursor);
        }
        self.0.run(context, budgets, async |session| search(session, request, context, budgets).await).await
    }
    async fn get(&self, request: &GetRequest, context: &Context, budgets: &Budgets) -> Result<Value> {
        decode_message_reference(&request.id, &request.account)?;
        if request.account != self.0.account.id {
            return Err(ErrorCode::InvalidReference);
        }
        self.0.run(context, budgets, async |session| get(session, request, context, budgets).await).await
    }
}
