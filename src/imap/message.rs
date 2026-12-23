//! What a FETCH response says about a message.

use super::parse::{Response, Token};
use crate::js::{date_parser, number};
use crate::mime::{charset, words::decode_words};
use std::collections::HashMap;

/// Bounds the total length of part numbers, which grow with every level of nesting.
const MAX_PART_NUMBER_COST: usize = 4_000_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Address {
    pub name: String,
    pub address: String,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Envelope {
    /// Milliseconds since the epoch, when the date is readable.
    pub date: Option<i64>,
    pub subject: Option<String>,
    pub from: Vec<Address>,
    pub reply_to: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub in_reply_to: Option<String>,
    pub message_id: Option<String>,
}
pub type Parameters = Vec<(String, String)>;
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Part {
    /// Its address in FETCH commands. The outermost multipart has none.
    pub part: Option<String>,
    /// Lower case, as in `text/plain`.
    pub kind: String,
    pub parameters: Parameters,
    pub id: Option<String>,
    pub encoding: Option<String>,
    pub size: Option<f64>,
    pub disposition: Option<String>,
    pub disposition_parameters: Parameters,
    pub children: Vec<Part>,
}
impl Part {
    pub fn parameter(&self, name: &str) -> Option<&str> {
        find(&self.parameters, name)
    }
    pub fn filename(&self) -> Option<&str> {
        find(&self.disposition_parameters, "filename").or_else(|| self.parameter("name"))
    }
}
fn find<'a>(parameters: &'a Parameters, name: &str) -> Option<&'a str> {
    parameters.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

/// One FETCH response. A field is absent when the server did not send it in a readable form.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub seq: u32,
    pub uid: Option<u32>,
    pub flags: Option<Vec<String>>,
    pub envelope: Option<Envelope>,
    pub structure: Option<Part>,
    pub internal_date: Option<i64>,
    pub headers: Option<Vec<u8>>,
    pub parts: HashMap<String, Vec<u8>>,
}
/// Servers may answer for one message in several responses; later values win.
impl Row {
    pub fn merge(&mut self, next: Row) {
        fn take<T>(current: &mut Option<T>, next: Option<T>) {
            if next.is_some() {
                *current = next;
            }
        }
        take(&mut self.uid, next.uid);
        take(&mut self.flags, next.flags);
        take(&mut self.envelope, next.envelope);
        take(&mut self.structure, next.structure);
        take(&mut self.internal_date, next.internal_date);
        take(&mut self.headers, next.headers);
        self.parts.extend(next.parts);
    }
    pub fn read(response: &Response) -> Self {
        let mut row = Row { seq: response.command.parse().unwrap_or(0), ..Row::default() };
        let items = response.attributes.get(1).and_then(Token::list).unwrap_or_default();
        for pair in items.as_chunks::<2>().0 {
            let (Token::Atom { text, section }, value) = (&pair[0], &pair[1]) else { continue };
            let name = text.to_lowercase();
            if let Some(section) = section {
                row.section(section, value);
                continue;
            }
            match name.as_str() {
                "uid" => row.uid = value.text().and_then(|uid| uint(&uid)).filter(|uid| *uid > 0),
                "flags" => row.flags = Some(unique(value.strings())),
                "envelope" => row.envelope = value.list().map(envelope),
                "bodystructure" => row.structure = value.list().and_then(structure),
                "internaldate" => row.internal_date = value.text().and_then(|date| date_parser::parse(&date)),
                _ => {}
            }
        }
        row
    }
    fn section(&mut self, section: &[Token], value: &Token) {
        let Some(name) = section.first().and_then(Token::text) else { return };
        let name = name.to_lowercase();
        let name = name.split(".fields").next().unwrap_or_default();
        let Some(bytes) = value.bytes() else {
            self.parts.remove(name);
            return;
        };
        if name == "header" {
            self.headers = Some(bytes.to_vec());
        } else {
            self.parts.insert(name.to_owned(), bytes.to_vec());
        }
    }
}

/// A decimal number of at most 32 bits.
pub fn uint(text: &str) -> Option<u32> {
    let decimal = (1..=10).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit());
    if decimal {
        text.parse().ok()
    } else {
        None
    }
}
pub fn unique(values: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    values.into_iter().filter(|value| seen.insert(value.clone())).collect()
}

/// Whether the server gave a value at all. An empty quoted string counts as none.
fn given(token: Option<&Token>) -> Option<&Token> {
    token.filter(|token| match token {
        Token::Atom { text, .. } | Token::Text(text) => !text.is_empty(),
        Token::Literal(_) => true,
        Token::Nil | Token::List(_) => false,
    })
}
fn string(token: Option<&Token>) -> String {
    token.and_then(Token::text).map(|text| text.into_owned()).unwrap_or_default()
}
fn trimmed(token: Option<&Token>) -> Option<String> {
    given(token).map(|token| string(Some(token)).trim_matches(number::is_space).to_owned())
}

fn addresses(token: Option<&Token>) -> Vec<Address> {
    let entries = token.and_then(Token::list).unwrap_or_default().iter().filter_map(Token::list);
    // Entries without a host mark the start and end of a group.
    let entries = entries.filter(|entry| !string(entry.get(3)).is_empty());
    let address = |entry: &[Token]| {
        let mut name = decode_words(&string(entry.first()));
        if name.encode_utf16().count() > 2 && name.starts_with('"') && name.ends_with('"') {
            name = name[1..name.len() - 1].to_owned();
        }
        Address { name, address: format!("{}@{}", string(entry.get(2)), string(entry.get(3))) }
    };
    entries.map(address).collect()
}
pub fn envelope(fields: &[Token]) -> Envelope {
    Envelope {
        date: given(fields.first()).and_then(|date| date_parser::parse(&string(Some(date)))),
        subject: given(fields.get(1)).map(|subject| decode_words(&string(Some(subject)))),
        from: addresses(fields.get(2)),
        reply_to: addresses(fields.get(4)),
        to: addresses(fields.get(5)),
        cc: addresses(fields.get(6)),
        in_reply_to: trimmed(fields.get(8)),
        message_id: trimmed(fields.get(9)),
    }
}

fn set(parameters: &mut Parameters, key: String, value: String) {
    match parameters.iter_mut().find(|(name, _)| *name == key) {
        Some(entry) => entry.1 = value,
        None => parameters.push((key, value)),
    }
}
/// `charset'language'text` in a parameter that is not marked as encoded. Some clients send this.
fn unmarked_encoding(filename: &str) -> Option<String> {
    let mut fields = filename.split('\'');
    let (name, language, text) = (fields.next()?, fields.next()?, fields.next()?);
    let named = !name.is_empty()
        && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte));
    let begins = text
        .chars()
        .next()
        .is_some_and(|c| !(matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}') || c >= '\u{80}'));
    let valid = named && begins && language.bytes().all(|byte| byte.is_ascii_lowercase()) && charset::is_known(name);
    valid.then(|| format!("{name}''{text}"))
}
/// Splits `filename*1*` into the name, the position, and whether the value may name a charset.
fn continuation(key: &str) -> Option<(&str, u64, bool)> {
    let marked = key.strip_suffix('*');
    let rest = marked.unwrap_or(key);
    let digits = rest.len() - rest.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits > 0 {
        if let Some(name) = rest[..rest.len() - digits].strip_suffix('*') {
            return Some((name, rest[rest.len() - digits..].parse().unwrap_or(u64::MAX), marked.is_some()));
        }
    }
    marked.map(|name| (name, 0, true))
}
/// RFC 2231 parameters, joined and decoded.
pub fn parameters(token: Option<&Token>) -> Parameters {
    let mut plain = Parameters::new();
    for pair in token.and_then(Token::list).unwrap_or_default().as_chunks::<2>().0 {
        set(&mut plain, string(pair.first()).to_lowercase(), decode_words(&string(pair.get(1))));
    }
    if find(&plain, "filename*").is_none_or(str::is_empty) {
        if let Some(encoded) = find(&plain, "filename").and_then(unmarked_encoding) {
            set(&mut plain, "filename*".into(), encoded);
        }
    }
    let mut result = Parameters::new();
    struct Joined {
        name: String,
        charset: Option<String>,
        values: Vec<(u64, String)>,
    }
    let mut joined: Vec<Joined> = vec![];
    for (key, value) in plain {
        let Some((name, position, marked)) = continuation(&key) else {
            result.push((key, value));
            continue;
        };
        let at = joined.iter().position(|entry| entry.name == name).unwrap_or_else(|| {
            joined.push(Joined { name: name.to_owned(), charset: None, values: vec![] });
            joined.len() - 1
        });
        let mut fields = value.splitn(3, '\'');
        let mut text = value.as_str();
        if let (0, true, Some(charset), Some(_), Some(rest)) =
            (position, marked, fields.next(), fields.next(), fields.next())
        {
            joined[at].charset = Some(if charset.is_empty() { "utf-8".into() } else { charset.to_owned() });
            text = rest;
        }
        let text = text.to_owned();
        joined[at].values.push((position, text));
    }
    for mut entry in joined {
        entry.values.sort_by_key(|(position, _)| *position);
        let value: String = entry.values.into_iter().map(|(_, value)| value).collect();
        let value = match entry.charset {
            Some(charset) => {
                let mut escaped = String::new();
                for c in value.chars() {
                    match c {
                        ' ' => escaped.push('_'),
                        '%' => escaped.push('='),
                        '=' | '?' | '_' => escaped.push_str(&format!("={:02x}", c as u32)),
                        c if number::is_space(c) => escaped.push_str(&format!("={:02x}", c as u32)),
                        c => escaped.push(c),
                    }
                }
                decode_words(&format!("=?{charset}?Q?{escaped}?="))
            }
            None => decode_words(&value),
        };
        set(&mut result, entry.name, value);
    }
    result
}

/// `None` when the numbering alone would be unreasonably large.
pub fn structure(entry: &[Token]) -> Option<Part> {
    walk(entry, String::new(), 0, &mut 0)
}
fn walk(node: &[Token], number: String, depth: usize, cost: &mut usize) -> Option<Part> {
    *cost += depth;
    if *cost > MAX_PART_NUMBER_COST {
        return None;
    }
    let lower = |token: Option<&Token>| string(token).to_lowercase();
    let present = |token: Option<&Token>| token.is_some_and(|token| *token != Token::Nil);
    let mut part = Part { part: (!number.is_empty()).then(|| number.clone()), ..Part::default() };
    let children = node.iter().take_while(|token| token.list().is_some()).count();
    let mut at;
    if children > 0 {
        let prefix = if number.is_empty() { number } else { number + "." };
        for (index, child) in node[..children].iter().enumerate() {
            part.children.push(walk(child.list()?, format!("{prefix}{}", index + 1), depth + 1, cost)?);
        }
        part.kind = format!("multipart/{}", lower(node.get(children)));
        part.parameters = parameters(node.get(children + 1));
        at = children + 2;
    } else {
        part.kind = format!("{}/{}", lower(node.first()), lower(node.get(1)));
        part.parameters = parameters(node.get(2));
        part.id = present(node.get(3)).then(|| string(node.get(3)));
        part.encoding = present(node.get(5)).then(|| lower(node.get(5)));
        let size = number::parse(&string(node.get(6)));
        part.size = present(node.get(6)).then_some(if size.is_nan() { 0.0 } else { size });
        at = 7;
        if part.kind == "message/rfc822" {
            // The envelope, the structure of the enclosed message, and its line count.
            if present(node.get(at + 1)) {
                let enclosed = node[at + 1].list().unwrap_or_default();
                part.children.push(walk(enclosed, number, depth, cost)?);
            }
            at += 3;
        }
        // Some servers leave out the line count, which shifts what follows by one.
        let is_list = |at: usize| node.get(at).is_some_and(|token| token.list().is_some());
        if part.kind.starts_with("text/") && !(node.len() == 11 && is_list(at + 1) && !is_list(at + 2)) {
            at += 1;
        }
        // The MD5 digest.
        at += 1;
    }
    if let Some([kind, rest @ ..]) = node.get(at).and_then(Token::list) {
        part.disposition = Some(lower(Some(kind)));
        part.disposition_parameters = parameters(rest.first());
    }
    Some(part)
}
