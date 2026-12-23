//! A scripted IMAP server, with the same mailbox contents and faults as the original test fixtures.

use super::{trusted, Conn, Log, Server};
use base64::{engine::general_purpose::STANDARD, Engine};
use dispatch::accounts::model::Account;
use dispatch::config::{AccountConfig, AccountConfigRepository};
use dispatch::retrieval::imap_operation::ImapOptions;
use dispatch::secrets::EnvironmentSecretStore;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

pub fn options() -> ImapOptions {
    let secrets = EnvironmentSecretStore::of(&[("DISPATCH_TEST_PASSWORD", "synthetic-secret")]);
    ImapOptions { secrets: Rc::new(secrets), trust: trusted() }
}
pub fn account_on(port: u16, secure: bool, id: &str) -> Account {
    Account::parse(&json!({ "id": id, "email": format!("{id}@example.com"), "capabilities": ["read"], "retrieval": {
        "backend": "imap", "imap": { "host": "127.0.0.1", "port": port, "secure": secure },
        "auth": { "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_TEST_PASSWORD" } } } }))
    .unwrap()
}
pub fn repository(accounts: Vec<Account>) -> (TempDir, AccountConfigRepository) {
    let root = tempfile::tempdir().unwrap();
    let repository = AccountConfigRepository::new(&root.path().join("config")).unwrap();
    std::fs::create_dir(&repository.root).unwrap();
    std::fs::write(&repository.path, Value::from(AccountConfig::new(accounts)).to_string()).unwrap();
    (root, repository)
}

#[derive(Clone, Debug)]
pub struct Row {
    pub uid: u32,
    pub subject: Option<String>,
    pub flags: Vec<&'static str>,
    pub received: &'static str,
    pub sent: Option<&'static str>,
    pub structure: Option<String>,
    pub parts: HashMap<&'static str, Vec<u8>>,
    pub attachments: bool,
    /// The server answers as if the message were gone.
    pub missing: bool,
    pub malformed: bool,
    pub body_missing: bool,
}
pub fn row(uid: u32) -> Row {
    Row {
        uid,
        subject: Some("A report".into()),
        flags: vec![],
        received: "03-Nov-2026 12:00:00 +0000",
        sent: Some("Wed, 01 Jan 2020 00:00:00 +0000"),
        structure: None,
        parts: HashMap::new(),
        attachments: false,
        missing: false,
        malformed: false,
        body_missing: false,
    }
}
impl Row {
    pub fn subject(self, subject: &str) -> Self {
        Row { subject: Some(subject.into()), ..self }
    }
    pub fn flags(self, flags: &[&'static str]) -> Self {
        Row { flags: flags.to_vec(), ..self }
    }
    pub fn part(mut self, part: &'static str, content: impl AsRef<[u8]>) -> Self {
        self.parts.insert(part, content.as_ref().to_vec());
        self
    }
    pub fn structure(self, structure: impl Into<String>) -> Self {
        Row { structure: Some(structure.into()), ..self }
    }
}

#[derive(Clone)]
pub struct State {
    pub rows: Vec<Row>,
    pub uid_validity: u32,
    pub uid_next: Option<u64>,
    pub folder: String,
    pub capabilities: &'static str,
    /// A command, such as `UID SEARCH`, that gets NO. `BODY` stands for body reads.
    pub reject: Option<&'static str>,
    pub stall: Option<&'static str>,
    pub disconnect: Option<&'static str>,
    pub reject_auth: bool,
    pub list: Option<String>,
    pub raw_fetch: Option<String>,
    pub raw_search: Option<String>,
    pub raw_body: Option<String>,
    /// The whole answer to a MOVE, before the tag.
    pub moved: &'static str,
    pub move_done: &'static str,
    pub select_done: &'static str,
}
pub struct Mailbox {
    pub server: Server,
    pub state: Arc<Mutex<State>>,
    pub commands: Log,
    pub users: Log,
}
fn quoted(value: Option<&str>) -> String {
    value.map_or("NIL".into(), |value| serde_json::to_string(value).unwrap())
}
pub fn uid_set(set: &str) -> BTreeSet<u32> {
    set.split(',')
        .flat_map(|range| {
            let (first, last) = range.split_once(':').unwrap_or((range, range));
            first.parse::<u32>().unwrap()..=last.parse().unwrap()
        })
        .collect()
}
pub fn metadata_response(row: &Row, seq: usize) -> String {
    let headers = "References: <first@example.com>\r\n\t<second@example.com>\r\n\r\n";
    let uid = row.uid;
    let envelope = format!(
        r#"({} {} (("Display Needle" NIL "sender" "example.com")) NIL ((NIL NIL "reply" "example.com")) (("Recipient" NIL "target" "example.com")) NIL NIL "<parent@example.com>" "<message-{uid}@example.com>")"#,
        quoted(row.sent),
        quoted(row.subject.as_deref())
    );
    let plain = r#"("TEXT" "PLAIN" ("CHARSET" "UTF-8") NIL NIL "7BIT" 10 1)"#;
    let body = match &row.structure {
        Some(structure) => structure.clone(),
        None if row.attachments => format!(
            r#"({plain}("APPLICATION" "PDF" ("NAME" "report.pdf") "<file@example.com>" NIL "BASE64" 1234 NIL ("ATTACHMENT" ("FILENAME" "report.pdf"))) "MIXED")"#
        ),
        None => plain.into(),
    };
    let received = if row.malformed { "invalid-date" } else { row.received };
    format!(
        "* {seq} FETCH (UID {uid} FLAGS ({}) INTERNALDATE {} ENVELOPE {envelope} BODYSTRUCTURE {body} BODY[HEADER.FIELDS (REFERENCES)] {{{}}}\r\n{headers})\r\n",
        row.flags.join(" "),
        quoted(Some(received)),
        headers.len()
    )
}

/// Answers one command. `None` closes the connection.
fn answer(conn: &mut Conn, state: &Mutex<State>, tag: &str, command: &str) -> Option<()> {
    let now = state.lock().unwrap().clone();
    let partial = Regex::new(r"BODY\.PEEK\[([\d.]+)\]<(\d+)\.(\d+)>").unwrap().captures(command);
    let verb = match partial {
        Some(_) => "BODY",
        None => ["UID SEARCH", "UID FETCH", "UID STORE", "UID MOVE"]
            .into_iter()
            .find(|verb| command.starts_with(verb))
            .unwrap_or(command.split(' ').next().unwrap()),
    };
    if now.stall == Some(verb) {
        conn.stall();
        return None;
    }
    if now.disconnect == Some(verb) {
        return None;
    }
    if now.reject == Some(verb) {
        let code = if matches!(verb, "EXAMINE" | "SELECT") { "[NONEXISTENT] " } else { "" };
        conn.send(format!("{tag} NO {code}synthetic-secret\r\n"));
        return Some(());
    }
    let words: Vec<&str> = command.split(' ').collect();
    let mut ordered = now.rows.clone();
    ordered.sort_by_key(|row| row.uid);
    let selected: Vec<(usize, &Row)> = match verb {
        "BODY" | "UID FETCH" | "UID STORE" | "UID MOVE" => {
            let requested = uid_set(words[2]);
            ordered
                .iter()
                .enumerate()
                .map(|(index, row)| (index + 1, row))
                .filter(|(_, row)| requested.contains(&row.uid))
                .collect()
        }
        _ => vec![],
    };
    let mut done = "done";
    match verb {
        "CAPABILITY" => conn.send(format!("* CAPABILITY {}\r\n", now.capabilities)),
        "ID" => conn.send("* ID NIL\r\n"),
        "LIST" => {
            let listing =
                now.list.unwrap_or_else(|| format!("* LIST (\\HasNoChildren) \"/\" {}\r\n", quoted(Some(&now.folder))));
            // Tokens may arrive in pieces, literal framing included.
            let split = listing.len().min(17);
            conn.send(&listing[..split]);
            conn.send(&listing[split..]);
        }
        "EXAMINE" | "SELECT" => {
            let next = now.uid_next.unwrap_or_else(|| ordered.last().map_or(0, |row| u64::from(row.uid)) + 1);
            conn.send(format!(
                "* {} EXISTS\r\n* FLAGS (\\Seen)\r\n* OK [PERMANENTFLAGS (\\Seen \\*)] flags\r\n* OK [UIDVALIDITY {}] valid\r\n* OK [UIDNEXT {next}] next\r\n",
                ordered.len(),
                now.uid_validity
            ));
            done = if verb == "EXAMINE" { "[READ-ONLY] opened" } else { now.select_done };
        }
        "UID SEARCH" => {
            let window = uid_set(words[3]);
            let seen = |row: &Row| row.flags.contains(&"\\Seen");
            let wanted = |row: &&Row| {
                window.contains(&row.uid)
                    && (!words.contains(&"UNSEEN") || !seen(row))
                    && (!words.contains(&"SEEN") || seen(row))
            };
            let found: Vec<String> = now.rows.iter().filter(wanted).map(|row| row.uid.to_string()).collect();
            conn.send(now.raw_search.unwrap_or_else(|| format!("* SEARCH {}\r\n", found.join(" "))));
        }
        "BODY" => {
            let partial = partial.unwrap();
            let (part, offset, length) =
                (&partial[1], partial[2].parse::<usize>().unwrap(), partial[3].parse::<usize>().unwrap());
            if let Some(raw) = now.raw_body {
                conn.send(raw);
            } else {
                for (seq, row) in selected.into_iter().filter(|(_, row)| !row.body_missing) {
                    let source = row.parts.get(part).cloned().unwrap_or_else(|| b"Hello body".to_vec());
                    let bytes = &source[offset.min(source.len())..(offset + length).min(source.len())];
                    conn.send(format!("* {seq} FETCH (UID {} BODY[{part}]<{offset}> {{{}}}\r\n", row.uid, bytes.len()));
                    conn.send(bytes);
                    conn.send(")\r\n");
                }
            }
        }
        "UID FETCH" if command.ends_with("(UID FLAGS)") => {
            for (seq, row) in selected.into_iter().filter(|(_, row)| !row.missing) {
                conn.send(format!("* {seq} FETCH (UID {} FLAGS ({}))\r\n", row.uid, row.flags.join(" ")));
            }
        }
        "UID FETCH" => match now.raw_fetch {
            Some(raw) => conn.send(raw),
            None => {
                for (seq, row) in selected.into_iter().filter(|(_, row)| !row.missing) {
                    conn.send(metadata_response(row, seq));
                }
            }
        },
        "UID STORE" => {
            let uids: Vec<u32> = selected.iter().map(|(_, row)| row.uid).collect();
            for row in state.lock().unwrap().rows.iter_mut().filter(|row| uids.contains(&row.uid)) {
                row.flags.retain(|flag| *flag != "\\Seen");
                if words[3].starts_with('+') {
                    row.flags.push("\\Seen");
                }
            }
        }
        "UID MOVE" => {
            let uids: Vec<u32> = selected.iter().map(|(_, row)| row.uid).collect();
            state.lock().unwrap().rows.retain(|row| !uids.contains(&row.uid));
            conn.send(now.moved);
            done = now.move_done;
        }
        _ => {
            conn.send(format!("{tag} BAD unexpected\r\n"));
            return Some(());
        }
    }
    conn.send(format!("{tag} OK {done}\r\n"));
    Some(())
}

impl Mailbox {
    pub fn new(rows: impl IntoIterator<Item = Row>) -> Self {
        Self::start(true, rows, |_| {})
    }
    pub fn with(rows: impl IntoIterator<Item = Row>, change: impl FnOnce(&mut State)) -> Self {
        Self::start(true, rows, change)
    }
    pub fn start(secure: bool, rows: impl IntoIterator<Item = Row>, change: impl FnOnce(&mut State)) -> Self {
        let mut state = State {
            rows: rows.into_iter().collect(),
            uid_validity: 99,
            uid_next: None,
            folder: "INBOX".into(),
            capabilities: "IMAP4rev1 AUTH=PLAIN SASL-IR NAMESPACE STARTTLS",
            reject: None,
            stall: None,
            disconnect: None,
            reject_auth: false,
            list: None,
            raw_fetch: None,
            raw_search: None,
            raw_body: None,
            moved: "",
            move_done: "done",
            select_done: "[READ-WRITE] opened",
        };
        change(&mut state);
        let state = Arc::new(Mutex::new(state));
        let (commands, users) = (Log::default(), Log::default());
        let (shared, sent, seen) = (state.clone(), commands.clone(), users.clone());
        let server = Server::start(secure, move |conn| {
            if shared.lock().unwrap().stall == Some("greeting") {
                return conn.stall();
            }
            conn.send(format!("* OK [CAPABILITY {}] fixture\r\n", shared.lock().unwrap().capabilities));
            while let Some(line) = conn.line() {
                let Some((tag, command)) = line.split_once(' ') else { return };
                sent.push(command.to_owned());
                if command == "STARTTLS" {
                    conn.send(format!("{tag} OK upgrade\r\n"));
                    conn.upgrade();
                } else if command == "AUTHENTICATE PLAIN" {
                    conn.send("+ \r\n");
                    let Some(answer) = conn.line() else { return };
                    let answer = String::from_utf8(STANDARD.decode(answer).unwrap()).unwrap();
                    seen.push(answer.split('\0').nth(1).unwrap().to_owned());
                    if shared.lock().unwrap().reject_auth {
                        conn.send(format!("{tag} NO [AUTHENTICATIONFAILED] synthetic-secret\r\n"));
                    } else {
                        conn.send(format!("{tag} OK authenticated\r\n"));
                    }
                } else if answer(conn, &shared, tag, command).is_none() {
                    return;
                }
            }
        });
        Self { server, state, commands, users }
    }
    pub fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
    }
    pub fn sent(&self, prefix: &str) -> Vec<String> {
        self.commands.all().into_iter().filter(|command| command.starts_with(prefix)).collect()
    }
    /// Commands that read part of a body.
    pub fn body_reads(&self) -> Vec<String> {
        let body = Regex::new(r"BODY\.PEEK\[[\d.]+\]<").unwrap();
        self.commands.all().into_iter().filter(|command| body.is_match(command)).collect()
    }
}
