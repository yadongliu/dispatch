//! A small IMAP client for one bounded, authenticated session.
//!
//! It never reconnects or logs, sends a password only over TLS and only once, and stops reading as
//! soon as the server exceeds a limit.

pub mod message;
pub mod parse;
pub mod path;

use crate::accounts::model::Server;
use crate::net::{Stream, Trust};
use crate::retrieval::errors::{ErrorCode, Result as CodeResult};
use base64::{engine::general_purpose::STANDARD, Engine};
use message::{uint, unique, Row};
use parse::{parse, ParseError, Response, Token};
use std::collections::{BTreeSet, HashSet};
use std::time::Duration;
use zeroize::Zeroizing;

const MAX_TOKENS: usize = 4096;
const FETCH_ATTEMPTS: u32 = 4;

#[derive(Debug, PartialEq)]
pub enum Error {
    /// The server answered NO or BAD, with this response code if it gave one.
    Refused(Option<String>),
    /// The server asked to wait this long.
    Throttled(Duration),
    Code(ErrorCode),
}
type Result<T> = std::result::Result<T, Error>;
impl From<ErrorCode> for Error {
    fn from(code: ErrorCode) -> Self {
        Error::Code(code)
    }
}
impl From<Error> for ErrorCode {
    fn from(error: Error) -> Self {
        match error {
            Error::Refused(_) => ErrorCode::NetworkError,
            Error::Throttled(_) => ErrorCode::RateLimited,
            Error::Code(code) => code,
        }
    }
}

struct Limits {
    line: usize,
    literal: usize,
    response: usize,
}

#[derive(Debug)]
pub struct Folder {
    pub path: String,
    pub name: String,
    pub delimiter: Option<String>,
    pub attributes: Vec<String>,
}
#[derive(Debug, Default)]
pub struct Mailbox {
    pub path: String,
    pub uid_validity: Option<u64>,
    pub uid_next: Option<u64>,
    /// Unknown when the server does not say.
    pub read_only: Option<bool>,
    pub permanent_flags: Option<Vec<String>>,
    pub exists: usize,
}
#[derive(Debug)]
pub struct Moved {
    pub uid_validity: u32,
    /// Old and new UID of each message.
    pub uids: Vec<(u32, u32)>,
}

pub struct Session {
    stream: Stream,
    buffer: Vec<u8>,
    allowance: usize,
    limits: Limits,
    tag: u32,
    capabilities: HashSet<String>,
}

impl Session {
    /// Connects and authenticates. A server without TLS never sees the password.
    pub async fn connect(
        server: &Server,
        trust: &Trust,
        user: &str,
        password: &str,
        transfer_bytes: usize,
    ) -> CodeResult<Self> {
        let limits = Limits {
            line: transfer_bytes.min(65536),
            literal: transfer_bytes.min(65536),
            response: transfer_bytes.min(131_072),
        };
        let stream = Stream::connect(server, trust).await?;
        let mut session =
            Self { stream, buffer: vec![], allowance: transfer_bytes, limits, tag: 0, capabilities: HashSet::new() };
        let authenticated = session.greeting().await?;
        if !session.stream.is_secure() {
            session = session.secure(&server.host, trust).await?;
        } else if session.capabilities.is_empty() {
            session.command("CAPABILITY").await?;
        }
        if !authenticated {
            session.authenticate(user, password).await?;
        }
        session.identify().await?;
        Ok(session)
    }
    async fn greeting(&mut self) -> Result<bool> {
        loop {
            match self.next().await? {
                Ok(greeting) if greeting.tag == "*" && greeting.command == "OK" => return Ok(false),
                Ok(greeting) if greeting.tag == "*" && greeting.command == "PREAUTH" => return Ok(true),
                Ok(_) | Err(_) => {}
            }
        }
    }
    async fn secure(mut self, host: &str, trust: &Trust) -> Result<Self> {
        if self.capabilities.is_empty() {
            self.command("CAPABILITY").await?;
        }
        if !self.has("STARTTLS") {
            return Err(ErrorCode::NetworkError.into());
        }
        self.command("STARTTLS").await?;
        // Anything sent early in plaintext could have been injected.
        if !self.buffer.is_empty() {
            return Err(ErrorCode::NetworkError.into());
        }
        self.stream = self.stream.secure(host, trust).await?;
        self.capabilities.clear();
        self.command("CAPABILITY").await?;
        Ok(self)
    }
    /// Some servers refuse to open mailboxes for a client that does not introduce itself. No
    /// detail is given, and a refusal does not matter.
    async fn identify(&mut self) -> Result<()> {
        if self.has("ID") {
            match self.command("ID NIL").await {
                Ok(_) | Err(Error::Refused(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    async fn authenticate(&mut self, user: &str, password: &str) -> Result<()> {
        // Names with a domain or shared mailbox part only work with LOGIN on some servers.
        let (plain, login) = (self.has("AUTH=PLAIN"), self.has("AUTH=LOGIN"));
        let before = std::mem::take(&mut self.capabilities);
        let result = if user.contains(['\\', '/']) || !(plain || login) {
            if before.contains("LOGINDISABLED") {
                return Err(ErrorCode::AuthFailed.into());
            }
            let command = Zeroizing::new(format!("LOGIN {} {}", quoted(user)?, *Zeroizing::new(quoted(password)?)));
            self.exec(&command, |_, _| None, |_| {}).await
        } else if plain {
            let answer = Zeroizing::new(STANDARD.encode(Zeroizing::new(format!("\0{user}\0{password}")).as_bytes()));
            self.exec("AUTHENTICATE PLAIN", |_, _| Some(answer.to_string()), |_| {}).await
        } else {
            let answer = |challenge: &str, asked: usize| {
                let question = String::from_utf8_lossy(&STANDARD.decode(challenge).unwrap_or_default()).to_lowercase();
                Some(match question.trim_end_matches([':', '\0']) {
                    "username" | "user name" => STANDARD.encode(user),
                    "" if asked == 0 => STANDARD.encode(user),
                    "password" => STANDARD.encode(password),
                    _ => "*".into(),
                })
            };
            self.exec("AUTHENTICATE LOGIN", answer, |_| {}).await
        };
        match result {
            Err(Error::Refused(_)) => return Err(ErrorCode::AuthFailed.into()),
            result => result?,
        };
        if self.capabilities.is_empty() {
            self.command("CAPABILITY").await?;
        }
        Ok(())
    }
    fn has(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }
    pub fn can_move(&self) -> bool {
        self.has("MOVE") || (self.has("IMAP4REV2") && !self.has("IMAP4REV1"))
    }

    async fn receive(&mut self) -> Result<()> {
        let size = self.stream.receive(&mut self.buffer).await?;
        self.allowance = self.allowance.checked_sub(size).ok_or(ErrorCode::BudgetExceeded)?;
        Ok(())
    }
    /// The next line with the literals inside it, checked against the limits before it is buffered.
    async fn read(&mut self) -> Result<(Vec<u8>, Vec<Vec<u8>>)> {
        let exceeded = Error::Code(ErrorCode::BudgetExceeded);
        let (mut payload, mut literals, mut total) = (vec![], vec![], 0);
        loop {
            let mut searched = 0;
            let end = loop {
                let found = self.buffer[searched..].iter().position(|byte| *byte == b'\n').map(|at| searched + at + 1);
                let length = found.unwrap_or(self.buffer.len());
                if length > self.limits.line || total + length > self.limits.response {
                    return Err(exceeded);
                }
                if let Some(end) = found {
                    break end;
                }
                searched = self.buffer.len();
                self.receive().await?;
            };
            let line: Vec<u8> = self.buffer.drain(..end).collect();
            total += line.len();
            let content = line.strip_suffix(b"\n").unwrap_or(&line);
            let content = content.strip_suffix(b"\r").unwrap_or(content);
            let Some(digits) = literal_marker(content) else {
                payload.extend_from_slice(content);
                if payload.is_empty() {
                    total = 0;
                    continue;
                }
                return Ok((payload, literals));
            };
            let size: usize = digits.parse().unwrap_or(usize::MAX);
            total = total.saturating_add(size);
            if size > self.limits.literal || total > self.limits.response {
                return Err(exceeded);
            }
            while self.buffer.len() < size {
                self.receive().await?;
            }
            literals.push(self.buffer.drain(..size).collect());
            payload.extend_from_slice(&line);
        }
    }
    /// The next response, or the raw line when it cannot be read.
    async fn next(&mut self) -> Result<std::result::Result<Response, String>> {
        let (line, literals) = self.read().await?;
        let response = match parse(&line, literals, MAX_TOKENS) {
            Ok(response) => response,
            Err(ParseError::TooManyTokens) => return Err(ErrorCode::BudgetExceeded.into()),
            Err(ParseError::Malformed) => return Ok(Err(String::from_utf8_lossy(&line).into_owned())),
        };
        if response.tag == "*" && response.command == "BYE" {
            return Err(ErrorCode::NetworkError.into());
        }
        match response.code() {
            Some((code, names)) if code == "CAPABILITY" => self.capabilities = capabilities(names),
            _ if response.tag == "*" && response.command == "CAPABILITY" => {
                self.capabilities = capabilities(&response.attributes)
            }
            _ => {}
        }
        Ok(Ok(response))
    }
    async fn command(&mut self, command: &str) -> Result<Response> {
        self.exec(command, |_, _| None, |_| {}).await
    }
    /// Sends one command and waits for its result. `answer` replies to the server's prompts, given
    /// the prompt and how many came before; `each` sees the untagged responses.
    async fn exec(
        &mut self,
        command: &str,
        answer: impl Fn(&str, usize) -> Option<String>,
        mut each: impl FnMut(&Response),
    ) -> Result<Response> {
        self.tag += 1;
        let tag = format!("{:X}", self.tag);
        self.stream.send(Zeroizing::new(format!("{tag} {command}\r\n")).as_bytes()).await?;
        let mut prompts = 0;
        loop {
            let response = match self.next().await? {
                Ok(response) => response,
                Err(line) => {
                    let first =
                        line.trim_start_matches('\0').split(|c: char| c.is_whitespace()).next().unwrap_or_default();
                    if first == tag {
                        return Err(ErrorCode::NetworkError.into());
                    }
                    if is_refusal(first) {
                        return Err(Error::Refused(None));
                    }
                    continue;
                }
            };
            match response.tag.as_str() {
                "+" => {
                    if let Some(line) = answer(&response.text, prompts).map(Zeroizing::new) {
                        self.stream.send(Zeroizing::new(format!("{}\r\n", *line)).as_bytes()).await?;
                    }
                    prompts += 1;
                }
                "*" => each(&response),
                other if other == tag => return finish(response),
                // A result without its tag can only be about the one command in flight.
                other if is_refusal(other) => return Err(Error::Refused(None)),
                _ => {}
            }
        }
    }

    pub async fn list(&mut self) -> Result<Vec<Folder>> {
        let verb = if self.has("XLIST") && !self.has("SPECIAL-USE") { "XLIST" } else { "LIST" };
        let mut folders = vec![];
        let command = format!("{verb} \"\" \"*\"");
        self.exec(
            &command,
            |_, _| None,
            |response| {
                if response.command == verb && !response.attributes.is_empty() {
                    folders.push(folder(&response.attributes, verb == "XLIST"));
                }
            },
        )
        .await?;
        Ok(folders)
    }
    pub async fn open(&mut self, folder: &str, read_only: bool) -> Result<Mailbox> {
        let mut mailbox = Mailbox { path: path::normalize(folder.to_owned()), ..Mailbox::default() };
        let verb = if read_only { "EXAMINE" } else { "SELECT" };
        let command = format!("{verb} {}", mailbox_name(&mailbox.path)?);
        let done = self
            .exec(
                &command,
                |_, _| None,
                |response| {
                    if response.numbered().is_some_and(|word| word.eq_ignore_ascii_case("EXISTS")) {
                        mailbox.exists = uint(&response.command).unwrap_or(0) as usize;
                    }
                    let Some((code, arguments)) = response.code().filter(|_| response.command == "OK") else { return };
                    let Some(argument) = arguments.first() else { return };
                    let number = |digits: usize| {
                        let text = argument.text().filter(|text| !text.is_empty() && text.len() <= digits)?;
                        text.bytes().all(|byte| byte.is_ascii_digit()).then(|| text.parse().ok())?
                    };
                    match code.as_str() {
                        "UIDVALIDITY" => mailbox.uid_validity = number(19).or(mailbox.uid_validity),
                        "UIDNEXT" => mailbox.uid_next = number(10).or(mailbox.uid_next),
                        "PERMANENTFLAGS" if argument.list().is_some() => {
                            mailbox.permanent_flags = Some(argument.strings())
                        }
                        _ => {}
                    }
                },
            )
            .await?;
        mailbox.read_only = done.code().map(|(code, _)| code == "READ-ONLY");
        Ok(mailbox)
    }
    /// UIDs in ascending order, or `None` when the server refuses the search.
    pub async fn search(
        &mut self,
        (low, high): (u32, u32),
        seen: Option<bool>,
        exists: usize,
    ) -> Result<Option<Vec<u32>>> {
        let filter = match seen {
            Some(true) => " SEEN",
            Some(false) => " UNSEEN",
            None => "",
        };
        let mut found = BTreeSet::new();
        let command = format!("UID SEARCH UID {low}:{high}{filter}");
        let result = self
            .exec(
                &command,
                |_, _| None,
                |response| {
                    let mut values = response.attributes.iter().filter_map(Token::text);
                    match response.command.as_str() {
                        "SEARCH" => found.extend(values.filter_map(|value| uint(&value)).filter(|uid| *uid > 0)),
                        "ESEARCH" => {
                            let set =
                                values.find(|value| value.eq_ignore_ascii_case("ALL")).and_then(|_| values.next());
                            // No set can name more messages than the mailbox holds.
                            found.extend(set.iter().flat_map(|set| uid_set(set)).take(exists));
                        }
                        _ => {}
                    }
                },
            )
            .await;
        match result {
            Ok(_) => Ok(Some(found.into_iter().collect())),
            Err(Error::Refused(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }
    /// Every row the server sends, whether or not it was asked for.
    pub async fn fetch(&mut self, uids: &[u32], items: &str) -> Result<Vec<Row>> {
        let set: Vec<String> = uids.iter().map(u32::to_string).collect();
        let command = format!("UID FETCH {} {items}", set.join(","));
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut rows = vec![];
            let result = self
                .exec(
                    &command,
                    |_, _| None,
                    |response| {
                        if response.numbered().is_some_and(|word| word.eq_ignore_ascii_case("FETCH")) {
                            rows.push(Row::read(response));
                        }
                    },
                )
                .await;
            match result {
                Err(Error::Throttled(wait)) if attempt < FETCH_ATTEMPTS => {
                    tokio::time::sleep(wait.max(Duration::from_secs(1 << (attempt - 1)))).await;
                }
                result => return result.map(|_| rows),
            }
        }
    }
    /// The rows about one message, merged. Other messages are ignored.
    pub async fn fetch_one(&mut self, uid: u32, items: &str) -> Result<Option<Row>> {
        let mut rows = self.fetch(&[uid], items).await?;
        let Some(target) = rows.iter().find(|row| row.uid == Some(uid)).map(|row| row.seq) else { return Ok(None) };
        rows.retain(|row| row.seq == target && row.uid.is_none_or(|other| other == uid));
        Ok(rows.into_iter().reduce(|mut merged, row| {
            merged.merge(row);
            merged
        }))
    }
    /// `false` when the server cannot or will not change the flag.
    pub async fn set_seen(&mut self, mailbox: &Mailbox, uid: u32, seen: bool) -> Result<bool> {
        let allowed =
            |flags: &Vec<String>| flags.iter().any(|flag| flag == "\\*" || flag.eq_ignore_ascii_case("\\Seen"));
        if seen && !mailbox.permanent_flags.as_ref().is_none_or(allowed) {
            return Ok(false);
        }
        let sign = if seen { '+' } else { '-' };
        match self.command(&format!("UID STORE {uid} {sign}FLAGS.SILENT (\\Seen)")).await {
            Ok(_) => Ok(true),
            Err(Error::Refused(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }
    /// `None` when the server refuses. The new UID is known only if the server reports it.
    pub async fn move_message(&mut self, uid: u32, destination: &str) -> Result<Option<Option<Moved>>> {
        let command = format!("UID MOVE {uid} {}", mailbox_name(&path::normalize(destination.to_owned()))?);
        let mut moved = None;
        let result = self.exec(&command, |_, _| None, |response| moved = copy_result(response).or(moved.take())).await;
        match result {
            Ok(done) => Ok(Some(copy_result(&done).or(moved))),
            Err(Error::Refused(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn is_refusal(word: &str) -> bool {
    word.eq_ignore_ascii_case("NO") || word.eq_ignore_ascii_case("BAD")
}
fn finish(response: Response) -> Result<Response> {
    let text = response.text.as_str();
    match response.command.as_str() {
        "OK" => Ok(response),
        // Rows for the messages that still exist were sent before this.
        "NO" if text.contains("Some of the requested messages no longer exist") => Ok(response),
        "NO" | "BAD" => Err(match backoff(text) {
            Some(wait) => Error::Throttled(wait),
            None => Error::Refused(response.code().map(|(code, _)| code)),
        }),
        _ => Err(ErrorCode::NetworkError.into()),
    }
}
/// Exchange: "Request is throttled. Suggested Backoff Time: 299504 milliseconds".
fn backoff(text: &str) -> Option<Duration> {
    let text = text.to_ascii_lowercase();
    if !text.contains("request is throttled") {
        return None;
    }
    let (_, rest) = text.split_once("backoff time")?;
    let digits = rest.trim_start_matches([':', '=', ' ', '\t']);
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    digits[..end].parse().ok().filter(|wait| *wait > 0).map(Duration::from_millis)
}
fn literal_marker(line: &[u8]) -> Option<&str> {
    let line = line.strip_suffix(b"}")?;
    let digits = line.iter().rev().take_while(|byte| byte.is_ascii_digit()).count();
    let (before, number) = line.split_at(line.len() - digits);
    if digits == 0 || before.last() != Some(&b'{') {
        return None;
    }
    std::str::from_utf8(number).ok()
}
fn capabilities(names: &[Token]) -> HashSet<String> {
    names.iter().filter_map(Token::text).map(|name| name.trim().to_uppercase()).collect()
}

/// A string that cannot end early or start a new command.
fn quoted(value: &str) -> Result<String> {
    if value.contains(['\r', '\n', '\0']) {
        return Err(ErrorCode::NetworkError.into());
    }
    Ok(format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")))
}
fn mailbox_name(path: &str) -> Result<String> {
    let encoded = path::encode(path);
    let plain = |byte: u8| byte.is_ascii_graphic() && !b"(){%*\"\\]&".contains(&byte);
    if !encoded.is_empty() && encoded.bytes().all(plain) {
        Ok(encoded)
    } else {
        quoted(&encoded)
    }
}

fn folder(attributes: &[Token], xlist: bool) -> Folder {
    let mut flags = unique(attributes.first().map(Token::strings).unwrap_or_default());
    if flags.iter().any(|flag| flag == "\\NonExistent") && !flags.iter().any(|flag| flag == "\\Noselect") {
        flags.push("\\Noselect".into());
    }
    flags.retain(|flag| flag != "\\Subscribed" && !(xlist && flag == "\\Inbox"));
    let delimiter =
        attributes.get(1).and_then(Token::text).filter(|text| !text.is_empty()).map(|text| text.into_owned());
    let path = attributes.get(2).and_then(Token::text).unwrap_or_default();
    let path = path::normalize(if path.contains('&') { path::decode(&path) } else { path.into_owned() });
    let name = match &delimiter {
        Some(delimiter) => path.rsplit(delimiter.as_str()).next().unwrap_or_default().to_owned(),
        None => path.clone(),
    };
    Folder { path, name, delimiter, attributes: flags }
}

/// The numbers in a set such as `1:3,7`, without expanding it up front. `*` is not resolved.
fn uid_set(set: &str) -> impl Iterator<Item = u32> + '_ {
    set.split(',')
        .filter_map(|part| {
            let (first, last) = part.split_once(':').unwrap_or((part, part));
            let (first, last) = (uint(first.trim())?, uint(last.trim())?);
            (first > 0 && last > 0).then(|| first.min(last)..=first.max(last))
        })
        .flatten()
}
/// `COPYUID` (RFC 4315): the new UIDVALIDITY, then the old and the new UIDs in matching order.
fn copy_result(response: &Response) -> Option<Moved> {
    let (code, arguments) = response.code()?;
    let [validity, from, to] = arguments.get(..3)? else { return None };
    if code != "COPYUID" || response.command != "OK" {
        return None;
    }
    const MOST: usize = 1000;
    let read = |token: &Token| Some(uid_set(&token.text()?).take(MOST + 1).collect::<Vec<_>>());
    let (from, to) = (read(from)?, read(to)?);
    let valid = !from.is_empty() && from.len() == to.len() && from.len() <= MOST;
    let uid_validity = uint(&validity.text()?).filter(|validity| *validity > 0 && valid)?;
    Some(Moved { uid_validity, uids: from.into_iter().zip(to).collect() })
}
