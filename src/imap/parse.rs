//! One server response as a tree of tokens. Lenient where servers are known to be careless, and
//! bounded in size and depth because the input is not trusted.

use std::borrow::Cow;

const MAX_DEPTH: usize = 100;
/// Where the data items of a FETCH response sit.
const FETCH_ITEM_DEPTH: usize = 2;

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Nil,
    Atom {
        text: String,
        /// What follows in brackets, as in `BODY[1.2]` and `[UIDNEXT 4]`.
        section: Option<Vec<Token>>,
    },
    Text(String),
    Literal(Vec<u8>),
    List(Vec<Token>),
}
impl Token {
    pub fn text(&self) -> Option<Cow<'_, str>> {
        match self {
            Token::Atom { text, .. } | Token::Text(text) => Some(text.into()),
            Token::Literal(bytes) => Some(String::from_utf8_lossy(bytes)),
            Token::Nil | Token::List(_) => None,
        }
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Token::Atom { text, .. } | Token::Text(text) => Some(text.as_bytes()),
            Token::Literal(bytes) => Some(bytes),
            Token::Nil | Token::List(_) => None,
        }
    }
    pub fn list(&self) -> Option<&[Token]> {
        match self {
            Token::List(items) => Some(items),
            _ => None,
        }
    }
    /// The non-empty strings of a list, such as flags.
    pub fn strings(&self) -> Vec<String> {
        let items = self.list().unwrap_or_default().iter();
        items.filter_map(Token::text).filter(|text| !text.is_empty()).map(Cow::into_owned).collect()
    }
}

#[derive(Debug, Default)]
pub struct Response {
    /// `*`, `+`, or the tag of a command.
    pub tag: String,
    /// In upper case. A number for responses such as `* 3 EXISTS`.
    pub command: String,
    pub attributes: Vec<Token>,
    /// The part of a status response that is meant for people.
    pub text: String,
}
impl Response {
    pub fn is_status(&self) -> bool {
        matches!(self.command.as_str(), "OK" | "NO" | "BAD" | "BYE" | "PREAUTH")
    }
    /// The response code in brackets, and its arguments.
    pub fn code(&self) -> Option<(String, &[Token])> {
        let Some(Token::Atom { text, section: Some(section) }) = self.attributes.first() else { return None };
        let (Token::Atom { text: code, .. }, arguments) = section.split_first()? else { return None };
        (self.is_status() && text.is_empty()).then(|| (code.trim().to_uppercase(), arguments))
    }
    /// For `* 3 EXISTS`, the word after the number.
    pub fn numbered(&self) -> Option<&str> {
        match self.attributes.first()? {
            Token::Atom { text, .. } if self.command.bytes().all(|byte| byte.is_ascii_digit()) => Some(text),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum ParseError {
    TooManyTokens,
    Malformed,
}
type Parsed<T> = Result<T, ParseError>;

fn is_atom_char(byte: u8) -> bool {
    byte > b' ' && byte < 0x7f && !b"(){%*\"\\]".contains(&byte) || byte == b'}'
}

/// `line` still has its literal markers; `literals` holds what followed each of them.
pub fn parse(line: &[u8], literals: Vec<Vec<u8>>, max_tokens: usize) -> Parsed<Response> {
    let start = line.iter().position(|byte| *byte != 0).ok_or(ParseError::Malformed)?;
    let line = String::from_utf8_lossy(&line[start..]);
    let mut response = Response::default();
    let (tag, mut rest) = word(&line)?;
    if !tag.bytes().all(|byte| is_atom_char(byte) || matches!(byte, b']' | b'*' | b'+')) {
        return Err(ParseError::Malformed);
    }
    response.tag = tag.to_owned();
    if tag == "+" {
        response.text = rest.trim().to_owned();
        return Ok(response);
    }
    rest = rest.strip_prefix(' ').ok_or(ParseError::Malformed)?;
    let (command, mut rest) = word(rest)?;
    if !command.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
        return Err(ParseError::Malformed);
    }
    response.command = command.to_uppercase();
    if response.is_status() {
        let code = rest.trim_start();
        if code.starts_with('[') {
            let end = closing_bracket(code).ok_or(ParseError::Malformed)?;
            response.text = code[end + 1..].trim().to_owned();
            rest = &rest[..rest.len() - code.len() + end + 1];
        } else {
            response.text = code.trim().to_owned();
            return Ok(response);
        }
    }
    if rest.trim().is_empty() {
        return Ok(response);
    }
    rest = rest.strip_prefix(' ').ok_or(ParseError::Malformed)?;
    // Results name thousands of messages, which is not nesting or structure to bound.
    if response.command == "SEARCH" && rest.bytes().all(|byte| byte.is_ascii_digit() || byte == b' ') {
        let numbers = rest.split(' ').filter(|number| !number.is_empty());
        response.attributes = numbers.map(|number| Token::Atom { text: number.into(), section: None }).collect();
        return Ok(response);
    }
    let parser = Parser {
        input: rest,
        at: 0,
        status: response.is_status(),
        numbered: response.command.bytes().all(|byte| byte.is_ascii_digit()),
        literals: literals.into_iter(),
        tokens_left: max_tokens,
        frames: vec![Frame { kind: Kind::Root, items: vec![], truncated: false }],
    };
    response.attributes = parser.run()?;
    Ok(response)
}
fn word(input: &str) -> Parsed<(&str, &str)> {
    let end = input.find(crate::js::number::is_space).unwrap_or(input.len());
    if end == 0 {
        Err(ParseError::Malformed)
    } else {
        Ok(input.split_at(end))
    }
}
fn closing_bracket(code: &str) -> Option<usize> {
    let mut depth = 0;
    for (at, byte) in code.bytes().enumerate() {
        depth += i32::from(byte == b'[') - i32::from(byte == b']');
        if depth == 0 {
            return Some(at);
        }
    }
    code.find(']')
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Root,
    List,
    Section,
}
struct Frame {
    kind: Kind,
    items: Vec<Token>,
    truncated: bool,
}
struct Parser<'a> {
    input: &'a str,
    at: usize,
    status: bool,
    numbered: bool,
    literals: std::vec::IntoIter<Vec<u8>>,
    tokens_left: usize,
    frames: Vec<Frame>,
}
impl Parser<'_> {
    fn peek(&self, offset: usize) -> Option<u8> {
        self.input.as_bytes().get(self.at + offset).copied()
    }
    /// Accounts for one more token at the current depth.
    fn count(&mut self) -> Parsed<()> {
        self.tokens_left = self.tokens_left.checked_sub(1).ok_or(ParseError::TooManyTokens)?;
        if self.frames.len() > MAX_DEPTH {
            // Losing one data item beats losing the message. Elsewhere such depth has no purpose.
            let fetch = matches!(self.frames[0].items.first(), Some(Token::Atom { text, .. }) if text.eq_ignore_ascii_case("FETCH"));
            if !self.numbered || !fetch {
                return Err(ParseError::Malformed);
            }
            self.frames[FETCH_ITEM_DEPTH].truncated = true;
        }
        Ok(())
    }
    fn add(&mut self, token: Token) -> Parsed<()> {
        self.count()?;
        self.keep(token);
        Ok(())
    }
    fn keep(&mut self, token: Token) {
        let skip = self.frames.get(FETCH_ITEM_DEPTH).is_some_and(|frame| frame.truncated);
        if !skip {
            self.frames.last_mut().expect("root frame").items.push(token);
        }
    }
    fn open(&mut self, kind: Kind) -> Parsed<()> {
        self.count()?;
        self.at += 1;
        self.frames.push(Frame { kind, items: vec![], truncated: false });
        Ok(())
    }
    fn close(&mut self, kind: Kind) -> Parsed<()> {
        if self.frames.last().is_none_or(|frame| frame.kind != kind) {
            return Err(ParseError::Malformed);
        }
        self.at += 1;
        let frame = self.frames.pop().expect("open frame");
        match kind {
            Kind::List if frame.truncated => self.keep(Token::Nil),
            Kind::List => self.keep(Token::List(frame.items)),
            _ if frame.truncated => {}
            _ => {
                if let Some(Token::Atom { section, .. }) =
                    self.frames.last_mut().and_then(|frame| frame.items.last_mut())
                {
                    *section = Some(frame.items);
                }
                if self.peek(0) == Some(b'<') {
                    self.partial()?;
                }
            }
        }
        Ok(())
    }
    fn run(mut self) -> Parsed<Vec<Token>> {
        while let Some(byte) = self.peek(0) {
            match byte {
                b' ' => self.at += 1,
                b'"' => self.quoted()?,
                b'(' => self.open(Kind::List)?,
                b')' => self.close(Kind::List)?,
                b']' => self.close(Kind::Section)?,
                b'{' => self.literal()?,
                b'~' if self.peek(1) == Some(b'{') => self.at += 1,
                b'[' if self.status && self.frames.len() == 1 => {
                    self.add(Token::Atom { text: String::new(), section: None })?;
                    self.open(Kind::Section)?;
                    self.referral()?;
                }
                _ => self.atom()?,
            }
        }
        let root = self.frames.pop().expect("root frame");
        if self.frames.is_empty() {
            Ok(root.items)
        } else {
            Err(ParseError::Malformed)
        }
    }
    /// A referral carries a URL, which may contain any of the special characters.
    fn referral(&mut self) -> Parsed<()> {
        let rest = &self.input[self.at..];
        if rest.get(..9).is_some_and(|name| name.eq_ignore_ascii_case("REFERRAL ")) {
            let url = rest[9..rest.len() - 1].to_owned();
            self.at = self.input.len() - 1;
            self.add(Token::Atom { text: "REFERRAL".into(), section: None })?;
            self.add(Token::Atom { text: url, section: None })?;
        }
        Ok(())
    }
    fn quoted(&mut self) -> Parsed<()> {
        self.at += 1;
        let mut value = String::new();
        loop {
            let rest = &self.input[self.at..];
            let end = rest.find(['"', '\\']).ok_or(ParseError::Malformed)?;
            value.push_str(&rest[..end]);
            self.at += end + 1;
            if rest.as_bytes()[end] == b'"' {
                return self.add(Token::Text(value));
            }
            let escaped = rest[end + 1..].chars().next().ok_or(ParseError::Malformed)?;
            value.push(escaped);
            self.at += escaped.len_utf8();
        }
    }
    fn literal(&mut self) -> Parsed<()> {
        let rest = &self.input[self.at + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let after = rest[digits..].strip_prefix('}').ok_or(ParseError::Malformed)?;
        let after = after.strip_prefix("\r\n").or_else(|| after.strip_prefix('\n')).ok_or(ParseError::Malformed)?;
        if digits == 0 {
            return Err(ParseError::Malformed);
        }
        self.at = self.input.len() - after.len();
        let bytes = self.literals.next().ok_or(ParseError::Malformed)?;
        self.add(Token::Literal(bytes))
    }
    /// The offset after `BODY[1]`, as in `<0>`. The request already says which offset was asked for.
    fn partial(&mut self) -> Parsed<()> {
        let rest = &self.input[self.at + 1..];
        let end = rest.find('>').ok_or(ParseError::Malformed)?;
        if !rest[..end].bytes().all(|byte| byte.is_ascii_digit() || byte == b'.') {
            return Err(ParseError::Malformed);
        }
        self.at += end + 2;
        Ok(())
    }
    fn atom(&mut self) -> Parsed<()> {
        let start = self.at;
        let first = self.input.as_bytes()[start];
        if !(is_atom_char(first) || matches!(first, b'\\' | b'%' | b'*') || first >= 0x80) {
            return Err(ParseError::Malformed);
        }
        self.at += 1;
        let kind = self.frames.last().expect("root frame").kind;
        while let Some(byte) = self.peek(0) {
            let text = &self.input.as_bytes()[start..self.at];
            match byte {
                b' ' => break,
                b')' if kind == Kind::List => break,
                b']' if kind == Kind::Section => break,
                // Some servers run flags together, as in `\Seen\Flagged`.
                b'\\' if kind == Kind::List && first == b'\\' && text.len() > 1 => break,
                b'[' if ["BODY", "BODY.PEEK", "BINARY", "BINARY.PEEK"]
                    .iter()
                    .any(|name| name.as_bytes().eq_ignore_ascii_case(text)) =>
                {
                    self.add(Token::Atom { text: self.input[start..self.at].to_owned(), section: None })?;
                    return self.open(Kind::Section);
                }
                b'*' if text == b"\\"
                    || text.iter().all(|byte| byte.is_ascii_digit() || matches!(byte, b',' | b':')) => {}
                _ if is_atom_char(byte) || byte == b']' || byte >= 0x80 || self.status => {}
                _ => return Err(ParseError::Malformed),
            }
            self.at += 1;
        }
        let text = &self.input[start..self.at];
        let token = if text.eq_ignore_ascii_case("NIL") {
            Token::Nil
        } else {
            Token::Atom { text: text.to_owned(), section: None }
        };
        self.add(token)
    }
}
