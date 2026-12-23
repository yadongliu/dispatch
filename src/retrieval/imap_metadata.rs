//! Message metadata from ENVELOPE, INTERNALDATE, FLAGS, BODYSTRUCTURE, and one selected header.

use super::identifiers::{encode_message_reference, Query};
use super::schemas::METADATA;
use crate::imap::message::{Address, Part, Row};
use crate::js::{date, number::is_space};
use serde_json::{json, Value};

/// Everything `metadata` reads.
pub const METADATA_ITEMS: &str =
    "(UID FLAGS BODYSTRUCTURE ENVELOPE INTERNALDATE BODY.PEEK[HEADER.FIELDS (REFERENCES)])";

/// The selected mailbox, as references name it.
#[derive(Clone, Debug)]
pub struct Identity {
    pub account: String,
    pub folder: String,
    pub uid_validity: u32,
}
impl Identity {
    pub fn reference(&self, uid: u32) -> super::errors::Result<String> {
        encode_message_reference(&self.account, &self.folder, self.uid_validity.into(), uid.into())
    }
}

fn addresses(values: &[Address]) -> Value {
    let name = |value: &Address| if value.name.is_empty() { Value::Null } else { json!(value.name) };
    values.iter().map(|value| json!({ "address": value.address, "name": name(value) })).collect()
}
fn attachments(root: &Part) -> Vec<Value> {
    let mut result = vec![];
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        let filename = node.filename();
        let text = matches!(node.kind.as_str(), "text/plain" | "text/html");
        if node.disposition.as_deref() == Some("attachment")
            || filename.is_some()
            || (node.children.is_empty() && !text)
        {
            let size =
                node.size
                    .map_or(Value::Null, |size| if size.fract() == 0.0 { json!(size as i64) } else { json!(size) });
            result.push(json!({ "part": node.part.as_deref().unwrap_or("1"), "filename": filename,
                "contentType": node.kind, "size": size, "contentId": node.id }));
        } else {
            pending.extend(node.children.iter().rev());
        }
    }
    result
}
pub fn message_ids(value: &str) -> Vec<String> {
    let mut result = vec![];
    let mut rest = value;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        let end = rest.find(|c| matches!(c, '<' | '>') || is_space(c)).unwrap_or(rest.len());
        if end > 0 && rest[end..].starts_with('>') {
            result.push(format!("<{}>", &rest[..end]));
        }
        rest = &rest[end..];
    }
    result
}
/// Message IDs in the References header, which may be folded over several lines.
fn references(headers: &[u8]) -> Option<Vec<String>> {
    let headers = std::str::from_utf8(headers).ok()?;
    let mut lines: Vec<String> = vec![];
    for line in headers.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        match lines.last_mut() {
            Some(last) if line.starts_with([' ', '\t']) => {
                last.push(' ');
                last.push_str(line);
            }
            _ => lines.push(line.to_owned()),
        }
    }
    let mut result = vec![];
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        if !name.eq_ignore_ascii_case("references") {
            continue;
        }
        result.extend(message_ids(value));
    }
    Some(result)
}

/// `None` when anything required is missing or unreadable.
pub fn metadata(row: &Row, mailbox: &Identity) -> Option<Value> {
    let (envelope, structure) = (row.envelope.as_ref()?, row.structure.as_ref()?);
    let value = json!({
        "id": mailbox.reference(row.uid?).ok()?, "account": mailbox.account, "folder": mailbox.folder,
        "from": addresses(&envelope.from), "to": addresses(&envelope.to), "cc": addresses(&envelope.cc),
        "replyTo": addresses(&envelope.reply_to), "subject": envelope.subject,
        "sentAt": envelope.date.map(date::to_iso), "receivedAt": row.internal_date.map(date::to_iso),
        "messageId": envelope.message_id, "inReplyTo": envelope.in_reply_to,
        "references": references(row.headers.as_ref()?)?, "flags": row.flags.as_ref()?, "attachments": attachments(structure),
    });
    METADATA.parse(&value).ok()
}

/// Filters are applied here and not by the server: its collation, display name matching, and local
/// calendar days could otherwise leave out a match.
pub fn matches_query(message: &Value, query: &Query) -> bool {
    let filter = |key: &str| query.get(key).and_then(Value::as_str);
    let includes =
        |value: &Value, filter: &str| value.as_str().is_some_and(|text| text.to_lowercase().contains(filter));
    let received = message["receivedAt"].as_str().unwrap_or_default();
    let people = |key: &str| message[key].as_array().into_iter().flatten().map(|entry| &entry["address"]);
    let seen = message["flags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|flag| flag.eq_ignore_ascii_case("\\seen"));
    ["from", "to"]
        .into_iter()
        .all(|key| filter(key).is_none_or(|filter| people(key).any(|address| includes(address, filter))))
        && filter("subject").is_none_or(|filter| includes(&message["subject"], filter))
        && filter("since").is_none_or(|since| received >= since)
        && filter("before").is_none_or(|before| received < before)
        && query.get("unread").is_none_or(|unread| *unread == Value::Bool(!seen))
}
