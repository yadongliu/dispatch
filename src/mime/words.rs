//! RFC 2047 encoded words, read as leniently as libmime reads them.

use super::charset;
use crate::js::number::is_space;

const JOIN: &str = "__\0JOIN\0__";

struct Word<'a> {
    charset: &'a str,
    encoding: u8,
    text: &'a str,
    /// Source length.
    length: usize,
}
/// `=?charset?encoding?text?=` at the start of `input`.
fn word(input: &str) -> Option<Word<'_>> {
    let rest = input.strip_prefix("=?")?;
    let (charset, rest) = rest.split_once('?')?;
    let encoding = *rest.as_bytes().first()?;
    let (text, rest) = rest.get(1..)?.strip_prefix('?')?.split_once('?')?;
    if charset.is_empty() || !rest.starts_with('=') || !matches!(encoding, b'q' | b'Q' | b'b' | b'B') {
        return None;
    }
    Some(Word { charset, encoding: encoding.to_ascii_uppercase(), text, length: input.len() - rest.len() + 1 })
}

pub fn has_word(input: &str) -> bool {
    input.match_indices("=?").any(|(at, _)| word(&input[at..]).is_some())
}

/// Calls `replace` at every "=?" with the rest of the input; it returns what to write and how much it used.
fn rewrite(input: &str, mut replace: impl FnMut(&str) -> Option<(String, usize)>) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find("=?") {
        output.push_str(&rest[..at]);
        rest = &rest[at..];
        match replace(rest) {
            Some((text, used)) => {
                output.push_str(&text);
                rest = &rest[used..];
            }
            None => {
                output.push('=');
                rest = &rest[1..];
            }
        }
    }
    output + rest
}
/// Replaces the space between two neighbouring words, when `between` gives something else.
fn respace(input: &str, between: impl Fn(&Word, &Word, &str) -> Option<&'static str>) -> String {
    rewrite(input, |rest| {
        let left = word(rest)?;
        let after = &rest[left.length..];
        let next = after.trim_start_matches(is_space);
        let right = word(next)?;
        let space = &after[..after.len() - next.len()];
        let replacement = between(&left, &right, space)?;
        Some((format!("{}{replacement}", &rest[..left.length]), left.length + space.len()))
    })
}

pub fn decode_words(input: &str) -> String {
    if !input.contains("=?") {
        return join(input);
    }
    let mut text = input.to_owned();
    // A character may be cut between two words, so neighbours are joined before decoding.
    for encoding in *b"BQ" {
        text = respace(&text, |left, right, _| {
            let same = left.encoding == encoding && right.encoding == encoding;
            (same && charset::normalize(left.charset) == charset::normalize(right.charset)).then_some(JOIN)
        });
    }
    text = join(&text);
    text = respace(&text, |_, _, space| (!space.is_empty()).then_some(""));
    rewrite(&text, |rest| {
        let word = word(rest)?;
        let named = word.charset.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-*".contains(&byte));
        named.then(|| (decode_word(&word), word.length))
    })
}
/// Drops the markers together with the end and the start of the words on either side.
fn join(text: &str) -> String {
    let mut parts = text.split(JOIN);
    let mut output = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        if output.ends_with("?=") {
            output.truncate(output.len() - 2);
        }
        let start = part.strip_prefix("=?").and_then(|rest| {
            let (charset, rest) = rest.split_once('?')?;
            let rest = rest.strip_prefix(['q', 'Q', 'b', 'B'])?.strip_prefix('?')?;
            (!charset.is_empty()).then_some(rest)
        });
        output.push_str(start.unwrap_or(part));
    }
    output
}

fn decode_word(word: &Word) -> String {
    // RFC 2231 adds a language after an asterisk.
    let charset = word.charset.split('*').next().unwrap_or_default();
    let bytes = if word.encoding == b'Q' { quoted(word.text) } else { base64(word.text) };
    charset::decode(&bytes, charset)
}
fn quoted(text: &str) -> Vec<u8> {
    let hex = |byte: Option<&u8>| byte.and_then(|byte| char::from(*byte).to_digit(16)).map(|digit| digit as u8);
    // Space inside an escape is a badly placed line break.
    let mut cleaned = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('=') {
        cleaned.push_str(&rest[..=at]);
        rest = &rest[at + 1..];
        let next = rest.trim_start_matches(is_space);
        if hex(next.as_bytes().first()).is_some() {
            rest = next;
        }
    }
    cleaned.push_str(rest);
    let bytes = cleaned.replace(|c| c == '_' || is_space(c), " ").into_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'=' {
            if let (Some(high), Some(low)) = (hex(bytes.get(index + 1)), hex(bytes.get(index + 2))) {
                output.push(high << 4 | low);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    output
}
/// Each run between padding decodes on its own; characters outside the alphabet are skipped.
pub fn base64(text: &str) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len() * 3 / 4);
    for segment in text.split('=') {
        let (mut bits, mut count) = (0u32, 0);
        for byte in segment.bytes() {
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => continue,
            };
            bits = bits << 6 | u32::from(value);
            count += 6;
            if count >= 8 {
                count -= 8;
                output.push((bits >> count) as u8);
            }
        }
    }
    output
}
