//! Port of the CLI tests that replace parts of the program in-process: gmail.test.mjs, and guided setup in
//! setup.test.mjs. The other CLI tests run as JavaScript against the binary; see js-tests.

use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use dispatch::accounts::connections::{AccountConnectionTester, ConnectionTester, SecretOverride};
use dispatch::accounts::model::{Account, SecretRef};
use dispatch::accounts::{AccountService, AdminOptions};
use dispatch::cli::{self, guided_setup, Prompts, Question, Services, Setup};
use dispatch::config::AccountConfigRepository;
use dispatch::http::{Budget, Http, Request, Response};
use dispatch::operation::{CancellationToken, Context};
use dispatch::retrieval::errors::{ErrorCode, Result};
use dispatch::retrieval::gmail_gateway::{GmailGateway, GmailOptions};
use dispatch::retrieval::RetrievalService;
use dispatch::secrets::{Destination, ReferenceSecretStore, SecretAdmin, SecretContext, SecretValue};
use dispatch::submission::gateway::ProviderTransport;
use dispatch::submission::SubmissionService;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use zeroize::Zeroizing;

const GRANT_NAME: &str = "DISPATCH_TEST_GMAIL_GRANT";
const GRANT: [(&str, &str); 3] =
    [("client_id", "synthetic-id"), ("client_secret", "synthetic-secret"), ("refresh_token", "synthetic-refresh")];

struct Google {
    scenario: Cell<&'static str>,
    send_status: Cell<u16>,
    sends: Cell<usize>,
    refreshes: Cell<usize>,
    urls: RefCell<Vec<String>>,
}
#[derive(Clone)]
struct Shared(Rc<Google>);
#[async_trait(?Send)]
impl Http for Shared {
    async fn send(&self, request: Request, _: &Budget) -> Result<Response> {
        let google = &self.0;
        let answer = |status: u16, body: Value| {
            let body = if body.is_null() { vec![] } else { body.to_string().into_bytes() };
            Ok(Response { status, body })
        };
        google.urls.borrow_mut().push(request.url.clone());
        let scenario = google.scenario.get();
        if request.url == "https://oauth2.googleapis.com/token" {
            let mut fields: Vec<_> = request.body.as_ref().unwrap().split('&').collect();
            fields.sort();
            let mut expected: Vec<_> = GRANT.iter().map(|(name, value)| format!("{name}={value}")).collect();
            expected.push("grant_type=refresh_token".into());
            expected.sort();
            assert_eq!(fields, expected);
            google.refreshes.set(google.refreshes.get() + 1);
            if scenario == "revoked" {
                return answer(400, json!({ "error": "invalid_grant" }));
            }
            let scopes: &[&str] = match scenario {
                "combined" => &["send", "readonly"],
                "broad" => &["readonly", "modify"],
                "sendOnly" => &["send"],
                _ => &["readonly"],
            };
            let scopes: Vec<_> =
                scopes.iter().map(|name| format!("https://www.googleapis.com/auth/gmail.{name}")).collect();
            let scope = scopes.join(" ");
            return answer(200, json!({ "access_token": "synthetic-access", "token_type": "Bearer", "scope": scope }));
        }
        let path = request.url.strip_prefix("https://gmail.googleapis.com/gmail/v1/users/example%40example.org/");
        let (path, query) = path.unwrap().split_once('?').unwrap_or((path.unwrap(), ""));
        assert!(request.headers.contains(&("authorization", "Bearer synthetic-access".into())));
        if path == "messages/send" {
            google.sends.set(google.sends.get() + 1);
            let body: Value = serde_json::from_str(&request.body.unwrap()).unwrap();
            let mime = String::from_utf8(URL_SAFE_NO_PAD.decode(body["raw"].as_str().unwrap()).unwrap()).unwrap();
            for line in ["\r\nBcc: hidden@example.org\r\n", "\r\nTo: visible@example.org\r\n", "\r\nMessage-ID: <"] {
                assert!(mime.contains(line), "{mime}");
            }
            let status = google.send_status.get();
            return answer(status, if status == 200 { json!({ "id": "gmail-id" }) } else { json!({}) });
        }
        assert_eq!(request.body, None);
        match scenario {
            "expired" => {
                google.scenario.set("working");
                return answer(401, Value::Null);
            }
            "quota" => return answer(403, json!({ "error": { "errors": [{ "reason": "userRateLimitExceeded" }] } })),
            "denied" => return answer(403, Value::Null),
            "throttled" => return answer(429, Value::Null),
            _ => {}
        }
        match path {
            "profile" => answer(200, json!({ "emailAddress": "example@example.org" })),
            "labels" => answer(200, json!({ "labels": [{ "id": "INBOX", "name": "Inbox" }] })),
            "messages" => {
                assert!(query.contains("labelIds=INBOX"));
                answer(
                    200,
                    if query.contains("pageToken=") {
                        json!({ "messages": [{ "id": "b" }] })
                    } else {
                        json!({ "messages": [{ "id": "a" }], "nextPageToken": "second" })
                    },
                )
            }
            _ => {
                let id = path.strip_prefix("messages/").filter(|id| ["a", "b"].contains(id)).unwrap();
                let mut body = json!({ "size": 5 });
                if query.contains("%2Cdata") {
                    body["data"] = URL_SAFE_NO_PAD.encode("café").into();
                }
                let headers = json!([{ "name": "Subject", "value": "A receipt" }]);
                answer(
                    200,
                    json!({ "id": id, "internalDate": "1000", "labelIds": ["INBOX", "UNREAD"],
                        "payload": { "mimeType": "text/plain", "headers": headers, "body": body } }),
                )
            }
        }
    }
}
fn accounts(repository: AccountConfigRepository, http: Shared) -> AccountService {
    let connections = AccountConnectionTester { http: Box::new(http), ..Default::default() };
    AccountService::with(repository, Box::new(connections), Box::new(NoSecrets))
}
struct Cli {
    root: std::path::PathBuf,
    http: Shared,
}
impl Cli {
    async fn run(&self, args: &[&str]) -> Value {
        let root = self.root.to_str().unwrap();
        let args = args.iter().chain(&["--config-dir", root, "--json"]).map(|arg| (*arg).to_owned()).collect();
        let http = self.http.clone();
        let outcome = cli::run(args, |repository| {
            let options = {
                let http = http.clone();
                move || GmailOptions { secrets: Rc::new(ReferenceSecretStore::default()), http: Rc::new(http.clone()) }
            };
            let gateway = move |account: &Account| Ok(Box::new(GmailGateway::new(account, options())) as Box<_>);
            let transport = ProviderTransport { http: Box::new(http.clone()), ..Default::default() };
            Services {
                accounts: accounts(repository.clone(), http.clone()),
                submission: SubmissionService::with_transport(repository.clone(), Rc::new(transport)),
                retrieval: RetrievalService::with(repository.clone(), Box::new(gateway)),
                ..Services::new(repository)
            }
        })
        .await;
        for (_, secret) in GRANT {
            assert!(!outcome.stdout.contains(secret));
        }
        assert_eq!(outcome.stderr, "");
        let envelope: Value = serde_json::from_str(&outcome.stdout).unwrap();
        assert_eq!(envelope["ok"], outcome.status == 0);
        envelope
    }
    async fn search(&self, args: &[&str]) -> Value {
        self.run(&[&["message", "search", "--account", "native"], args].concat()).await
    }
    async fn code(&self, args: &[&str]) -> Value {
        self.run(args).await["error"]["code"].clone()
    }
}

#[tokio::test]
async fn a_gmail_account_retrieves_mail_and_submits_only_after_send_access_is_enabled() {
    let root = tempfile::tempdir().unwrap();
    let grant: serde_json::Map<_, _> = GRANT.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect();
    // No other test in this file reads the environment.
    std::env::set_var(GRANT_NAME, Value::Object(grant).to_string());
    let account = json!({ "id": "native", "email": "example@example.org", "capabilities": ["read"],
        "retrieval": { "backend": "gmail", "auth": { "kind": "oauth2", "secretRef": { "kind": "env", "name": GRANT_NAME } } } });
    let path = |name: &str| root.path().join(name).to_str().unwrap().to_owned();
    std::fs::write(path("account.json"), account.to_string()).unwrap();
    let google = Rc::new(Google {
        scenario: Cell::new("combined"),
        send_status: Cell::new(200),
        sends: Cell::default(),
        refreshes: Cell::default(),
        urls: RefCell::default(),
    });
    let http = Shared(google.clone());
    let cli = Cli { root: root.path().into(), http: http.clone() };

    let added = cli.run(&["account", "add", "--non-interactive", "--config", &path("account.json")]).await;
    assert_eq!(added["data"]["retrievalBackend"], "gmail");
    assert!(!std::fs::read_to_string(path("config.json")).unwrap().contains("synthetic-refresh"));
    google.scenario.set("expired");
    let before = google.refreshes.get();
    assert_eq!(cli.run(&["folder", "list", "--account", "native"]).await["data"][0]["path"], "INBOX");
    assert_eq!(google.refreshes.get(), before + 2);
    let filtered = cli.search(&["--subject", "absent", "--limit", "1"]).await;
    assert_eq!((&filtered["data"]["messages"], &filtered["data"]["hasMore"]), (&json!([]), &true.into()));
    let first = cli.search(&["--subject", "CEIP", "--limit", "1"]).await["data"].clone();
    assert_eq!(first["hasMore"], true);
    assert!(!google.urls.borrow().last().unwrap().contains("%2Cdata"));
    let cursor = first["nextCursor"].as_str().unwrap();
    let second = cli.search(&["--cursor", cursor, "--preview-bytes", "3"]).await["data"].clone();
    assert_eq!(second["hasMore"], false);
    assert_eq!(second["messages"][0]["preview"]["text"], "caf");
    let id = first["messages"][0]["id"].as_str().unwrap();
    let got = cli.run(&["message", "get", "--id", id, "--account", "native", "--max-bytes", "4"]).await;
    let body = json!({ "format": "text", "sourcePart": "1", "content": "caf", "bytes": 3, "truncated": true });
    assert_eq!(got["data"]["body"], body);

    let requests = || google.urls.borrow().len();
    let before = requests();
    let search = ["message", "search", "--account", "native"];
    std::env::set_var("NODE_TLS_REJECT_UNAUTHORIZED", "0");
    let codes = [cli.code(&search).await, cli.code(&["account", "test", "--account", "native"]).await];
    std::env::remove_var("NODE_TLS_REJECT_UNAUTHORIZED");
    assert_eq!(codes, ["INVALID_CONFIG", "INVALID_CONFIG"]);
    assert_eq!(cli.code(&["message", "get", "--id", id, "--account", "other"]).await, "INVALID_REFERENCE");
    let changed = cli.search(&["--cursor", cursor, "--subject", "changed"]).await;
    assert_eq!(changed["error"]["code"], "INVALID_CURSOR");
    assert_eq!(requests(), before);
    for (scenario, code) in [
        ("quota", "RATE_LIMITED"),
        ("denied", "AUTH_FAILED"),
        ("throttled", "RATE_LIMITED"),
        ("revoked", "AUTH_FAILED"),
        ("broad", "AUTH_FAILED"),
        ("sendOnly", "AUTH_FAILED"),
    ] {
        google.scenario.set(scenario);
        assert_eq!(cli.code(&search).await, code, "{scenario}");
    }

    let before = requests();
    assert_eq!(cli.code(&["account", "update", "--account", "native", "--enable-send"]).await, "INTERACTIVE_REQUIRED");
    assert_eq!(requests(), before);
    let service = accounts(AccountConfigRepository::new(root.path()).unwrap(), http);
    let input = json!({ "account": "native", "enableSend": true });
    google.scenario.set("working");
    assert_eq!(service.update(&input, &AdminOptions::attended()).await, Err(ErrorCode::AuthFailed));
    google.scenario.set("combined");
    assert_eq!(service.update(&input, &AdminOptions::attended()).await.unwrap()["submissionBackend"], "gmail");
    let outgoing = path("outgoing.json");
    let message = json!({ "to": ["visible@example.org"], "bcc": ["hidden@example.org"], "subject": "Submission test",
        "body": { "text": "Synthetic message" } });
    std::fs::write(&outgoing, message.to_string()).unwrap();
    let prepared = cli.run(&["message", "prepare", "--account", "native", "--input", &outgoing]).await;
    std::fs::write(&outgoing, prepared["data"].to_string()).unwrap();
    let send = async |id: &str| {
        cli.run(&["message", "send", "--account", "native", "--input", &outgoing, "--request-id", id]).await
    };
    let receipt = send("success").await["data"].clone();
    assert_eq!((&receipt["providerId"], &receipt["sentCopy"]), (&"gmail-id".into(), &"provider-managed".into()));
    assert_eq!(receipt["accepted"], json!(["visible@example.org", "hidden@example.org"]));
    let shown = cli.run(&["request", "show", "--account", "native", "--request-id", "success"]).await;
    assert_eq!(shown["data"]["transport"], "gmail");
    assert_eq!(send("success").await["data"], receipt);
    assert_eq!(google.sends.get(), 1);
    for (status, id, code) in [(403, "status-403", "SUBMISSION_REJECTED"), (500, "status-500", "SUBMISSION_UNKNOWN")] {
        google.send_status.set(status);
        let before = google.sends.get();
        assert_eq!(send(id).await["error"]["code"], code);
        assert_eq!(send(id).await["error"]["code"], code);
        assert_eq!(google.sends.get(), before + 1);
    }
}

struct NoSecrets;
#[async_trait(?Send)]
impl SecretAdmin for NoSecrets {
    async fn create(&self, _: &SecretRef, _: &SecretValue, _: &[Destination], _: &SecretContext) -> Result<()> {
        panic!("nothing is saved")
    }
    async fn release(&self, _: &SecretRef, _: &SecretContext) -> Result<SecretValue> {
        panic!("nothing is read")
    }
    async fn bind(&self, _: &SecretRef, _: &[Destination], _: &SecretContext) -> Result<()> {
        panic!("nothing is bound")
    }
}
struct Accepts;
#[async_trait(?Send)]
impl ConnectionTester for Accepts {
    async fn test(&self, _: &Account, _: &Context, _: Option<&dyn SecretOverride>) -> Result<()> {
        Ok(())
    }
}
struct Answers {
    answers: VecDeque<&'static str>,
    labels: Rc<RefCell<Vec<String>>>,
    closed: Rc<Cell<bool>>,
}
#[async_trait(?Send)]
impl Prompts for Answers {
    async fn ask(&mut self, label: &str, question: Question<'_>) -> Result<Zeroizing<String>> {
        self.labels.borrow_mut().push(label.into());
        let answer = self.answers.pop_front().unwrap();
        assert!(question.valid.is_none_or(|valid| valid(answer)), "{label}: {answer}");
        Ok(Zeroizing::new(answer.into()))
    }
    fn write(&mut self, _: &str) {}
}
impl Drop for Answers {
    fn drop(&mut self) {
        self.closed.set(true);
    }
}
/// Sets up a new account without a Keychain, and returns it as saved with the questions asked.
async fn set_up(answers: &[&'static str], enable_send: bool) -> (Value, Vec<String>) {
    let root = tempfile::tempdir().unwrap();
    let repository = AccountConfigRepository::new(&root.path().join("config")).unwrap();
    let accounts = AccountService::with(repository.clone(), Box::new(Accepts), Box::new(NoSecrets));
    let (labels, closed) = (Rc::<RefCell<Vec<String>>>::default(), Rc::new(Cell::new(false)));
    let prompts =
        Answers { answers: answers.iter().copied().collect(), labels: labels.clone(), closed: closed.clone() };
    let cancel = CancellationToken::new();
    let setup = Setup { accounts: &accounts, cancel: &cancel, timeout_ms: 1000, keychain: false, enable_send };
    guided_setup(setup, || Ok(prompts)).await.unwrap();
    assert!(closed.get());
    let saved = repository.read().unwrap().accounts[0].to_value();
    let labels = labels.borrow().clone();
    (saved, labels)
}

#[tokio::test]
async fn portable_guided_setup_uses_environment_references_and_yahoo_preset_without_smtp() {
    let answers = ["portable", "me@yahoo.com", "yahoo", "env", "DISPATCH_TEST_PASSWORD"];
    let (saved, labels) = set_up(&answers, false).await;
    assert!(labels.contains(&"Credential source (env)".to_owned()));
    let imap = json!({ "host": "imap.mail.yahoo.com", "port": 993, "secure": true });
    assert_eq!(saved["retrieval"]["imap"], imap);
    assert_eq!((saved.get("submission"), &saved["capabilities"]), (None, &json!(["read"])));
}
#[tokio::test]
async fn guided_sending_setup_uses_the_selected_credential_and_explicit_allowed_identities() {
    let answers =
        ["portable", "me@yahoo.com", "yahoo", "env", "DISPATCH_TEST_PASSWORD", "me@yahoo.com,alias@yahoo.com"];
    let (saved, _) = set_up(&answers, true).await;
    assert_eq!(saved["capabilities"], json!(["read", "send"]));
    let submission = &saved["submission"];
    assert_eq!(submission["smtp"], json!({ "host": "smtp.mail.yahoo.com", "port": 587, "secure": false }));
    assert_eq!(submission["auth"], saved["retrieval"]["auth"]);
    assert_eq!(submission["allowedFrom"], json!(["me@yahoo.com", "alias@yahoo.com"]));
}
