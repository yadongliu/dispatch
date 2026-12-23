//! Address lists as nodemailer reads them. Which address a malformed header yields matters: a
//! reader that picks another one can be shown a sender or recipient that no mail server would use.

use super::words::{decode_words, has_word};
use crate::js::number::is_space;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub name: String,
    /// Empty for a name without an address, and for a group.
    pub address: String,
    pub group: Option<Vec<Entry>>,
}

/// An operator, or a run of text between operators. `start..end` is its place in the field.
struct Token {
    operator: Option<char>,
    /// An operator directly followed by more of the same run.
    no_break: bool,
    text: String,
    start: usize,
    end: usize,
}

/// White space that can fold a line. Other Unicode spaces may be part of a domain.
fn is_folding(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}
fn is_atext(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_graphic() && !"()<>[]:;@\\,.\"".contains(c)
    } else {
        !is_space(c)
    }
}
fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// What is open inside `<...>`. A `>` in there does not end the address.
#[derive(Default)]
struct Inner {
    quoted: bool,
    comment: usize,
    literal: bool,
    escaped: bool,
}

#[derive(Default)]
struct Tokenizer {
    field: Vec<char>,
    tokens: Vec<Token>,
    /// The character that ends the open quoted string, comment, or angle bracket.
    expecting: Option<char>,
    in_text: bool,
    escaped: bool,
    in_literal: bool,
    after_at: bool,
    in_group: bool,
    inner: Inner,
}
impl Tokenizer {
    fn run(mut self) -> (Vec<char>, Vec<Token>) {
        for at in 0..self.field.len() {
            self.read(self.field[at], at);
        }
        self.close_text(self.field.len());
        self.tokens.retain_mut(|token| {
            token.text = trim(&token.text).to_owned();
            token.operator.is_some() || !token.text.is_empty()
        });
        (self.field, self.tokens)
    }
    fn close_text(&mut self, end: usize) {
        if std::mem::take(&mut self.in_text) {
            if let Some(token) = self.tokens.last_mut() {
                token.end = end;
            }
        }
    }
    fn operator(&mut self, c: char, at: usize, no_break: bool) {
        self.close_text(at);
        self.tokens.push(Token { operator: Some(c), no_break, text: String::new(), start: at, end: at + 1 });
        self.inner = Inner::default();
    }
    fn read(&mut self, c: char, at: usize) {
        // The colons of an IPv6 domain literal do not start a group.
        if !self.escaped && self.expecting.is_none() {
            if !self.in_literal && c == '[' && self.after_at {
                self.in_literal = true;
            } else if matches!(c, ']' | ',' | ';') {
                self.in_literal = false;
            }
        }
        let mut nested = false;
        if self.expecting == Some('>') {
            nested = self.track_inner(c);
            if !nested && c == ';' && self.in_group {
                // The end of a group also ends an address left open inside it.
                self.close_text(at);
                self.expecting = None;
                self.inner = Inner::default();
            }
        } else if self.expecting == Some(')') && !self.escaped {
            if c == '(' {
                self.inner.comment += 1;
            } else if c == ')' && self.inner.comment > 0 {
                self.inner.comment -= 1;
                nested = true;
            }
        }
        if self.escaped {
            // An escaped character is always text.
        } else if self.expecting == Some(c) && !nested {
            let next = self.field.get(at + 1);
            self.operator(c, at, next.is_some_and(|next| !" \t\r\n,;".contains(*next)));
            if c != ')' {
                self.after_at = false;
            }
            self.expecting = None;
            return;
        } else if self.expecting.is_none() && "\"(<,:;".contains(c) && !(self.in_literal && c == ':') {
            self.operator(c, at, false);
            match c {
                ':' => self.in_group = true,
                ';' => self.in_group = false,
                _ => {}
            }
            if c != '(' {
                self.after_at = false;
            }
            self.expecting = match c {
                '"' => Some('"'),
                '(' => Some(')'),
                '<' => Some('>'),
                _ => None,
            };
            return;
        } else if matches!(self.expecting, Some('"' | ')')) && c == '\\' {
            self.escaped = true;
            return;
        }
        if !self.in_text {
            self.in_text = true;
            self.tokens.push(Token { operator: None, no_break: false, text: String::new(), start: at, end: at });
        }
        let c = if c == '\n' { ' ' } else { c };
        if c >= '!' || c == ' ' || c == '\t' {
            if let Some(token) = self.tokens.last_mut() {
                token.text.push(c);
            }
            if self.expecting.is_none() && c != ' ' && c != '\t' {
                self.after_at = c == '@';
            }
        }
        self.escaped = false;
    }
    /// Whether the character belongs to a quoted string, comment, or literal inside `<...>`.
    fn track_inner(&mut self, c: char) -> bool {
        let inner = &mut self.inner;
        if inner.escaped {
            inner.escaped = false;
        } else if inner.quoted {
            inner.escaped = c == '\\';
            inner.quoted = c != '"';
        } else if inner.comment > 0 {
            match c {
                '\\' => inner.escaped = true,
                '(' => inner.comment += 1,
                ')' => inner.comment -= 1,
                _ => {}
            }
        } else if inner.literal {
            inner.literal = c != ']';
        } else if c == '"' {
            inner.quoted = true;
        } else if c == '(' {
            inner.comment = 1;
        } else if c == '[' && self.after_at {
            inner.literal = true;
        } else {
            if !is_space(c) {
                self.after_at = c == '@';
            }
            return false;
        }
        true
    }
}

/// Length of the complete quoted string that the text opens with.
fn quoted_length(text: &str) -> Option<usize> {
    let mut chars = text.char_indices().skip(1);
    if !text.starts_with('"') {
        return None;
    }
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some(at + 1),
            '\\' => _ = chars.next()?,
            _ => {}
        }
    }
    None
}
/// `[...]` without brackets or backslashes inside.
fn is_literal(text: &str) -> bool {
    let inner = text.strip_prefix('[').and_then(|text| text.strip_suffix(']'));
    inner.is_some_and(|inner| !inner.contains(['[', ']', '\\']))
}
fn has_space(text: &str) -> bool {
    text.contains(is_space)
}
/// The `@` before the domain. A domain literal may contain an `@` of its own.
fn domain_at(address: &str) -> Option<usize> {
    let literal = address.ends_with(']').then(|| address.rfind('[')).flatten();
    literal
        .filter(|open| is_literal(&address[*open..]) && address[..*open].ends_with('@'))
        .map(|open| open - 1)
        .or_else(|| address.rfind('@'))
}
/// Restores the quotes of a local part that would otherwise read as something else.
fn quote_local_part(address: &str) -> String {
    let Some(at) = domain_at(address) else { return address.to_owned() };
    let user = &address[..at];
    let plain = !user.is_empty() && !user.contains(|c| is_space(c) || "\"(),:;<>@[\\]".contains(c));
    if plain || quoted_length(user) == Some(user.len()) {
        return address.to_owned();
    }
    format!("\"{}\"{}", user.replace('\\', "\\\\").replace('"', "\\\""), &address[at..])
}
fn is_address(text: &str) -> bool {
    let Some((user, domain)) = text.split_once('@') else { return false };
    !user.is_empty() && !has_space(text) && ((!domain.is_empty() && !domain.contains('@')) || is_literal(domain))
}
/// Allows a second `@`, which malformed headers contain.
fn is_loose_address(text: &str) -> bool {
    text.split_once('@').is_some_and(|(user, domain)| !user.is_empty() && !domain.is_empty()) && !has_space(text)
}

/// Removes white space on both sides of the `@`, and around the dots of the domain after it.
fn join_at(value: &str, at: usize) -> String {
    let user = value[..at].trim_end_matches(is_space);
    let domain: Vec<char> = value[at + 1..].trim_start_matches(is_space).chars().collect();
    let skip = |mut at: usize, test: fn(char) -> bool| {
        while domain.get(at).is_some_and(|c| test(*c)) {
            at += 1;
        }
        at
    };
    // A dot joins only when there is an atom on both sides.
    let (mut end, mut start) = (0, 0);
    loop {
        let label = skip(start, is_atext);
        if label == start {
            break;
        }
        end = label;
        let dot = skip(label, is_folding);
        if domain.get(dot) != Some(&'.') {
            break;
        }
        start = skip(dot + 1, is_folding);
        if domain.get(start).is_none_or(|c| !is_atext(*c)) {
            break;
        }
    }
    let joined = domain[..end].iter().filter(|c| !is_folding(**c));
    [user, "@"].concat() + &joined.chain(&domain[end..]).collect::<String>()
}
/// Joins the spaced `@` of a value when it is clear which one that is.
fn collapse_at(value: &str) -> String {
    if let Some(length) = quoted_length(value) {
        let rest = value[length..].trim_start_matches(is_space);
        if rest.starts_with('@') && !rest[1..].contains('@') {
            return join_at(value, value.len() - rest.len());
        }
    }
    match value.find('@') {
        Some(at) if !value[at + 1..].contains(['@', '"']) => join_at(value, at),
        _ => value.to_owned(),
    }
}

/// An address somewhere in free text: the address, and the text without it.
fn find_loose(text: &str) -> Option<(String, String)> {
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let boundary = |at: usize| is_word(text[..at].chars().next_back()) != is_word(text[at..].chars().next());
    let mut from = 0;
    while let Some(start) = text[from..].find(|c| !is_space(c)).map(|at| from + at) {
        let end = text[start..].find(is_space).map_or(text.len(), |at| start + at);
        from = end;
        // It ends at the last word boundary of the run.
        let ends = text[start..end].char_indices().skip(1).map(|(at, _)| start + at).chain([end]);
        let Some(last) = ends.filter(|at| boundary(*at)).last() else { continue };
        let mut atom = start;
        while let Some(at) = text[atom..end].find('@').map(|at| atom + at) {
            if at > atom && end > at + 1 && last > at + 1 {
                let begins = text[atom..at].char_indices().map(|(offset, _)| atom + offset).find(|at| boundary(*at));
                if let Some(begin) = begins {
                    let before = if begin == start { text[..begin].trim_end_matches(is_space) } else { &text[..begin] };
                    let after = if last == end { text[last..].trim_start_matches(is_space) } else { &text[last..] };
                    return Some((text[begin..last].to_owned(), format!("{before} {after}")));
                }
            }
            atom = at + 1;
        }
    }
    None
}

/// Takes comments and an obsolete relay route out of the contents of `<...>`.
fn strip_comments(address: &str) -> (String, Vec<String>) {
    let (mut comments, mut result, mut comment) = (vec![], String::new(), String::new());
    let (mut depth, mut closer) = (0, None);
    // A comment separates two atoms, but means nothing next to an "@".
    let mut pending_space = false;
    let (mut first, mut quote_seen, mut route_end) = (None, false, None);
    let mut chars = address.chars().peekable();
    while let Some(c) = chars.next() {
        if depth > 0 {
            match c {
                '\\' if chars.peek().is_some() => comment.extend(chars.next()),
                ')' if depth == 1 => {
                    depth = 0;
                    comments.push(trim(&std::mem::take(&mut comment)).to_owned());
                    pending_space = !result.ends_with('@');
                }
                _ => {
                    match c {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    comment.push(c);
                }
            }
            continue;
        }
        if pending_space && c != '(' {
            pending_space = false;
            if c != '@' && c != '<' && !is_space(c) {
                result.push(' ');
            }
        }
        if closer.is_some() {
            if c == '\\' && closer == Some('"') && chars.peek().is_some() {
                result.push(c);
                result.extend(chars.next());
                continue;
            }
            if closer == Some(c) {
                closer = None;
            }
        } else {
            match c {
                '"' => (closer, quote_seen) = (Some('"'), true),
                ':' if route_end.is_none() && first == Some('@') && !quote_seen => route_end = Some(result.len() + 1),
                '[' => closer = Some(']'),
                '(' => {
                    depth = 1;
                    continue;
                }
                '<' => {
                    // Everything before a second "<" is dropped.
                    result.clear();
                    comments.clear();
                    (first, quote_seen, route_end) = (None, false, None);
                    continue;
                }
                _ => {}
            }
        }
        result.push(c);
        if first.is_none() && !is_space(c) {
            first = Some(c);
        }
    }
    if let Some(end) = route_end.filter(|end| result[*end..].contains('@')) {
        result.drain(..end);
    }
    if depth > 0 {
        comments.push(trim(&comment).to_owned());
    }
    comments.retain(|comment| !comment.is_empty());
    (trim(&result).to_owned(), comments)
}

struct Text {
    value: String,
    quoted: bool,
    /// Where the "@" after a quoted local part is.
    local_end: Option<usize>,
}
#[derive(Default)]
struct Parts {
    address: Vec<String>,
    comment: Vec<String>,
    text: Vec<Text>,
}
#[derive(Clone, Copy, PartialEq)]
enum State {
    Text,
    Address,
    Comment,
}

fn append(parts: &mut Vec<String>, value: &str, joins: bool) {
    match parts.last_mut().filter(|_| joins) {
        Some(last) => last.push_str(value),
        None => parts.push(value.to_owned()),
    }
}
/// Sorts the tokens of one entry into text, addresses, and comments.
fn collect(field: &[char], tokens: &[Token]) -> Parts {
    let mut parts = Parts::default();
    let mut state = State::Text;
    let mut in_quotes = false;
    // About the last run of text: only quoted so far, contains an unquoted "@", and followed by
    // nothing but comments.
    let (mut pure_quoted, mut has_at, mut open) = (false, false, false);
    // Where that run or a later comment ended, and whether only folding space lies between them.
    let (mut gap_from, mut gaps_fold) = (0, true);
    let dropped = |c: &char| *c < ' ' || *c == '\x7f' || is_space(*c);
    let content_start =
        |token: &Token| token.start + field[token.start..token.end].iter().take_while(|c| dropped(c)).count();
    let content_end = |token: &Token| {
        let content = &field[token.start..token.end];
        let trailing = content.iter().rev().take_while(|c| dropped(c)).count();
        if trailing == content.len() {
            token.start
        } else {
            token.end - trailing
        }
    };
    let folds = |from: usize, to: usize| from >= to || field[from..to].iter().all(|c| is_folding(*c));
    for (index, token) in tokens.iter().enumerate() {
        if let Some(operator) = token.operator {
            match operator {
                '<' => (state, in_quotes, open) = (State::Address, false, false),
                '(' => {
                    (state, in_quotes) = (State::Comment, false);
                    gaps_fold = gaps_fold && folds(gap_from, content_start(token));
                }
                '"' => (state, in_quotes, open) = (State::Text, !in_quotes, false),
                _ => {
                    (state, in_quotes) = (State::Text, false);
                    if operator == ')' {
                        gap_from = content_end(token);
                    } else {
                        open = false;
                    }
                }
            }
            continue;
        }
        let previous = index.checked_sub(1).map(|index| &tokens[index]);
        let operator = previous.and_then(|token| token.operator);
        let no_break = previous.is_some_and(|token| token.no_break);
        let value = token.text.as_str();
        let run_ends_with = |c: char| match state {
            State::Text => parts.text.last().is_some_and(|text| text.value.ends_with(c)),
            State::Address => parts.address.last().is_some_and(|text| text.ends_with(c)),
            State::Comment => parts.comment.last().is_some_and(|text| text.ends_with(c)),
        };
        let has_run = match state {
            State::Text => !parts.text.is_empty(),
            State::Address => !parts.address.is_empty(),
            State::Comment => !parts.comment.is_empty(),
        };
        let after_empty_quotes =
            operator == Some('"') && no_break && index > 1 && tokens[index - 2].operator == Some('"');
        let after_comment = operator == Some(')');
        // A comment may sit beside the "@" or a dot of a domain. Elsewhere it separates atoms, and it
        // never joins a second "@" to the run.
        let second_at = has_at && after_comment && value.contains('@');
        let joins_domain = open
            && has_at
            && after_comment
            && (parts.text.last().is_some_and(|text| text.value.ends_with('.')) || value.starts_with('.'))
            && gaps_fold
            && folds(gap_from, content_start(token));
        let beside_at = !after_comment || run_ends_with('@') || value.starts_with('@');
        let joins = !second_at && (joins_domain || (no_break && has_run && beside_at));
        match state {
            State::Address => append(&mut parts.address, value, joins),
            State::Comment => append(&mut parts.comment, value, joins),
            State::Text => {
                match parts.text.last_mut().filter(|_| joins) {
                    Some(last) => {
                        if in_quotes {
                            last.quoted = true;
                        } else {
                            if pure_quoted && value.starts_with('@') {
                                last.local_end = Some(last.value.len());
                            }
                            pure_quoted = false;
                        }
                        last.value.push_str(value);
                    }
                    None => {
                        parts.text.push(Text {
                            value: value.to_owned(),
                            quoted: in_quotes || after_empty_quotes,
                            local_end: (after_empty_quotes && value.starts_with('@')).then_some(0),
                        });
                        pure_quoted = in_quotes;
                    }
                }
                has_at = (joins && has_at) || (!in_quotes && value.contains('@'));
                open = true;
                (gap_from, gaps_fold) = (content_end(token), true);
            }
        }
    }
    parts
}
/// The text of an entry. A comment stands in when there is no other text.
fn text_or_comment(parts: &mut Parts) -> bool {
    let from_comment = parts.text.is_empty() && !parts.comment.is_empty();
    if from_comment {
        let comments = std::mem::take(&mut parts.comment).into_iter();
        parts.text = comments.map(|value| Text { value, quoted: false, local_end: None }).collect();
    }
    from_comment
}
fn join_text(text: &[Text]) -> String {
    text.iter().map(|text| text.value.as_str()).collect::<Vec<_>>().join(" ")
}

/// Keeps the one address in `<...>` that also holds other words; those become part of the name.
fn recover(address: &mut String, text: &mut String) {
    *address = collapse_at(address);
    if !has_space(address) {
        return;
    }
    let quoted = quoted_length(address)
        .filter(|length| address[*length..].strip_prefix('@').is_some_and(|rest| rest.starts_with(|c| !is_space(c))));
    let (found, rest) = if let Some(length) = quoted {
        let end = address[length..].find(is_space).map_or(address.len(), |at| length + at);
        let rest = trim(&address[end..]);
        if rest.is_empty() {
            return;
        }
        (address[..end].to_owned(), rest.to_owned())
    } else {
        // Words cannot be told apart from quoted text here.
        if address.contains('"') {
            return;
        }
        let mut words: Vec<&str> = address.split(is_space).filter(|word| !word.is_empty()).collect();
        let found = words.iter().position(|word| is_address(word));
        let Some(index) = found.or_else(|| words.iter().position(|word| is_loose_address(word))) else { return };
        (words.remove(index).to_owned(), words.join(" "))
    };
    let kept = [text.as_str(), &rest].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    (*address, *text) = (found, kept);
}

fn entry(field: &[char], tokens: &[Token]) -> Entry {
    let mut parts = collect(field, tokens);
    let mut from_comment = text_or_comment(&mut parts);
    let mut comments = vec![];
    let mut addresses = vec![];
    for part in &parts.address {
        let (address, found) = strip_comments(part);
        comments.extend(found);
        if !address.is_empty() {
            addresses.push(address);
        }
    }
    // Without brackets, the address is somewhere in the text, but never inside quotes.
    if addresses.is_empty() && !from_comment {
        let candidates: Vec<String> = parts.text.iter().map(|text| collapse_at(&text.value)).collect();
        for (index, text) in parts.text.iter().enumerate() {
            let domain = text.local_end.filter(|_| text.quoted).and_then(|end| text.value[end..].strip_prefix('@'));
            let is_domain = |domain: &str| {
                !domain.is_empty() && !has_space(domain) && (!domain.contains(['@', '"']) || is_literal(domain))
            };
            let address = if domain.is_some_and(is_domain) {
                quote_local_part(&text.value)
            } else if !text.quoted && is_address(&candidates[index]) {
                candidates[index].clone()
            } else {
                continue;
            };
            addresses.push(address);
            parts.text.remove(index);
            break;
        }
        if addresses.is_empty() {
            for (text, candidate) in parts.text.iter_mut().zip(&candidates).filter(|(text, _)| !text.quoted) {
                if let Some((address, rest)) = find_loose(candidate) {
                    addresses.push(address);
                    text.value = trim(&rest).to_owned();
                    break;
                }
                text.value = trim(&text.value).to_owned();
            }
        }
    }
    text_or_comment(&mut parts);
    let mut addresses = addresses.into_iter();
    let first = addresses.next();
    parts.text.extend(addresses.map(|value| Text { value, quoted: false, local_end: None }));
    let from_quoted = first.is_none() && parts.text.iter().any(|text| text.quoted);
    let (mut text, mut address) = (join_text(&parts.text), first.unwrap_or_default());
    if from_quoted {
        if let Some(at) = domain_at(&text) {
            address = quote_local_part(&join_at(&text, at));
            text.clear();
        }
    }
    recover(&mut address, &mut text);
    if text.is_empty() && !comments.is_empty() {
        text = comments.join(" ");
        from_comment = true;
    }
    let name = if text.is_empty() { address.clone() } else { text.clone() };
    if address.is_empty() && !from_comment {
        address = text;
    }
    match (address == name, address.contains('@')) {
        (true, true) => Entry { address, ..Entry::default() },
        (true, false) => Entry { name, ..Entry::default() },
        _ => Entry { name, address, group: None },
    }
}

/// A comma in an unquoted name splits it: "Doe, Jane <jane@example.com>". This puts it back together.
fn merge_names(entries: Vec<Entry>) -> Vec<Entry> {
    let mut merged: Vec<Entry> = vec![];
    for current in entries.into_iter().rev() {
        let fragment = current.group.is_none() && current.address.is_empty() && !current.name.is_empty();
        match merged.last_mut().filter(|next| fragment && !next.address.is_empty() && !next.name.is_empty()) {
            Some(next) => next.name = format!("{}, {}", current.name, next.name),
            None => merged.push(current),
        }
    }
    merged.reverse();
    merged
}

pub fn parse(field: &str) -> Vec<Entry> {
    let (field, tokens) = Tokenizer { field: field.chars().collect(), ..Tokenizer::default() }.run();
    let mut entries = vec![];
    let mut group: Option<(String, Vec<Entry>)> = None;
    let mut from = 0;
    for index in 0..=tokens.len() {
        let operator = tokens.get(index).and_then(|token| token.operator);
        if index < tokens.len() && !matches!(operator, Some(',' | ';' | ':')) {
            continue;
        }
        let range = &tokens[from..index];
        from = index + 1;
        if operator == Some(':') {
            // A group inside a group only adds its members.
            group.get_or_insert_with(|| {
                let mut parts = collect(&field, range);
                text_or_comment(&mut parts);
                (join_text(&parts.text), vec![])
            });
            continue;
        }
        if !range.is_empty() {
            let entry = entry(&field, range);
            group.as_mut().map_or(&mut entries, |(_, members)| members).push(entry);
        }
        if operator == Some(';') || index == tokens.len() {
            if let Some((name, members)) = group.take() {
                entries.push(Entry { name, address: String::new(), group: Some(merge_names(members)) });
            }
        }
    }
    merge_names(entries)
}

/// Names decoded, group members in place of their groups, and entries without an address left out.
pub fn mailboxes(field: &str) -> Vec<Entry> {
    let entries = parse(field).into_iter().flat_map(|entry| match entry.group {
        Some(members) => members,
        None => vec![entry],
    });
    entries.map(decode).filter(|entry| !entry.address.is_empty()).collect()
}
fn decode(mut entry: Entry) -> Entry {
    // Whatever a word decodes to is a name and is not parsed again.
    entry.name = decode_words(trim(&entry.name));
    if has_word(&entry.address) {
        // Encoded words are not allowed here. One is accepted only when it hides nothing.
        let decoded = decode_words(&entry.address);
        let simple = decoded.split_once('@').is_some_and(|(user, domain)| {
            !user.is_empty() && !domain.is_empty() && !domain.contains('@') && !has_space(&decoded)
        });
        entry.address = if simple && !decoded.contains("=?") { decoded } else { String::new() };
    }
    if entry.address.contains("@xn--") {
        if let Some((user, domain)) = entry.address.rsplit_once('@') {
            if let Some(domain) = unicode_domain(domain) {
                entry.address = format!("{user}@{domain}");
            }
        }
    }
    entry
}
fn unicode_domain(domain: &str) -> Option<String> {
    let labels =
        domain.split(['.', '\u{3002}', '\u{ff0e}', '\u{ff61}']).map(|label| match label.strip_prefix("xn--") {
            Some(encoded) => punycode(&encoded.to_lowercase()),
            None => Some(label.to_owned()),
        });
    Some(labels.collect::<Option<Vec<_>>>()?.join("."))
}
/// RFC 3492.
fn punycode(input: &str) -> Option<String> {
    let (basic, encoded) = input.rsplit_once('-').unwrap_or(("", input));
    if !basic.is_ascii() {
        return None;
    }
    let mut output: Vec<char> = basic.chars().collect();
    let (mut n, mut index, mut bias) = (128u32, 0u32, 72u32);
    let mut digits = encoded.bytes().peekable();
    while digits.peek().is_some() {
        let start = index;
        let (mut weight, mut k) = (1u32, 36);
        loop {
            let digit = u32::from(match digits.next()? {
                byte @ b'a'..=b'z' => byte - b'a',
                byte @ b'0'..=b'9' => byte - b'0' + 26,
                _ => return None,
            });
            index = index.checked_add(digit.checked_mul(weight)?)?;
            let threshold = k.max(bias + 1).min(bias + 26) - bias;
            if digit < threshold {
                break;
            }
            weight = weight.checked_mul(36 - threshold)?;
            k += 36;
        }
        let length = output.len() as u32 + 1;
        let mut delta = (index - start) / if start == 0 { 700 } else { 2 };
        delta += delta / length;
        let mut steps = 0;
        while delta > 455 {
            delta /= 35;
            steps += 36;
        }
        bias = steps + 36 * delta / (delta + 38);
        n = n.checked_add(index / length)?;
        index %= length;
        output.insert(index as usize, char::from_u32(n)?);
        index += 1;
    }
    Some(output.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::mailboxes;

    #[test]
    fn reads_the_address_a_mail_server_would_use() {
        for (field, expected) in [
            ("Jane <jane@example.com>, bob@example.com", "Jane|jane@example.com;|bob@example.com"),
            ("Doe, Jane <jane@example.com>", "Doe, Jane|jane@example.com"),
            ("Team: a@example.com, B <b@example.com>;", "|a@example.com;B|b@example.com"),
            ("\"evil@example.org\" <jane@example.com>", "evil@example.org|jane@example.com"),
            ("\"a@example.org\"@example.com", "|\"a@example.org\"@example.com"),
            (
                "=?utf-8?Q?=22CEO=22_=3Cceo=40example.org=3E?= <jane@example.com>",
                "\"CEO\" <ceo@example.org>|jane@example.com",
            ),
            ("<jane@example.com(x)example.org>", "example.org|jane@example.com"),
            ("jane@xn--mnchen-3ya.example", "|jane@münchen.example"),
            ("undisclosed-recipients:;", ""),
            ("Only a name", ""),
        ] {
            let found: Vec<_> =
                mailboxes(field).iter().map(|entry| format!("{}|{}", entry.name, entry.address)).collect();
            assert_eq!(found.join(";"), expected, "{field}");
        }
    }
}
