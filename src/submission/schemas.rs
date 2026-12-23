use crate::js::date;
use crate::retrieval::errors::{ErrorCode, Result};
use crate::retrieval::schemas::{failure_schema, schemas, ACCOUNT_ID, CONTENT_TRUST};
use crate::schema::*;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::LazyLock;

pub mod submission_limits {
    pub const INPUT_BYTES: usize = 512 * 1024;
    pub const BODY_BYTES: usize = 256 * 1024;
    pub const RECIPIENTS: usize = 100;
    pub const TIMEOUT_DEFAULT: i64 = 60000;
    pub const TIMEOUT_MAX: i64 = 300_000;

    pub fn publish() -> serde_json::Value {
        serde_json::json!({ "inputBytes": INPUT_BYTES, "bodyBytes": BODY_BYTES, "recipients": RECIPIENTS,
            "timeoutMs": { "default": TIMEOUT_DEFAULT, "max": TIMEOUT_MAX } })
    }
}
use submission_limits as limit;

/// Rejects header injection and NUL in every caller-controlled header.
fn header() -> Schema {
    string().regex(r"^[^\r\n\u0000]*$")
}
fn address() -> Schema {
    email().max(254)
}
fn recipients() -> Schema {
    array(address()).max(limit::RECIPIENTS as i64)
}
fn hash() -> Schema {
    string().regex("^[a-f0-9]{64}$")
}
fn message_id() -> Schema {
    header().max(998).regex(r"^<[^<>\s@]+@[^<>\s@]+>$")
}
fn receipt(outcome: &'static str, accepted: Schema, rejected: Schema, unknown: Schema) -> Schema {
    object([
        ("account", ACCOUNT_ID.clone()),
        ("requestId", REQUEST_ID.clone()),
        ("messageId", message_id()),
        ("providerId", header().max(1024).nullable()),
        ("startedAt", iso_datetime(false)),
        ("completedAt", iso_datetime(false)),
        ("sentCopy", one_of(&["none", "provider-managed"])),
        ("outcome", literal(outcome)),
        ("accepted", accepted),
        ("rejected", rejected),
        ("unknown", unknown),
    ])
}
fn nobody() -> Schema {
    array(address()).max(0)
}
fn meta() -> Schema {
    object([("partial", literal(false)), ("warnings", array(never()).max(0))])
}
fn success(data: Schema) -> Schema {
    object([("schemaVersion", literal(1)), ("ok", literal(true)), ("data", data), ("meta", meta())])
}
fn receipt_failure(code: ErrorCode, receipt: Schema) -> Schema {
    let error = object([
        ("code", literal(code.name())),
        ("message", string()),
        ("retryable", literal(false)),
        ("details", object([("submission", receipt)])),
    ]);
    object([("schemaVersion", literal(1)), ("ok", literal(false)), ("error", error)])
}
static ACCEPTED: LazyLock<Schema> = LazyLock::new(|| receipt("accepted", recipients().min(1), nobody(), nobody()));
static REJECTED: LazyLock<Schema> = LazyLock::new(|| receipt("rejected", nobody(), recipients().min(1), nobody()));
static PARTIAL: LazyLock<Schema> =
    LazyLock::new(|| receipt("partial", recipients().min(1), recipients().min(1), nobody()));
static UNKNOWN: LazyLock<Schema> =
    LazyLock::new(|| receipt("unknown", recipients(), recipients(), recipients().min(1)));
static ORDINARY_FAILURE: LazyLock<Schema> = LazyLock::new(|| {
    failure_schema(&[ErrorCode::SubmissionRejected, ErrorCode::SubmissionPartial, ErrorCode::SubmissionUnknown])
});

fn reply_input(fields: [(&'static str, Schema); 1]) -> Schema {
    object([
        ("account", ACCOUNT_ID.clone()),
        ("id", string().min(1).max(8192)),
        ("message", REPLY_MESSAGE.clone()),
        ("timeoutMs", TIMEOUT_MS.clone()),
    ])
    .extend(fields)
}
fn journal_record(state: &'static str) -> Schema {
    object([
        ("schemaVersion", literal(1)),
        ("account", ACCOUNT_ID.clone()),
        ("requestId", REQUEST_ID.clone()),
        ("requestHash", hash()),
        ("contentHash", hash()),
        ("messageId", message_id()),
        ("from", address()),
        ("transport", one_of(&["smtp", "gmail"])),
        ("startedAt", iso_datetime(false)),
        ("updatedAt", iso_datetime(false)),
        ("state", literal(state)),
    ])
}

schemas! {
    TIMEOUT_MS = integer().positive().max(limit::TIMEOUT_MAX).default(limit::TIMEOUT_DEFAULT);
    // At least one body representation is structurally required, including in JSON Schema.
    OUTGOING_BODY = {
        let content = string().max(limit::BODY_BYTES as i64);
        union([
            object([("text", content.clone()), ("html", content.optional())]),
            object([("text", content.optional()), ("html", content)]),
        ]).describe("Combined text and HTML must not exceed 262144 UTF-8 bytes; reject rather than truncate.")
    };
    PLAIN_MESSAGE = {
        let list = recipients().default(json!([]));
        object([
            ("from", address().optional()), ("to", list.clone()), ("cc", list.clone()), ("bcc", list),
            ("subject", header().max(998)), ("body", OUTGOING_BODY.clone()),
        ]).describe("At least one recipient is required; at most 100 unique addresses across To/Cc/Bcc.")
    };
    REPLY_MESSAGE = object([
        ("from", address().optional()),
        ("to", recipients().optional()), ("cc", recipients().optional()), ("bcc", recipients().optional()),
        ("subject", header().max(998).optional()), ("body", OUTGOING_BODY.clone()),
        ("replyAll", boolean().default(false)),
    ]);
    REQUEST_ID = string().min(1).max(128).regex("^[A-Za-z0-9][A-Za-z0-9._-]*$");
    PREPARED_MESSAGE = object([
        ("schemaVersion", literal(1)), ("kind", literal("prepared")), ("account", ACCOUNT_ID.clone()),
        ("from", address()), ("to", recipients()), ("cc", recipients()), ("bcc", recipients()),
        ("subject", header().max(998)), ("body", OUTGOING_BODY.clone()),
        ("inReplyTo", message_id().nullable()), ("references", array(message_id()).max(100)),
        ("messageId", message_id()), ("contentHash", hash()),
    ]);
    PREPARE_INPUT = object([
        ("account", ACCOUNT_ID.clone()), ("message", PLAIN_MESSAGE.clone()), ("timeoutMs", TIMEOUT_MS.clone()),
    ]);
    SEND_INPUT = object([
        ("account", ACCOUNT_ID.clone()), ("requestId", REQUEST_ID.clone()),
        ("message", union([PLAIN_MESSAGE.clone(), PREPARED_MESSAGE.clone()])), ("timeoutMs", TIMEOUT_MS.clone()),
    ]);
    REPLY_INPUT = union([
        reply_input([("prepareOnly", literal(true))]),
        reply_input([("prepareOnly", literal(false).default(false))]).extend([("requestId", REQUEST_ID.clone())]),
    ]);
    REQUEST_SHOW_INPUT = object([("account", ACCOUNT_ID.clone()), ("requestId", REQUEST_ID.clone())]);
    SUBMISSION_RECEIPT = union([ACCEPTED.clone(), REJECTED.clone(), PARTIAL.clone(), UNKNOWN.clone()]);
    SUBMISSION_RESULT = union([
        success(ACCEPTED.clone()), ORDINARY_FAILURE.clone(),
        receipt_failure(ErrorCode::SubmissionRejected, REJECTED.clone()),
        receipt_failure(ErrorCode::SubmissionPartial, PARTIAL.clone()),
        receipt_failure(ErrorCode::SubmissionUnknown, UNKNOWN.clone()),
        receipt_failure(ErrorCode::Cancelled, UNKNOWN.clone()),
    ]);
    PREPARATION_RESULT = union([success(PREPARED_MESSAGE.clone()), ORDINARY_FAILURE.clone()]);
    /// Recipients, subject, and references can all come from the message being answered.
    REPLY_PREPARATION_RESULT = union([
        success(PREPARED_MESSAGE.clone()).extend([("meta", meta().extend([("contentTrust", CONTENT_TRUST.clone())]))]),
        ORDINARY_FAILURE.clone(),
    ]);
    JOURNAL_RECORD = union([
        journal_record("in_flight").extend([("recipients", recipients().min(1)), ("ownerId", string().min(1).max(128))]),
        journal_record("completed").extend([("receipt", SUBMISSION_RECEIPT.clone())]),
    ]);
    REQUEST_STATUS_RESULT = union([success(JOURNAL_RECORD.clone()), ORDINARY_FAILURE.clone()]);
}

pub fn strings<'a>(value: &'a Value, keys: &[&str]) -> Vec<&'a str> {
    keys.iter().flat_map(|key| value[*key].as_array()).flatten().filter_map(Value::as_str).collect()
}
fn unique_lowercase(values: &[&str]) -> usize {
    values.iter().map(|value| value.to_lowercase()).collect::<HashSet<_>>().len()
}
fn time(value: &Value, key: &str) -> Result<i64> {
    value[key].as_str().and_then(date::parse_iso).ok_or(ErrorCode::InvalidPayload)
}

/// Byte and aggregate checks supplement the structural schemas; never truncate content.
pub fn validate_outgoing_message(input: &Value, prepared: bool) -> Result<Value> {
    let schema = if prepared { &PREPARED_MESSAGE } else { &PLAIN_MESSAGE };
    let message = schema.parse(input).map_err(|_| ErrorCode::InvalidPayload)?;
    let body = |key: &str| message["body"][key].as_str().map_or(0, str::len);
    let unique = unique_lowercase(&strings(&message, &["to", "cc", "bcc"]));
    if body("text") + body("html") > limit::BODY_BYTES || unique == 0 || unique > limit::RECIPIENTS {
        return Err(ErrorCode::InvalidPayload);
    }
    Ok(message)
}

/// Bounded before parsing; callers must bound streams too.
pub fn parse_submission_json(input: &[u8]) -> Result<Value> {
    if input.len() > limit::INPUT_BYTES {
        return Err(ErrorCode::InvalidPayload);
    }
    parse_json(input).ok_or(ErrorCode::InvalidPayload)
}

/// Strict UTF-8 with an optional byte order mark, then JSON.
pub fn parse_json(input: &[u8]) -> Option<Value> {
    serde_json::from_slice(input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(input)).ok()
}

/// Cross-field facts that the published JSON Schema cannot express.
pub fn validate_submission_receipt(input: &Value) -> Result<Value> {
    let receipt = SUBMISSION_RECEIPT.parse(input).map_err(|_| ErrorCode::InvalidPayload)?;
    let addresses = strings(&receipt, &["accepted", "rejected", "unknown"]);
    if addresses.len() > limit::RECIPIENTS
        || unique_lowercase(&addresses) != addresses.len()
        || time(&receipt, "completedAt")? < time(&receipt, "startedAt")?
    {
        return Err(ErrorCode::InvalidPayload);
    }
    Ok(receipt)
}

pub fn validate_journal_record(input: &Value) -> Result<Value> {
    let record = JOURNAL_RECORD.parse(input).map_err(|_| ErrorCode::InvalidPayload)?;
    if time(&record, "updatedAt")? < time(&record, "startedAt")? {
        return Err(ErrorCode::InvalidPayload);
    }
    if record["state"] == "completed" {
        let receipt = validate_submission_receipt(&record["receipt"])?;
        let matches =
            ["account", "requestId", "messageId", "startedAt"].iter().all(|key| receipt[*key] == record[*key]);
        if !matches || time(&receipt, "completedAt")? > time(&record, "updatedAt")? {
            return Err(ErrorCode::InvalidPayload);
        }
    }
    Ok(record)
}
