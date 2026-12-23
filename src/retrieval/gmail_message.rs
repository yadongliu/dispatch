//! Gmail's JSON form of a message: its metadata, its part tree, and one decoded body.

use super::body::{bound_text, decode_body, html_to_text, select_body, Body, BodyError};
use super::errors::{ErrorCode, Result};
use super::gateway::BodyFormat;
use super::gmail_client::{GmailClient, MESSAGE};
use super::identifiers::encode_gmail_reference;
use super::imap_metadata::message_ids;
use super::schemas::{limits, METADATA};
use crate::imap::message::Part;
use crate::js::{date, date_parser, number::is_space};
use crate::mime::address::mailboxes;
use crate::mime::words::{base64, decode_words};
use crate::operation::Context;
use regex::Regex;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::LazyLock;

/// An optional field may be absent, but not null.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}
#[derive(Deserialize)]
struct Header {
    name: String,
    value: String,
}
#[derive(Deserialize)]
struct Content {
    size: u64,
    #[serde(rename = "attachmentId", default, deserialize_with = "present")]
    attachment_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    data: Option<String>,
}
#[derive(Deserialize)]
struct Node {
    #[serde(rename = "mimeType")]
    kind: String,
    #[serde(default, deserialize_with = "present")]
    filename: Option<String>,
    #[serde(default)]
    headers: Vec<Header>,
    body: Content,
    #[serde(default)]
    parts: Vec<Node>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    id: String,
    internal_date: String,
    #[serde(default)]
    label_ids: Vec<String>,
    payload: Node,
}

impl Node {
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.headers.iter().filter(move |header| header.name.to_lowercase() == name).map(|header| header.value.as_str())
    }
    fn header(&self, name: &str) -> String {
        self.all(name).collect::<Vec<_>>().join(", ")
    }
}
/// A header value on one line.
fn unfold(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find(['\r', '\n']) {
        output.push_str(&rest[..at]);
        output.push(' ');
        rest = rest[at..].trim_start_matches(['\r', '\n']).trim_start_matches([' ', '\t']);
    }
    (output + rest).trim_matches(is_space).to_owned()
}
fn addresses<'a>(values: impl Iterator<Item = &'a str>) -> Value {
    let entries = values.flat_map(|value| mailboxes(&unfold(value)));
    let name = |name: String| if name.is_empty() { Value::Null } else { name.into() };
    entries.map(|entry| json!({ "address": entry.address, "name": name(entry.name) })).collect()
}

/// Leaves out all body data for searches and for inspecting metadata only.
fn fields(with_body: bool) -> String {
    let data = if with_body { ",data" } else { "" };
    let leaf = format!("partId,mimeType,filename,headers,body(size,attachmentId{data})");
    let tree = (0..16).fold(format!("{leaf},parts/partId"), |tree, _| format!("{leaf},parts({tree})"));
    format!("id,internalDate,labelIds,payload({tree})")
}

pub struct GmailMessage {
    pub metadata: Value,
    tree: Part,
    contents: HashMap<String, Content>,
}

static CHARSET: LazyLock<Regex> = LazyLock::new(|| {
    // White space as JavaScript defines it.
    let space = r"[\s\x{feff}&&[^\x{85}]]";
    let pattern = format!(r#"(?:^|;){space}*(?i-u:charset){space}*={space}*"?([^";\s\x{{feff}}]+)"#);
    Regex::new(&pattern).expect("a valid pattern")
});

struct Structure {
    attachments: Vec<Value>,
    contents: HashMap<String, Content>,
}
impl Structure {
    fn add(&mut self, node: Node, path: String) -> Part {
        let disposition = node.header("content-disposition");
        let disposition = disposition.split(';').next().unwrap_or_default().trim_matches(is_space).to_lowercase();
        let content_type = node.header("content-type");
        let content_id = Some(node.header("content-id")).filter(|id| !id.is_empty());
        let filename = node.filename.filter(|name| !name.is_empty());
        let charset = CHARSET.captures(&content_type).map(|found| found[1].to_owned());
        let is_file = disposition == "attachment" || filename.is_some();
        if is_file || (node.parts.is_empty() && !matches!(node.kind.as_str(), "text/plain" | "text/html")) {
            self.attachments.push(json!({ "part": path, "contentType": node.kind, "filename": filename,
                "size": node.body.size, "contentId": content_id }));
        }
        self.contents.insert(path.clone(), node.body);
        let children = if is_file { vec![] } else { node.parts };
        let children = children.into_iter().enumerate();
        let children = children.map(|(index, child)| self.add(child, format!("{path}.{}", index + 1))).collect();
        let charset = charset.map(|charset| ("charset".to_owned(), charset));
        let name = filename.map(|name| ("name".to_owned(), name));
        Part {
            part: Some(path),
            kind: node.kind,
            id: content_id,
            disposition: Some(disposition),
            parameters: charset.into_iter().chain(name).collect(),
            children,
            ..Part::default()
        }
    }
}

pub async fn fetch(
    client: &GmailClient<'_>,
    (account, folder, id): (&str, &str, &str),
    with_body: bool,
) -> Result<GmailMessage> {
    let params = [("format", "full"), ("fields", &fields(with_body))];
    let response = client.get(&format!("messages/{id}"), &params, MESSAGE).await?;
    let message: Response = serde_json::from_value(response).map_err(|_| ErrorCode::InvalidPayload)?;
    if message.id != id {
        return Err(ErrorCode::NetworkError);
    }
    let digits = !message.internal_date.is_empty() && message.internal_date.bytes().all(|byte| byte.is_ascii_digit());
    // The latest time that a JavaScript date can hold.
    let received = message.internal_date.parse().ok().filter(|ms| digits && *ms <= 8_640_000_000_000_000);
    let received = received.ok_or(ErrorCode::InvalidPayload)?;

    let root = message.payload;
    let optional = |name: &str| Some(root.header(name)).filter(|value| !value.is_empty());
    let subject = root.all("subject").map(|value| decode_words(&unfold(value))).find(|subject| !subject.is_empty());
    let label = |name: &str| message.label_ids.iter().any(|label| label == name);
    let flags = [("\\Seen", !label("UNREAD")), ("\\Flagged", label("STARRED")), ("\\Draft", label("DRAFT"))];
    let flags: Vec<&str> = flags.into_iter().filter(|(_, set)| *set).map(|(flag, _)| flag).collect();
    let mut metadata = json!({
        "id": encode_gmail_reference(account, folder, id)?, "account": account, "folder": folder,
        // Only the first of a repeated header that names one party counts.
        "from": addresses(root.all("from").take(1)), "to": addresses(root.all("to")), "cc": addresses(root.all("cc")),
        "replyTo": addresses(root.all("reply-to").take(1)), "subject": subject,
        "sentAt": date_parser::parse(&root.header("date")).map(date::to_iso), "receivedAt": date::to_iso(received),
        "messageId": optional("message-id"), "inReplyTo": optional("in-reply-to"),
        "references": message_ids(&root.header("references")), "flags": flags,
    });
    let mut structure = Structure { attachments: vec![], contents: HashMap::new() };
    let tree = structure.add(root, "1".into());
    metadata["attachments"] = structure.attachments.into();
    let metadata = METADATA.parse(&metadata).map_err(|_| ErrorCode::InternalError)?;
    Ok(GmailMessage { metadata, tree, contents: structure.contents })
}

/// Gmail has already undone the transfer encoding. Attachments are never read, but Gmail may store
/// a long body like one.
pub async fn read_body(
    client: &GmailClient<'_>,
    context: &Context,
    id: &str,
    message: &GmailMessage,
    format: BodyFormat,
    max_bytes: usize,
) -> Result<Option<Body>, BodyError> {
    let Some(selected) = select_body(&message.tree, format)? else { return Ok(None) };
    let part = selected.part.clone().unwrap_or_default();
    let content = message.contents.get(&part).ok_or(ErrorCode::InternalError)?;
    let mut data = content.data.clone();
    if let Some(attachment) = content.attachment_id.as_ref().filter(|id| data.is_none() && !id.is_empty()) {
        if !attachment.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)) {
            return Err(ErrorCode::InvalidPayload.into());
        }
        let response = client.get(&format!("messages/{id}/attachments/{attachment}"), &[], MESSAGE).await?;
        data = Some(response["data"].as_str().ok_or(ErrorCode::InternalError)?.to_owned());
    }
    let bytes = base64(&data.unwrap_or_default());
    if bytes.len() as u64 != content.size {
        return Err(ErrorCode::InvalidPayload.into());
    }
    let input_limit = limits::BODY_INPUT_MIN.max(max_bytes * limits::BODY_INPUT_MULTIPLIER);
    let complete = bytes.len() <= input_limit;
    let mut text = decode_body(&bytes[..bytes.len().min(input_limit)], selected, complete)?;
    if format == BodyFormat::Text && selected.kind == "text/html" {
        text = html_to_text(text, context, input_limit).await?;
    }
    let mut text = bound_text(text, max_bytes);
    text.truncated |= !complete;
    Ok(Some(Body { source_part: part, text }))
}
