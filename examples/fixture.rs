//! The CLI with fake providers, for js-tests. Follows test/fixtures/run.mjs of the TypeScript CLI.
//! The production binary has no fixture loader or adapter flags.

use async_trait::async_trait;
use dispatch::accounts::connections::{ConnectionTester, SecretOverride};
use dispatch::accounts::model::{Account, SecretRef};
use dispatch::accounts::AccountService;
use dispatch::cli::Services;
use dispatch::js::date;
use dispatch::operation::Context;
use dispatch::retrieval::errors::{ErrorCode, Result};
use dispatch::retrieval::gateway::{Budgets, GetRequest, RetrievalGateway};
use dispatch::retrieval::identifiers::*;
use dispatch::retrieval::schemas::mailbox_result;
use dispatch::retrieval::RetrievalService;
use dispatch::secrets::{Destination, SecretAdmin, SecretContext, SecretValue};
use dispatch::submission::gateway::{Attempt, SubmissionGateway, SubmissionTransport};
use dispatch::submission::journal::FileExecutionJournal;
use dispatch::submission::SubmissionService;
use serde_json::{json, Value};
use std::io::Write;
use std::os::fd::FromRawFd;
use std::rc::Rc;

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok()
}
fn mode(name: &str) -> bool {
    variable("TEST_MODE").is_some_and(|mode| mode == name)
}
fn record(row: Value) {
    if let Some(path) = variable("TEST_TRACE") {
        let mut file = std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap();
        file.write_all(format!("{row}\n").as_bytes()).unwrap();
    }
}
/// Tells a Node parent that the operation is pending, then never finishes.
async fn wait() -> ! {
    if let Some(channel) = variable("NODE_CHANNEL_FD").and_then(|fd| fd.parse().ok()) {
        // SAFETY: Node opened this descriptor for the child, and nothing else here uses it.
        let mut channel = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(channel) });
        channel.write_all(b"\"ready\"\n").unwrap();
    }
    std::future::pending().await
}
fn planned_error() -> Result<()> {
    variable("TEST_ERROR").map_or(Ok(()), |code| Err(ErrorCode::parse(&code).unwrap()))
}

struct Mailbox(String);
impl Mailbox {
    async fn before(&self, operation: &str, input: Value) -> Result<()> {
        record(json!({ "operation": operation, "input": input, "account": self.0 }));
        if mode("wait") {
            wait().await;
        }
        if mode("throw") {
            // What the TypeScript services make of an unexpected exception. Rust gateways return codes only.
            return Err(ErrorCode::NetworkError);
        }
        planned_error()
    }
    fn metadata(&self, uid: u64, folder: &str) -> Value {
        let hostile = variable("TEST_HOSTILE");
        json!({ "id": encode_message_reference(&self.0, folder, 99, uid).unwrap(), "account": self.0, "folder": folder,
            "from": [{ "address": "sender@example.com", "name": hostile }], "to": [], "cc": [], "replyTo": [],
            "subject": hostile.unwrap_or(format!("Message {uid}")), "sentAt": null, "receivedAt": "2026-11-13T12:00:00.000Z",
            "messageId": null, "inReplyTo": null, "references": [], "flags": [], "attachments": [] })
    }
}
impl Drop for Mailbox {
    fn drop(&mut self) {
        record(json!({ "operation": "close", "account": self.0 }));
    }
}
#[async_trait(?Send)]
impl RetrievalGateway for Mailbox {
    async fn list_folders(&self, _: &Context, _: &Budgets) -> Result<Value> {
        self.before("folder.list", json!({})).await?;
        Ok(mailbox_result(json!([{ "path": "INBOX", "name": "Inbox", "delimiter": "/", "attributes": [] }]), vec![]))
    }
    async fn search(&self, request: &SearchRequest, _: &Context, _: &Budgets) -> Result<Value> {
        let input = json!({ "folder": request.folder, "query": request.query, "limit": request.limit,
            "previewBytes": request.preview_bytes });
        self.before("message.search", input).await?;
        let uid = if request.continuation.is_some() { 1 } else { 2 };
        let mut message = self.metadata(uid, &request.folder);
        if let Some(most) = request.preview_bytes {
            let bytes = most.min(7);
            message["preview"] = json!({ "text": "preview"[..bytes], "bytes": bytes, "truncated": most < 7 });
        }
        let cursor = SearchCursor {
            account: self.0.clone(),
            folder: request.folder.clone(),
            uid_validity: 99,
            initial_uid_upper_bound: 2,
            last_scanned_uid: 2,
            query: request.query.clone(),
        };
        let cursor = if uid == 2 { Some(encode_search_cursor(&cursor)?) } else { None };
        let warning = json!({ "id": message["id"], "code": "MESSAGE_PARSE_FAILED" });
        let page = json!({ "messages": [message], "hasMore": cursor.is_some(), "nextCursor": cursor });
        Ok(mailbox_result(page, if mode("partial") { vec![warning] } else { vec![] }))
    }
    async fn get(&self, request: &GetRequest, _: &Context, _: &Budgets) -> Result<Value> {
        self.before("message.get", json!({ "id": request.id, "maxBytes": request.max_bytes })).await?;
        let reference = decode_message_reference(&request.id, &request.account)?;
        let plain = &"body text"[..request.max_bytes.min(9)];
        let content = variable("TEST_HOSTILE").unwrap_or(plain.into());
        let body = request.body.map(|format| {
            json!({ "format": format.name(), "sourcePart": "1", "content": content, "bytes": content.len(),
                "truncated": content.len() < 9 })
        });
        let message = self.metadata(reference.uid.into(), &reference.folder);
        Ok(mailbox_result(json!({ "message": message, "body": body }), vec![]))
    }
}

struct Connections;
#[async_trait(?Send)]
impl ConnectionTester for Connections {
    async fn test(&self, account: &Account, _: &Context, _: Option<&dyn SecretOverride>) -> Result<()> {
        record(json!({ "operation": "account.test", "account": account.id }));
        if mode("wait") {
            wait().await;
        }
        planned_error()
    }
}
struct Secrets;
impl Secrets {
    fn record(operation: &str, reference: &SecretRef, to: &[Destination]) {
        let server = |to: &Destination| json!({ "protocol": to.protocol.name(), "host": to.host, "port": to.port });
        let destinations: Vec<_> = to.iter().map(server).collect();
        record(json!({ "operation": operation, "reference": reference, "destinations": destinations }));
    }
}
#[async_trait(?Send)]
impl SecretAdmin for Secrets {
    async fn create(
        &self,
        reference: &SecretRef,
        value: &SecretValue,
        to: &[Destination],
        _: &SecretContext,
    ) -> Result<()> {
        Self::record("secret.create", reference, to);
        if variable("TEST_EXPECT_SECRET").is_some_and(|expected| expected != value.reveal()) {
            return Err(ErrorCode::InvalidConfig);
        }
        variable("TEST_SECRET_ERROR").map_or(Ok(()), |_| Err(ErrorCode::AuthRequired))
    }
    async fn release(&self, _: &SecretRef, _: &SecretContext) -> Result<SecretValue> {
        panic!("The test connection never resolves credentials.")
    }
    async fn bind(&self, reference: &SecretRef, to: &[Destination], _: &SecretContext) -> Result<()> {
        Self::record("secret.bind", reference, to);
        Ok(())
    }
}

struct Provider;
#[async_trait(?Send)]
impl SubmissionTransport for Provider {
    async fn open<'a>(&'a self, _: &'a Account, _: &'a Context) -> Result<Box<dyn SubmissionGateway + 'a>> {
        Ok(Box::new(Provider))
    }
}
#[async_trait(?Send)]
impl SubmissionGateway for Provider {
    async fn submit(&mut self, message: &Value, attempt: &Attempt<'_>) -> Result<Value> {
        record(json!({ "operation": "submit", "message": message }));
        if mode("wait") {
            wait().await;
        }
        let recipients = |key: &str| message[key].as_array().unwrap().clone();
        let accepted = [recipients("to"), recipients("cc"), recipients("bcc")].concat();
        Ok(json!({ "account": attempt.account, "messageId": message["messageId"], "requestId": attempt.request_id,
            "sentCopy": "none", "outcome": "accepted", "providerId": null, "startedAt": attempt.started_at,
            "completedAt": date::to_iso(date::now()), "accepted": accepted, "rejected": [], "unknown": [] }))
    }
}

fn main() {
    dispatch::cli::main(|repository| {
        let retrieval = || {
            let gateway = |account: &Account| Ok(Box::new(Mailbox(account.id.clone())) as Box<dyn RetrievalGateway>);
            RetrievalService::with(repository.clone(), Box::new(gateway))
        };
        let journal = Rc::new(FileExecutionJournal::new(&repository.root));
        Services {
            accounts: AccountService::with(repository.clone(), Box::new(Connections), Box::new(Secrets)),
            submission: SubmissionService::with(repository.clone(), Rc::new(Provider), journal, Box::new(retrieval())),
            retrieval: retrieval(),
            ..Services::new(repository.clone())
        }
    })
}
