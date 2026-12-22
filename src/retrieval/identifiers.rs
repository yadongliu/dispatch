//! Opaque message references and search cursors. Both bind an account, a folder, and a UIDVALIDITY.

use super::errors::{ErrorCode, Result};
use super::schemas::{schemas, ACCOUNT_ID, QUERY, SEARCH_INPUT};
use crate::js_date;
use crate::schema::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Map, Value};

const MAX_TOKEN_LENGTH: usize = 8192;

schemas! {
    UID = integer().min(1).max(0xffff_ffff);
    MESSAGE_REFERENCE = imap_identity("message").extend([("uid", UID.clone())]);
    IMAP_CURSOR = imap_identity("cursor")
        .extend([("query", QUERY.clone()), ("initialUidUpperBound", UID.clone()), ("lastScannedUid", UID.clone())]);
    GMAIL_MESSAGE_ID = string().regex("^[A-Za-z0-9_-]{1,256}$");
    GMAIL_REFERENCE = gmail_identity("message").extend([("messageId", GMAIL_MESSAGE_ID.clone())]);
    GMAIL_CURSOR = gmail_identity("cursor")
        .extend([("query", QUERY.clone()), ("pageToken", string().min(1).max(4096))]);
}

fn imap_identity(kind: &'static str) -> Schema {
    object([
        ("version", literal(1)),
        ("backend", literal("imap")),
        ("account", ACCOUNT_ID.clone()),
        ("folder", string().min(1).max(1024)),
        ("uidValidity", UID.clone()),
        ("kind", literal(kind)),
    ])
}
fn gmail_identity(kind: &'static str) -> Schema {
    object([
        ("version", literal(1)),
        ("backend", literal("gmail")),
        ("account", ACCOUNT_ID.clone()),
        ("folder", string().min(1).max(1024)),
        ("kind", literal(kind)),
    ])
}

/// Normalized filters, in their canonical key order.
pub type Query = Map<String, Value>;

#[derive(Clone, Debug, PartialEq)]
pub struct MessageReference {
    pub account: String,
    pub folder: String,
    pub uid_validity: u32,
    pub uid: u32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SearchCursor {
    pub account: String,
    pub folder: String,
    pub uid_validity: u32,
    pub query: Query,
    pub initial_uid_upper_bound: u32,
    pub last_scanned_uid: u32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct GmailReference {
    pub account: String,
    pub folder: String,
    pub message_id: String,
}
#[derive(Clone, Debug, PartialEq)]
pub struct GmailCursor {
    pub account: String,
    pub folder: String,
    pub query: Query,
    pub page_token: String,
}
#[derive(Clone, Debug, PartialEq)]
pub enum RetrievalReference {
    Imap(MessageReference),
    Gmail(GmailReference),
}
#[derive(Clone, Debug, PartialEq)]
pub enum Continuation {
    Imap(SearchCursor),
    Gmail(GmailCursor),
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}
fn number(value: &Value, key: &str) -> u32 {
    value[key].as_u64().unwrap_or_default() as u32
}

impl MessageReference {
    fn new(value: &Value) -> Self {
        Self {
            account: text(value, "account"),
            folder: text(value, "folder"),
            uid_validity: number(value, "uidValidity"),
            uid: number(value, "uid"),
        }
    }
    pub fn assert_mailbox(&self, account: &str, folder: &str, uid_validity: u64) -> Result<()> {
        assert_identity(
            (&self.account, &self.folder, self.uid_validity),
            (account, folder, uid_validity),
            ErrorCode::InvalidReference,
        )
    }
}
impl SearchCursor {
    fn new(value: &Value) -> Result<Self> {
        let cursor = Self {
            account: text(value, "account"),
            folder: text(value, "folder"),
            uid_validity: number(value, "uidValidity"),
            query: normalize_query(&value["query"]).map_err(|_| ErrorCode::InvalidCursor)?,
            initial_uid_upper_bound: number(value, "initialUidUpperBound"),
            last_scanned_uid: number(value, "lastScannedUid"),
        };
        if cursor.last_scanned_uid > cursor.initial_uid_upper_bound {
            return Err(ErrorCode::InvalidCursor);
        }
        Ok(cursor)
    }
    pub fn assert_mailbox(&self, account: &str, folder: &str, uid_validity: u64) -> Result<()> {
        assert_identity(
            (&self.account, &self.folder, self.uid_validity),
            (account, folder, uid_validity),
            ErrorCode::InvalidCursor,
        )
    }
}
impl GmailCursor {
    fn new(value: &Value) -> Result<Self> {
        Ok(Self {
            account: text(value, "account"),
            folder: text(value, "folder"),
            query: normalize_query(&value["query"]).map_err(|_| ErrorCode::InvalidCursor)?,
            page_token: text(value, "pageToken"),
        })
    }
}

/// Compare with the mailbox actually selected, before fetching any UID.
fn assert_identity(token: (&str, &str, u32), mailbox: (&str, &str, u64), mismatch: ErrorCode) -> Result<()> {
    if token.0 != mailbox.0 || token.1 != mailbox.1 {
        return Err(mismatch);
    }
    if u64::from(token.2) != mailbox.2 {
        return Err(ErrorCode::StaleReference);
    }
    Ok(())
}

/// Deterministic semantics for case-insensitive filters and UTC receipt dates.
pub fn normalize_query(input: &Value) -> Result<Query> {
    let parsed = QUERY.parse(input).map_err(|_| ErrorCode::InvalidArgument)?;
    let mut result = Query::new();
    for key in ["from", "to", "subject"] {
        if let Some(value) = parsed[key].as_str() {
            result.insert(key.into(), value.to_lowercase().into());
        }
    }
    for key in ["since", "before"] {
        if let Some(value) = parsed[key].as_str() {
            let at = js_date::parse_iso(value).ok_or(ErrorCode::InvalidArgument)?;
            result.insert(key.into(), js_date::to_iso(at).into());
        }
    }
    if let Some(unread) = parsed.get("unread") {
        result.insert("unread".into(), unread.clone());
    }
    if let (Some(since), Some(before)) = (result.get("since"), result.get("before")) {
        if since.as_str() >= before.as_str() {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(result)
}

fn encode(schema: &Schema, value: Value, code: ErrorCode) -> Result<String> {
    let parsed = schema.parse(&value).map_err(|_| code)?;
    let token = URL_SAFE_NO_PAD.encode(parsed.to_string());
    if token.len() > MAX_TOKEN_LENGTH {
        return Err(code);
    }
    Ok(token)
}

fn decode(schema: &Schema, token: &str, code: ErrorCode) -> Result<Value> {
    // Bounded before decoding. The engine rejects padding, other alphabets, and non-canonical bits.
    if token.is_empty() || token.len() > MAX_TOKEN_LENGTH {
        return Err(code);
    }
    let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| code)?;
    let json = String::from_utf8(bytes).map_err(|_| code)?;
    let value = serde_json::from_str(json.strip_prefix('\u{feff}').unwrap_or(&json)).map_err(|_| code)?;
    schema.parse(&value).map_err(|_| code)
}

pub fn encode_message_reference(account: &str, folder: &str, uid_validity: u64, uid: u64) -> Result<String> {
    let value = json!({ "version": 1, "backend": "imap", "account": account, "folder": folder,
        "uidValidity": uid_validity, "kind": "message", "uid": uid });
    encode(&MESSAGE_REFERENCE, value, ErrorCode::InvalidReference)
}
/// Decode before opening a mailbox; after selection, `assert_mailbox` is mandatory.
pub fn decode_message_reference(token: &str, account: &str) -> Result<MessageReference> {
    let reference = MessageReference::new(&decode(&MESSAGE_REFERENCE, token, ErrorCode::InvalidReference)?);
    if reference.account != account {
        return Err(ErrorCode::InvalidReference);
    }
    Ok(reference)
}
pub fn encode_gmail_reference(account: &str, folder: &str, message_id: &str) -> Result<String> {
    let value = json!({ "version": 1, "backend": "gmail", "account": account, "folder": folder,
        "kind": "message", "messageId": message_id });
    encode(&GMAIL_REFERENCE, value, ErrorCode::InvalidReference)
}
pub fn encode_gmail_cursor(account: &str, folder: &str, query: &Query, page_token: &str) -> Result<String> {
    let value = json!({ "version": 1, "backend": "gmail", "account": account, "folder": folder,
        "kind": "cursor", "query": query, "pageToken": page_token });
    encode(&GMAIL_CURSOR, value, ErrorCode::InvalidCursor)
}
pub fn decode_retrieval_reference(token: &str, account: &str) -> Result<RetrievalReference> {
    let schema = discriminated([MESSAGE_REFERENCE.clone(), GMAIL_REFERENCE.clone()]);
    let value = decode(&schema, token, ErrorCode::InvalidReference)?;
    if value["account"] != account {
        return Err(ErrorCode::InvalidReference);
    }
    Ok(if value["backend"] == "imap" {
        RetrievalReference::Imap(MessageReference::new(&value))
    } else {
        RetrievalReference::Gmail(GmailReference {
            account: text(&value, "account"),
            folder: text(&value, "folder"),
            message_id: text(&value, "messageId"),
        })
    })
}

pub fn encode_search_cursor(cursor: &SearchCursor) -> Result<String> {
    if cursor.last_scanned_uid > cursor.initial_uid_upper_bound {
        return Err(ErrorCode::InvalidCursor);
    }
    let query = normalize_query(&Value::Object(cursor.query.clone())).map_err(|_| ErrorCode::InvalidCursor)?;
    let value = json!({ "version": 1, "backend": "imap", "account": cursor.account, "folder": cursor.folder,
        "uidValidity": cursor.uid_validity, "kind": "cursor", "query": query,
        "initialUidUpperBound": cursor.initial_uid_upper_bound, "lastScannedUid": cursor.last_scanned_uid });
    encode(&IMAP_CURSOR, value, ErrorCode::InvalidCursor)
}
pub fn decode_search_cursor(token: &str, account: &str) -> Result<SearchCursor> {
    let cursor = SearchCursor::new(&decode(&IMAP_CURSOR, token, ErrorCode::InvalidCursor)?)?;
    if cursor.account != account {
        return Err(ErrorCode::InvalidCursor);
    }
    Ok(cursor)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchRequest {
    pub account: String,
    pub folder: String,
    pub query: Query,
    pub continuation: Option<Continuation>,
    pub limit: usize,
    pub preview_bytes: Option<usize>,
    pub timeout_ms: u64,
}

/// Resolve defaults only on the first page; supplied continuation filters must agree.
pub fn resolve_search_request(input: &Value) -> Result<SearchRequest> {
    let parsed = SEARCH_INPUT.parse(input).map_err(|_| ErrorCode::InvalidArgument)?;
    let supplied = parsed.get("query").cloned().unwrap_or_else(|| json!({}));
    let mut request = SearchRequest {
        account: text(&parsed, "account"),
        folder: parsed["folder"].as_str().unwrap_or("INBOX").to_owned(),
        query: Query::new(),
        continuation: None,
        limit: parsed["limit"].as_u64().unwrap_or_default() as usize,
        preview_bytes: parsed["previewBytes"].as_u64().map(|bytes| bytes as usize),
        timeout_ms: parsed["timeoutMs"].as_u64().unwrap_or_default(),
    };
    let Some(token) = parsed["cursor"].as_str() else {
        request.query = normalize_query(&supplied)?;
        return Ok(request);
    };
    let invalid = ErrorCode::InvalidCursor;
    let value = decode(&union([IMAP_CURSOR.clone(), GMAIL_CURSOR.clone()]), token, invalid)?;
    let (continuation, account, folder, query) = if value["backend"] == "imap" {
        let cursor = SearchCursor::new(&value)?;
        (Continuation::Imap(cursor.clone()), cursor.account, cursor.folder, cursor.query)
    } else {
        let cursor = GmailCursor::new(&value)?;
        (Continuation::Gmail(cursor.clone()), cursor.account, cursor.folder, cursor.query)
    };
    if account != request.account || parsed["folder"].as_str().is_some_and(|supplied| supplied != folder) {
        return Err(invalid);
    }
    for (key, value) in normalize_query(&supplied).map_err(|_| invalid)? {
        if query.get(&key) != Some(&value) {
            return Err(invalid);
        }
    }
    request.folder = folder;
    request.query = query;
    request.continuation = Some(continuation);
    Ok(request)
}

/// Advance past every scanned candidate, including exact-filter exclusions and failures.
pub fn advance_search_cursor(token: &str, account: &str, last_scanned_uid: u32) -> Result<Option<String>> {
    let cursor = decode_search_cursor(token, account)?;
    if last_scanned_uid == 0 || last_scanned_uid >= cursor.last_scanned_uid {
        return Err(ErrorCode::InvalidCursor);
    }
    // No positive UID is lower than 1. Exhausted windows also end at the adapter layer,
    // even when the last existing UID is greater than 1.
    if last_scanned_uid == 1 {
        return Ok(None);
    }
    encode_search_cursor(&SearchCursor { last_scanned_uid, ..cursor }).map(Some)
}
