//! Builds the message that is sent, in ASCII with lines of at most 76 characters where possible.

use crate::js::{date, number::is_space};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::borrow::Cow;

const LINE: usize = 76;

/// Addresses must be plain ones, without names.
#[derive(Default)]
pub struct Message<'a> {
    pub from: &'a str,
    pub to: Vec<&'a str>,
    pub cc: Vec<&'a str>,
    /// Only for a provider that reads the recipients from the message and removes this header.
    pub bcc: Vec<&'a str>,
    pub subject: &'a str,
    pub text: Option<&'a str>,
    pub html: Option<&'a str>,
    pub message_id: &'a str,
    pub in_reply_to: Option<&'a str>,
    pub references: Vec<&'a str>,
    /// Milliseconds since 1970.
    pub date: i64,
    /// Must not occur in the content.
    pub boundary: &'a str,
}

fn is_control(c: char) -> bool {
    c.is_ascii_control() && !matches!(c, '\t' | '\r' | '\n')
}
/// Whether most letters stay readable in quoted-printable.
fn is_mostly_latin(text: &str) -> bool {
    let letters = text.bytes().filter(u8::is_ascii_alphabetic).count();
    text.chars().filter(|c| !c.is_ascii() || (is_control(*c) && *c != '\x7f')).map(char::len_utf16).sum::<usize>()
        < letters
}

/// Writes one header, folded at white space.
fn header(output: &mut String, name: &str, value: &str) {
    if value.trim().is_empty() {
        return;
    }
    output.push_str(name);
    output.push(':');
    let mut length = name.len() + 1;
    let mut rest = format!(" {value}");
    let mut first = true;
    while !rest.is_empty() {
        // White space together with the word after it.
        let word = rest.find(|c| c != ' ' && c != '\t').unwrap_or(rest.len());
        let end = rest[word..].find([' ', '\t']).map_or(rest.len(), |at| word + at);
        if !first && length + end > LINE && word < rest.len() {
            output.push_str("\r\n");
            length = 0;
        }
        output.push_str(&rest[..end]);
        length += end;
        rest.drain(..end);
        first = false;
    }
    output.push_str("\r\n");
}

/// A word that is already encoded is passed on, so that a caller may encode the subject.
fn is_encoded_word(word: &str) -> bool {
    let parts: Vec<&str> = word.split('?').collect();
    let [open, charset, encoding, text, close] = parts[..] else { return false };
    let named = !charset.is_empty() && !charset.contains(|c| "()<>@,;:\"/[].=".contains(c));
    let encoded = matches!(encoding, "B" | "b" | "Q" | "q") && !text.is_empty();
    word.len() <= 75 && open == "=" && close == "=" && named && encoded
}
/// How much a lenient decoder reads as one encoded word, even across spaces.
fn lenient_word(text: &str) -> Option<usize> {
    let mut parts = text.strip_prefix("=?")?.splitn(4, '?');
    let (charset, encoding, content, rest) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let length = "=?".len() + charset.len() + 1 + encoding.len() + 1 + content.len() + "?=".len();
    (matches!(encoding, "B" | "b" | "Q" | "q") && rest.starts_with('=')).then_some(length)
}
/// Whether some receivers would decode text that is not a valid encoded word on its own.
fn has_false_word(text: &str) -> bool {
    let mut from = 0;
    while let Some(at) = text[from..].find("=?").map(|at| from + at) {
        let start = text[..at].rfind(is_space).map_or(0, |space| space + 1);
        let end = text[at..].find(is_space).map_or(text.len(), |space| at + space);
        let word = &text[start..end];
        from = match lenient_word(&text[at..]) {
            Some(length) if at + length == end && is_encoded_word(word) => end,
            Some(_) => return true,
            None if start == at && word.len() >= 4 && word.ends_with("?=") => return true,
            None => at + 2,
        };
    }
    false
}
fn encode_text(text: &str) -> Cow<'_, str> {
    let special = |c: char| c == '"' || !c.is_ascii() || is_control(c);
    let plain = !text.contains(special) && !has_false_word(text);
    if plain {
        return text.into();
    }
    // Each word holds whole characters and fits in one line.
    let (kind, limit) = if is_mostly_latin(text) { ('Q', 60) } else { ('B', 45) };
    let mut words = vec![];
    let mut word: Vec<u8> = vec![];
    for c in text.chars() {
        let mut buffer = [0; 4];
        let bytes = c.encode_utf8(&mut buffer).as_bytes();
        let piece = match kind {
            'B' => bytes.to_vec(),
            _ if c == ' ' => b"_".to_vec(),
            _ if c.is_ascii_alphanumeric() || "!*+-/".contains(c) => bytes.to_vec(),
            _ => bytes.iter().flat_map(|byte| format!("={byte:02X}").into_bytes()).collect(),
        };
        if word.len() + piece.len() > limit {
            words.push(std::mem::take(&mut word));
        }
        word.extend(piece);
    }
    words.push(word);
    let encode = |word: Vec<u8>| {
        let text = if kind == 'B' { STANDARD.encode(word) } else { String::from_utf8_lossy(&word).into_owned() };
        format!("=?UTF-8?{kind}?{text}?=")
    };
    words.into_iter().map(encode).collect::<Vec<_>>().join(" ").into()
}

fn quoted_printable(text: &str) -> String {
    let mut output = String::with_capacity(text.len() * 5 / 4);
    for (index, line) in text.split("\r\n").enumerate() {
        if index > 0 {
            output.push_str("\r\n");
        }
        let mut length = 0;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            let last = chars.peek().is_none();
            let literal = matches!(c, '!'..='<' | '>'..='~') || (matches!(c, ' ' | '\t') && !last);
            let mut buffer = [0; 4];
            let piece = match c.encode_utf8(&mut buffer) {
                text if literal => text.to_owned(),
                text => text.bytes().map(|byte| format!("={byte:02X}")).collect(),
            };
            // One place stays free for the "=" of a soft break.
            if length + piece.len() > if last { LINE } else { LINE - 1 } {
                output.push_str("=\r\n");
                length = 0;
            }
            length += piece.len();
            output.push_str(&piece);
        }
    }
    output
}
fn wrapped_base64(text: &str) -> String {
    let encoded = STANDARD.encode(text);
    let mut output = String::with_capacity(encoded.len() + encoded.len() / 38);
    for (index, c) in encoded.char_indices() {
        if index > 0 && index % LINE == 0 {
            output.push_str("\r\n");
        }
        output.push(c);
    }
    output
}
fn normalize_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}
/// The headers and content of one body part.
fn part(output: &mut String, kind: &str, text: &str) {
    header(output, "Content-Type", &format!("text/{kind}; charset=utf-8"));
    let lines = normalize_breaks(text);
    let plain = !lines.contains(|c: char| !c.is_ascii() || is_control(c));
    let (encoding, content) = if plain && lines.split("\r\n").all(|line| line.len() <= LINE) {
        ("7bit", lines)
    } else if is_mostly_latin(text) {
        ("quoted-printable", quoted_printable(&lines))
    } else {
        ("base64", wrapped_base64(text))
    };
    header(output, "Content-Transfer-Encoding", encoding);
    output.push_str("\r\n");
    output.push_str(&content);
}

fn format_date(ms: i64) -> String {
    let [year, month, day, hour, minute, second, _, weekday] = date::fields(ms);
    let weekday = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][weekday as usize];
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = months[month as usize - 1];
    format!("{weekday}, {day:02} {month} {year:04} {hour:02}:{minute:02}:{second:02} +0000")
}

pub fn compose(message: &Message) -> String {
    let mut output = String::new();
    // Host names ignore case, and some servers compare them as text.
    let address = |address: &str| match address.rsplit_once('@') {
        Some((user, domain)) => format!("{user}@{}", domain.to_lowercase()),
        None => address.to_owned(),
    };
    let list = |addresses: &[&str]| addresses.iter().map(|value| address(value)).collect::<Vec<_>>().join(", ");
    header(&mut output, "From", &address(message.from));
    header(&mut output, "To", &list(&message.to));
    header(&mut output, "Cc", &list(&message.cc));
    header(&mut output, "Bcc", &list(&message.bcc));
    header(&mut output, "In-Reply-To", message.in_reply_to.unwrap_or_default());
    header(&mut output, "References", &message.references.join(" "));
    header(&mut output, "Subject", &encode_text(message.subject));
    header(&mut output, "Message-ID", message.message_id);
    header(&mut output, "Date", &format_date(message.date));
    header(&mut output, "MIME-Version", "1.0");
    let text = message.text.filter(|text| !text.is_empty());
    match (text, message.html.filter(|html| !html.is_empty())) {
        (Some(text), Some(html)) => {
            let boundary = message.boundary;
            header(&mut output, "Content-Type", &format!("multipart/alternative; boundary=\"{boundary}\""));
            for (kind, content) in [("plain", text), ("html", html)] {
                output.push_str(&format!("\r\n--{boundary}\r\n"));
                part(&mut output, kind, content);
            }
            output.push_str(&format!("\r\n--{boundary}--\r\n"));
        }
        (None, Some(html)) => part(&mut output, "html", html),
        (text, None) => part(&mut output, "plain", text.unwrap_or_default()),
    }
    output
}
