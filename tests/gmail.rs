//! Port of gmailSearch.test.ts, with further cases for messages, bodies, folders, and references.

mod support;

use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use dispatch::accounts::model::Account;
use dispatch::http::{Budget, Http, Request, Response};
use dispatch::retrieval::errors::{ErrorCode, Result};
use dispatch::retrieval::gateway::{Budgets, GetRequest, RetrievalGateway};
use dispatch::retrieval::gmail_gateway::{GmailGateway, GmailOptions};
use dispatch::retrieval::identifiers::{encode_gmail_reference, encode_message_reference, resolve_search_request};
use dispatch::secrets::EnvironmentSecretStore;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use support::*;

const IDS: [&str; 10] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
const GRANT: &str =
    r#"{"client_id":"synthetic-id","client_secret":"synthetic-secret","refresh_token":"synthetic-refresh"}"#;

fn encode(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(text)
}
fn position(id: &str) -> u64 {
    IDS.iter().position(|other| *other == id).unwrap_or_default() as u64
}
fn standard(id: &str, with_body: bool) -> Value {
    let subject = if id == "c" { "Invoice".to_owned() } else { format!("Report {id}") };
    let mut message = json!({ "id": id, "internalDate": "1000", "labelIds": ["INBOX"], "payload": { "mimeType": "text/plain",
        "headers": [{ "name": "Subject", "value": subject }], "body": { "size": 4 } } });
    if with_body {
        message["payload"]["body"]["data"] = encode("body").into();
    }
    message
}

struct Google {
    tokens: Vec<&'static str>,
    issued: Cell<usize>,
    urls: RefCell<Vec<String>>,
    reads: RefCell<Vec<(String, bool)>>,
    in_flight: Cell<usize>,
    max_in_flight: Cell<usize>,
    status: fn(&str, &str) -> u16,
    delay: fn(&str) -> u64,
    /// Replaces the standard messages.
    message: Option<Value>,
    /// Answers for other paths.
    other: HashMap<&'static str, Value>,
}
impl Default for Google {
    fn default() -> Self {
        Self {
            tokens: vec!["access-1"],
            issued: Cell::default(),
            urls: RefCell::default(),
            reads: RefCell::default(),
            in_flight: Cell::default(),
            max_in_flight: Cell::default(),
            status: |_, _| 200,
            delay: |_| 0,
            message: None,
            other: HashMap::new(),
        }
    }
}
#[async_trait(?Send)]
impl Http for Google {
    async fn send(&self, request: Request, budget: &Budget) -> Result<Response> {
        let answer = |status: u16, body: Value| {
            let body = if body.is_null() { vec![] } else { body.to_string().into_bytes() };
            budget.consume(body.len())?;
            Ok(Response { status, body })
        };
        self.urls.borrow_mut().push(request.url.clone());
        if request.url.starts_with("https://oauth2.googleapis.com/") {
            let token = self.tokens[self.issued.replace(self.issued.get() + 1).min(self.tokens.len() - 1)];
            let scope = "https://www.googleapis.com/auth/gmail.readonly";
            return answer(200, json!({ "access_token": token, "token_type": "Bearer", "scope": scope }));
        }
        let bearer =
            request.headers.iter().find(|(name, _)| *name == "authorization").unwrap().1.replace("Bearer ", "");
        let base = "https://gmail.googleapis.com/gmail/v1/users/example%40example.org/";
        let path = request.url.strip_prefix(base).unwrap();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        if let Some(value) = self.other.get(path) {
            return answer(200, value.clone());
        }
        if path == "messages" {
            return answer(200, json!({ "messages": IDS.map(|id| json!({ "id": id })) }));
        }
        let id = path.strip_prefix("messages/").unwrap();
        let with_body = query.contains("%2Cdata");
        self.reads.borrow_mut().push((id.to_owned(), with_body));
        self.in_flight.set(self.in_flight.get() + 1);
        self.max_in_flight.set(self.max_in_flight.get().max(self.in_flight.get()));
        tokio::time::sleep(Duration::from_millis((self.delay)(id))).await;
        self.in_flight.set(self.in_flight.get() - 1);
        match (self.status)(id, &bearer) {
            200 => answer(200, self.message.clone().unwrap_or_else(|| standard(id, with_body))),
            status => answer(status, Value::Null),
        }
    }
}
impl Google {
    fn token_requests(&self) -> usize {
        self.urls.borrow().iter().filter(|url| url.contains("oauth2")).count()
    }
}

fn gateway(google: &Rc<Google>) -> GmailGateway {
    let account = Account::parse(&json!({ "id": "native", "email": "example@example.org", "capabilities": ["read"],
        "retrieval": { "backend": "gmail", "auth": { "kind": "oauth2", "secretRef": { "kind": "env", "name": "DISPATCH_TEST_GRANT" } } } }));
    let secrets = Rc::new(EnvironmentSecretStore::of(&[("DISPATCH_TEST_GRANT", GRANT)]));
    GmailGateway::new(&account.unwrap(), GmailOptions { secrets, http: google.clone() })
}
async fn search(google: &Rc<Google>, input: Value) -> Result<Value> {
    let mut request = json!({ "account": "native" });
    request.as_object_mut().unwrap().extend(input.as_object().unwrap().clone());
    gateway(google).search(&resolve_search_request(&request)?, &within(5000), &Budgets::default()).await
}
async fn get(google: &Rc<Google>, input: Value) -> Result<Value> {
    let mut request = json!({ "account": "native", "id": encode_gmail_reference("native", "INBOX", "a").unwrap() });
    request.as_object_mut().unwrap().extend(input.as_object().unwrap().clone());
    gateway(google).get(&GetRequest::parse(&request)?, &within(5000), &Budgets::default()).await
}
fn subjects(result: &Value) -> Vec<String> {
    let messages = result["data"]["messages"].as_array().unwrap();
    messages.iter().map(|message| message["subject"].as_str().unwrap().to_owned()).collect()
}
/// One message with this payload.
fn message(payload: Value) -> Rc<Google> {
    let message =
        json!({ "id": "a", "internalDate": "1000", "labelIds": ["INBOX", "UNREAD", "STARRED"], "payload": payload });
    Rc::new(Google { message: Some(message), ..Google::default() })
}

#[tokio::test]
async fn reads_at_most_four_messages_at_a_time_and_reports_them_in_list_order() {
    // Later messages answer first.
    let google = Rc::new(Google { delay: |id| (10 - position(id)) * 3, ..Google::default() });
    let expected = IDS.map(|id| if id == "c" { "Invoice".into() } else { format!("Report {id}") });
    assert_eq!(subjects(&search(&google, json!({})).await.unwrap()), expected);
    assert_eq!(google.max_in_flight.get(), 4);
}
#[tokio::test]
async fn reads_a_preview_with_its_metadata_unless_a_filter_must_be_checked_first() {
    let google = Rc::new(Google::default());
    let result = search(&google, json!({ "previewBytes": 3 })).await.unwrap();
    assert!(result["data"]["messages"].as_array().unwrap().iter().all(|message| message["preview"]["text"] == "bod"));
    assert_eq!(google.reads.borrow().len(), IDS.len());
    assert!(google.reads.borrow().iter().all(|(_, with_body)| *with_body));
    google.reads.borrow_mut().clear();
    let result = search(&google, json!({ "previewBytes": 3, "query": { "subject": "invoice" } })).await.unwrap();
    assert_eq!(subjects(&result), ["Invoice"]);
    let reads = google.reads.borrow();
    assert_eq!(reads.iter().filter(|(_, with_body)| *with_body).collect::<Vec<_>>(), [&("c".to_owned(), true)]);
    assert_eq!(reads.len(), IDS.len() + 1);
}
#[tokio::test]
async fn shares_one_token_refresh_among_reads_that_used_the_expired_token() {
    let status = |_: &str, bearer: &str| if bearer == "access-1" { 401 } else { 200 };
    let google = Rc::new(Google { tokens: vec!["access-1", "access-2"], status, ..Google::default() });
    assert_eq!(subjects(&search(&google, json!({})).await.unwrap()).len(), IDS.len());
    assert_eq!(google.token_requests(), 2);
}
#[tokio::test]
async fn does_not_refresh_a_second_time_when_the_refreshed_token_is_rejected() {
    let tokens = vec!["access-1", "access-2", "access-3"];
    let google = Rc::new(Google { tokens, status: |_, _| 401, ..Google::default() });
    assert_eq!(search(&google, json!({})).await, Err(ErrorCode::AuthFailed));
    assert_eq!(google.token_requests(), 2);
}
#[tokio::test]
async fn keeps_per_message_warnings_in_order_and_stops_reading_after_a_failure() {
    let google = Rc::new(Google { status: |id, _| if id == "b" { 404 } else { 200 }, ..Google::default() });
    let warned = search(&google, json!({})).await.unwrap();
    let meta = json!({ "partial": true, "warnings": [{ "code": "MESSAGE_NOT_FOUND" }] });
    assert_contains(&warned, json!({ "ok": true, "meta": meta }));
    assert_eq!(subjects(&warned).len(), IDS.len() - 1);
    let google = Rc::new(Google {
        status: |id, _| if id == "c" { 500 } else { 200 },
        delay: |id| if id == "c" { 0 } else { 10 },
        ..Google::default()
    });
    assert_eq!(search(&google, json!({})).await, Err(ErrorCode::NetworkError));
    // Reads already in flight finish, but none starts after the failure.
    assert_eq!(google.reads.borrow().iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["a", "b", "c", "d"]);
}

#[tokio::test]
async fn sends_filters_that_let_every_match_through() {
    let google = Rc::new(Google::default());
    let query = json!({ "since": "1970-01-01T00:00:01.500Z", "before": "1970-01-01T00:00:09.001Z", "unread": false });
    search(&google, json!({ "folder": "Label_1", "limit": 10, "query": query })).await.unwrap();
    let list = google.urls.borrow().iter().find(|url| url.contains("/messages?")).unwrap().clone();
    let expected = "labelIds=Label_1&includeSpamTrash=true&maxResults=10&q=after%3A0+before%3A10+is%3Aread";
    assert_eq!(list.split_once('?').unwrap().1, expected);
}
#[tokio::test]
async fn continues_with_the_page_token_and_the_original_query() {
    let page = json!({ "messages": [{ "id": "c" }], "nextPageToken": "second" });
    let google = Rc::new(Google { other: HashMap::from([("messages", page)]), ..Google::default() });
    let first = search(&google, json!({ "limit": 1, "query": { "subject": "invoice" } })).await.unwrap();
    assert_eq!(first["data"]["hasMore"], true);
    let cursor = &first["data"]["nextCursor"];
    search(&google, json!({ "cursor": cursor })).await.unwrap();
    assert!(google.urls.borrow().iter().any(|url| url.ends_with("&pageToken=second")));
    let changed = search(&google, json!({ "cursor": cursor, "query": { "subject": "other" } })).await;
    assert_eq!(changed, Err(ErrorCode::InvalidCursor));
}
#[tokio::test]
async fn reads_headers_flags_and_the_part_tree() {
    let header = |name: &str, value: &str| json!({ "name": name, "value": value });
    let google = message(json!({ "mimeType": "multipart/mixed", "filename": "", "body": { "size": 0 }, "headers": [
        header("From", "=?utf-8?Q?Ren=C3=A9?= <rene@example.org>"), header("FROM", "second@example.org"),
        header("To", "Team: a@example.org, B\r\n <b@example.org>;"), header("to", "c@example.org"),
        header("Reply-To", "\"x@evil.example\" <reply@example.org>"), header("Subject", "=?utf-8?B?Y2Fmw6k=?=\r\n  menu"),
        header("Date", "Tue, 3 Nov 2026 12:00:00 -0500"), header("Message-ID", "<one@example.org>"),
        header("References", "<first@example.org>\r\n <second@example.org> junk"),
      ], "parts": [
        { "partId": "0", "mimeType": "text/html", "headers": [header("Content-Type", "text/html; charset=\"ISO-8859-1\"")],
          "body": { "size": 11, "data": URL_SAFE_NO_PAD.encode(b"<p>caf\xe9</p>") } },
        { "partId": "1", "mimeType": "application/pdf", "filename": "bill.pdf", "body": { "size": 99, "attachmentId": "x" },
          "headers": [header("Content-Disposition", "ATTACHMENT; filename=bill.pdf"), header("Content-ID", "<file>")] },
      ] }));
    let result = get(&google, json!({})).await.unwrap();
    assert_contains(
        &result["data"]["message"],
        json!({ "from": [{ "address": "rene@example.org", "name": "René" }],
            "to": [{ "address": "a@example.org", "name": null }, { "address": "b@example.org", "name": "B" }, { "address": "c@example.org", "name": null }],
            "cc": [], "replyTo": [{ "address": "reply@example.org", "name": "x@evil.example" }], "subject": "café menu",
            "sentAt": "2026-11-03T17:00:00.000Z", "receivedAt": "1970-01-01T00:00:01.000Z",
            "messageId": "<one@example.org>", "inReplyTo": null, "references": ["<first@example.org>", "<second@example.org>"],
            "flags": ["\\Flagged"],
            "attachments": [{ "part": "1.2", "contentType": "application/pdf", "filename": "bill.pdf", "size": 99, "contentId": "<file>" }] }),
    );
    let body = json!({ "format": "text", "sourcePart": "1.1", "content": "café", "bytes": 5, "truncated": false });
    assert_eq!(result["data"]["body"], body);
    assert_eq!(get(&google, json!({ "body": "html" })).await.unwrap()["data"]["body"]["content"], "<p>café</p>");
    google.reads.borrow_mut().clear();
    assert_eq!(get(&google, json!({ "body": "none" })).await.unwrap()["data"]["body"], Value::Null);
    assert_eq!(*google.reads.borrow(), [("a".to_owned(), false)]);
}
#[tokio::test]
async fn fetches_a_long_body_that_gmail_stores_separately() {
    let payload = json!({ "mimeType": "text/plain", "body": { "size": 5, "attachmentId": "big_1" } });
    let mut google = Rc::try_unwrap(message(payload)).ok().unwrap();
    google.other = HashMap::from([("messages/a/attachments/big_1", json!({ "data": encode("hello") }))]);
    let result = get(&Rc::new(google), json!({ "maxBytes": 4 })).await.unwrap();
    assert_contains(&result["data"]["body"], json!({ "content": "hell", "bytes": 4, "truncated": true }));
}
#[tokio::test]
async fn rejects_malformed_messages_and_warns_about_unreadable_bodies() {
    let text = |body: Value| json!({ "mimeType": "text/plain", "body": body });
    for payload in [
        text(json!({ "size": 5, "data": encode("four") })),
        text(json!({ "size": 5 })),
        text(json!({ "size": 5, "attachmentId": "../profile" })),
        text(json!({ "size": -1 })),
        json!({ "mimeType": "text/plain" }),
    ] {
        assert_eq!(get(&message(payload.clone()), json!({})).await, Err(ErrorCode::InvalidPayload), "{payload}");
    }
    let google = message(text(json!({ "size": 1, "data": URL_SAFE_NO_PAD.encode([0xff]) })));
    let result = get(&google, json!({})).await.unwrap();
    assert_contains(
        &result,
        json!({ "data": { "body": null }, "meta": { "warnings": [{ "code": "MESSAGE_PARSE_FAILED" }] } }),
    );
    // An answer about another message is not trusted.
    let google = Rc::new(Google { message: Some(standard("b", true)), ..Google::default() });
    assert_eq!(get(&google, json!({})).await, Err(ErrorCode::NetworkError));
}
#[tokio::test]
async fn rejects_references_of_other_accounts_and_backends_before_any_request() {
    let google = Rc::new(Google::default());
    for id in [
        encode_message_reference("native", "INBOX", 1, 1).unwrap(),
        encode_gmail_reference("other", "INBOX", "a").unwrap(),
        "bad".into(),
    ] {
        assert_eq!(get(&google, json!({ "id": id })).await, Err(ErrorCode::InvalidReference));
    }
    assert!(google.urls.borrow().is_empty());
}
#[tokio::test]
async fn lists_labels_as_folders_within_the_budgets() {
    let labels = json!({ "labels": [{ "id": "INBOX", "name": "Inbox" }, { "id": "Label_1", "name": "Work/日本" }] });
    let google = Rc::new(Google { other: HashMap::from([("labels", labels)]), ..Google::default() });
    let result = gateway(&google).list_folders(&within(5000), &Budgets::default()).await.unwrap();
    let folder = |path: &str, name: &str| json!({ "path": path, "name": name, "delimiter": null, "attributes": [] });
    assert_eq!(result["data"], json!([folder("INBOX", "Inbox"), folder("Label_1", "Work/日本")]));
    for budgets in [
        Budgets { scanned_candidates: 1, ..Budgets::default() },
        Budgets { result_bytes: 50, ..Budgets::default() },
        Budgets { transfer_bytes: 150, ..Budgets::default() },
    ] {
        assert_eq!(gateway(&google).list_folders(&within(5000), &budgets).await, Err(ErrorCode::BudgetExceeded));
    }
}
