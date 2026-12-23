//! Readable message bodies: which part to read, and how to decode it within its limits.

use super::errors::{ErrorCode, Result};
use super::gateway::BodyFormat;
use super::html;
use super::schemas::limits;
use crate::imap::message::{Part, Row};
use crate::imap::{Error, Session};
use crate::operation::Context;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use encoding_rs::{DecoderResult, Encoding};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;

const MAX_DEPTH: usize = 64;

#[derive(Debug, PartialEq)]
pub enum BodyError {
    /// The message is gone.
    Missing,
    /// The body cannot be read, but the metadata is still useful.
    Unreadable,
    Code(ErrorCode),
}
impl From<ErrorCode> for BodyError {
    fn from(code: ErrorCode) -> Self {
        BodyError::Code(code)
    }
}
impl From<Error> for BodyError {
    fn from(error: Error) -> Self {
        BodyError::Code(error.into())
    }
}

/// Excludes attachments and embedded messages. Related parts use only their root.
pub fn select_body(root: &Part, format: BodyFormat) -> Result<Option<&Part>, BodyError> {
    fn find<'a>(node: &'a Part, kind: &str, depth: usize) -> Result<Option<&'a Part>, BodyError> {
        if depth > MAX_DEPTH {
            return Err(BodyError::Unreadable);
        }
        if node.disposition.as_deref() == Some("attachment") || node.filename().is_some() {
            return Ok(None);
        }
        if node.kind == kind {
            return Ok(Some(node));
        }
        let children: Vec<&Part> = match node.kind.as_str() {
            "multipart/related" => match node.parameter("start").filter(|start| !start.is_empty()) {
                Some(start) => {
                    node.children.iter().find(|child| child.id.as_deref() == Some(start)).into_iter().collect()
                }
                None => node.children.first().into_iter().collect(),
            },
            "multipart/alternative" => node.children.iter().rev().collect(),
            kind if kind.starts_with("multipart/") => node.children.iter().collect(),
            _ => vec![],
        };
        for child in children {
            if let Some(found) = find(child, kind, depth + 1)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
    if format == BodyFormat::Text {
        if let Some(found) = find(root, "text/plain", 0)? {
            return Ok(Some(found));
        }
    }
    find(root, "text/html", 0)
}

const LENIENT_BASE64: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Decodes only complete transfer units. While more is to come, a cut character is left out.
pub fn decode_body(bytes: &[u8], node: &Part, complete: bool) -> Result<String, BodyError> {
    let decoded = match node.encoding.as_deref().unwrap_or("7bit") {
        "base64" => decode_base64(bytes, complete)?,
        "quoted-printable" => decode_quoted_printable(bytes, complete)?,
        "7bit" | "8bit" | "binary" => bytes.to_vec(),
        _ => return Err(BodyError::Unreadable),
    };
    let charset = node.parameter("charset").unwrap_or("utf-8");
    let encoding = Encoding::for_label(charset.as_bytes()).filter(|encoding| *encoding != encoding_rs::REPLACEMENT);
    let mut decoder = encoding.ok_or(BodyError::Unreadable)?.new_decoder_with_bom_removal();
    let capacity = decoder.max_utf8_buffer_length_without_replacement(decoded.len()).ok_or(BodyError::Unreadable)?;
    let mut text = String::with_capacity(capacity);
    match decoder.decode_to_string_without_replacement(&decoded, &mut text, complete).0 {
        DecoderResult::InputEmpty => Ok(text),
        _ => Err(BodyError::Unreadable),
    }
}
fn decode_base64(bytes: &[u8], complete: bool) -> Result<Vec<u8>, BodyError> {
    let mut value: Vec<u8> =
        bytes.iter().copied().filter(|byte| !matches!(byte, b'\r' | b'\n' | b'\t' | b' ')).collect();
    let data = value.iter().rev().skip_while(|byte| **byte == b'=').count();
    if value.len() - data > 2 {
        return Err(BodyError::Unreadable);
    }
    if !complete {
        // A bad character is an error even in the group that is left for later.
        if !value[..data].iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/')) {
            return Err(BodyError::Unreadable);
        }
        value.truncate(value.len() - value.len() % 4);
    }
    if !value.len().is_multiple_of(4) {
        return Err(BodyError::Unreadable);
    }
    LENIENT_BASE64.decode(&value).map_err(|_| BodyError::Unreadable)
}
fn decode_quoted_printable(bytes: &[u8], complete: bool) -> Result<Vec<u8>, BodyError> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte != b'=' {
            output.push(byte);
            continue;
        }
        if !complete && after.len() < 2 {
            break;
        }
        if let Some(next) = after.strip_prefix(b"\r\n").or_else(|| after.strip_prefix(b"\n")) {
            rest = next;
            continue;
        }
        let digit = |at: usize| after.get(at).and_then(|byte| char::from(*byte).to_digit(16));
        let (Some(high), Some(low)) = (digit(0), digit(1)) else { return Err(BodyError::Unreadable) };
        output.push((high * 16 + low) as u8);
        rest = &after[2..];
    }
    Ok(output)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bounded {
    pub content: String,
    pub truncated: bool,
}
/// Cuts at a character boundary.
pub fn bound_text(mut content: String, max_bytes: usize) -> Bounded {
    let truncated = content.len() > max_bytes;
    if truncated {
        let end = (0..=max_bytes).rev().find(|end| content.is_char_boundary(*end)).unwrap_or(0);
        content.truncate(end);
    }
    Bounded { content, truncated }
}

/// Dropping the future abandons a conversion that is still running.
pub async fn html_to_text(content: String, context: &Context, input_limit: usize) -> Result<String, BodyError> {
    convert(content, context, |content| html::to_text(content, input_limit * 4)).await
}
pub async fn convert<F>(
    content: String,
    context: &Context,
    converter: impl FnOnce(String) -> F,
) -> Result<String, BodyError>
where
    F: Future<Output = Option<String>>,
{
    context.check()?;
    let text = context.run(async { Ok(converter(content).await) }).await?;
    text.ok_or(BodyError::Unreadable)
}

struct Plan<'a> {
    node: &'a Part,
    part: &'a str,
    input_limit: usize,
}
impl Plan<'_> {
    fn first_length(&self) -> usize {
        self.input_limit.min(limits::BODY_INPUT_CHUNK)
    }
}
fn plan(root: &Part, format: BodyFormat, max_bytes: usize) -> Result<Option<Plan<'_>>, BodyError> {
    let Some(node) = select_body(root, format)? else { return Ok(None) };
    let part = node.part.as_deref().unwrap_or("1");
    // Encoded input is bounded apart from decoded output, because HTML and encodings take more room.
    let input_limit = limits::BODY_INPUT_MIN.max(max_bytes * limits::BODY_INPUT_MULTIPLIER);
    Ok(Some(Plan { node, part, input_limit }))
}
fn items(part: &str, start: usize, length: usize) -> String {
    format!("(UID BODY.PEEK[{part}]<{start}.{length}>)")
}

/// The start of a body. `None` when the message was gone.
type Chunk = Option<HashMap<String, Vec<u8>>>;

/// Reads the first chunk of several messages with one command per distinct part: exactly the chunk
/// that `read_body` would read first. It reports the messages left out here itself.
pub async fn prefetch<'a>(
    session: &mut Session,
    messages: impl Iterator<Item = (u32, &'a Part)>,
    format: BodyFormat,
    max_bytes: usize,
) -> Result<HashMap<u32, Chunk>> {
    let mut groups: Vec<(&str, usize, Vec<u32>)> = vec![];
    for (uid, root) in messages {
        let Ok(Some(plan)) = plan(root, format, max_bytes) else { continue };
        match groups.iter_mut().find(|(part, ..)| *part == plan.part) {
            Some((.., uids)) => uids.push(uid),
            None => groups.push((plan.part, plan.first_length(), vec![uid])),
        }
    }
    let mut chunks = HashMap::new();
    for (part, length, uids) in groups {
        let rows = session.fetch(&uids, &items(part, 0, length)).await?;
        let mut rows = by_uid(rows, &uids);
        chunks.extend(uids.into_iter().map(|uid| (uid, rows.remove(&uid).map(|row| row.parts))));
    }
    Ok(chunks)
}
/// Rows for the requested messages. Servers may add rows about others and split one over several.
pub fn by_uid(rows: Vec<Row>, uids: &[u32]) -> HashMap<u32, Row> {
    let mut result: HashMap<u32, Row> = HashMap::new();
    for row in rows {
        let Some(uid) = row.uid.filter(|uid| uids.contains(uid)) else { continue };
        match result.get_mut(&uid) {
            Some(known) => known.merge(row),
            None => {
                result.insert(uid, row);
            }
        }
    }
    result
}

#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub source_part: String,
    pub text: Bounded,
}
impl Body {
    pub fn to_value(&self, format: BodyFormat) -> Value {
        json!({ "format": format.name(), "sourcePart": self.source_part, "content": self.text.content,
            "bytes": self.text.content.len(), "truncated": self.text.truncated })
    }
}

/// Bounded partial reads that leave the message unread. Never the full message or an attachment.
pub async fn read_body(
    session: &mut Session,
    context: &Context,
    (uid, root): (u32, &Part),
    format: BodyFormat,
    max_bytes: usize,
    mut prefetched: Option<Chunk>,
) -> Result<Option<Body>, BodyError> {
    let Some(plan) = plan(root, format, max_bytes)? else { return Ok(None) };
    let (mut source, mut content, mut complete) = (vec![], String::new(), false);
    while source.len() < plan.input_limit {
        let length = limits::BODY_INPUT_CHUNK.min(plan.input_limit - source.len());
        let chunk = match prefetched.take() {
            Some(chunk) => chunk,
            None => session.fetch_one(uid, &items(plan.part, source.len(), length)).await?.map(|row| row.parts),
        };
        let chunk = chunk.ok_or(BodyError::Missing)?.remove(plan.part).ok_or(BodyError::Unreadable)?;
        if chunk.len() > length {
            return Err(ErrorCode::BudgetExceeded.into());
        }
        complete = chunk.len() < length;
        source.extend(chunk);
        content = decode_body(&source, plan.node, complete)?;
        if complete || (plan.node.kind == "text/plain" && content.len() > max_bytes) {
            break;
        }
    }
    if format == BodyFormat::Text && plan.node.kind == "text/html" {
        content = html_to_text(content, context, plan.input_limit).await?;
    }
    let mut text = bound_text(content, max_bytes);
    text.truncated |= !complete;
    Ok(Some(Body { source_part: plan.part.to_owned(), text }))
}
