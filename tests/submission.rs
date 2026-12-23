//! Port of SubmissionService.test.ts, policy.test.ts, and the SMTP submission part of protocolProbes.test.ts.

mod support;

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use dispatch::accounts::model::Account;
use dispatch::accounts::{AccountService, AdminOptions};
use dispatch::config::AccountConfigRepository;
use dispatch::http::{Budget, Http, Request, Response};
use dispatch::js::date;
use dispatch::net::Trust;
use dispatch::operation::{CancellationToken, Context};
use dispatch::retrieval::errors::{ErrorCode, Result};
use dispatch::retrieval::identifiers::encode_message_reference;
use dispatch::retrieval::RetrievalService;
use dispatch::secrets::EnvironmentSecretStore;
use dispatch::submission::compose::prepare;
use dispatch::submission::gateway::*;
use dispatch::submission::journal::*;
use dispatch::submission::{MessageSource, SubmissionService};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs::{self, FileTimes};
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, SystemTime};
use support::*;
use tempfile::TempDir;

/// What the fake provider does with one message. It accepts when nothing else is planned.
enum Plan {
    Reject,
    /// Accepts To and rejects Cc.
    Partial,
    Lose(Rc<tokio::sync::Notify>),
    Rename,
}
/// Runs once, while the gateway opens.
type OnOpen = Box<dyn FnOnce(AccountConfigRepository) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>>;
struct Fake {
    repository: AccountConfigRepository,
    opened: Cell<usize>,
    sent: RefCell<Vec<Value>>,
    plans: RefCell<VecDeque<Plan>>,
    on_open: RefCell<Option<OnOpen>>,
}
struct FakeGateway<'a>(&'a Fake);
#[async_trait(?Send)]
impl SubmissionTransport for Fake {
    async fn open<'a>(&'a self, _: &'a Account, _: &'a Context) -> Result<Box<dyn SubmissionGateway + 'a>> {
        self.opened.set(self.opened.get() + 1);
        let hook = self.on_open.borrow_mut().take();
        if let Some(hook) = hook {
            hook(self.repository.clone()).await;
        }
        Ok(Box::new(FakeGateway(self)))
    }
}
fn receipt(message: &Value, attempt: &Attempt, outcome: &str, accepted: &[&str], rejected: &[&str]) -> Value {
    let list =
        |keys: &[&str]| -> Value { keys.iter().flat_map(|key| message[*key].as_array().unwrap().clone()).collect() };
    json!({ "messageId": message["messageId"], "account": message["account"], "requestId": attempt.request_id,
        "startedAt": attempt.started_at, "completedAt": date::to_iso(date::now()), "providerId": null, "sentCopy": "none",
        "outcome": outcome, "accepted": list(accepted), "unknown": [], "rejected": list(rejected) })
}
#[async_trait(?Send)]
impl SubmissionGateway for FakeGateway<'_> {
    async fn submit(&mut self, message: &Value, attempt: &Attempt<'_>) -> Result<Value> {
        self.0.sent.borrow_mut().push(message.clone());
        let everyone = ["to", "cc", "bcc"];
        let plan = self.0.plans.borrow_mut().pop_front();
        Ok(match plan {
            Some(Plan::Reject) => receipt(message, attempt, "rejected", &[], &everyone),
            Some(Plan::Partial) => receipt(message, attempt, "partial", &["to"], &["cc"]),
            Some(Plan::Lose(signal)) => {
                signal.notified().await;
                return Err(ErrorCode::InternalError);
            }
            Some(Plan::Rename) => {
                rename(&self.0.repository, "work", "office").await;
                receipt(message, attempt, "accepted", &everyone, &[])
            }
            None => receipt(message, attempt, "accepted", &everyone, &[]),
        })
    }
}
async fn rename(repository: &AccountConfigRepository, account: &str, next: &str) {
    let input = json!({ "account": account, "newAccount": next });
    AccountService::new(repository.clone()).rename(&input, &AdminOptions::attended()).await.unwrap();
}

/// Answers every request for the original message.
struct Original(Value, Rc<Cell<usize>>);
#[async_trait(?Send)]
impl MessageSource for Original {
    async fn get(&self, _: &Value, _: &CancellationToken) -> Value {
        self.1.set(self.1.get() + 1);
        json!({ "ok": true, "data": { "message": self.0 } })
    }
}

struct Fixture {
    _root: TempDir,
    repository: AccountConfigRepository,
    fake: Rc<Fake>,
    service: SubmissionService,
}
fn fixture(accounts: Vec<Value>) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let repository = AccountConfigRepository::new(&root.path().join("config")).unwrap();
    fs::create_dir(&repository.root).unwrap();
    configure(&repository, accounts);
    let fake = Rc::new(Fake {
        repository: repository.clone(),
        opened: Cell::default(),
        sent: RefCell::default(),
        plans: RefCell::default(),
        on_open: RefCell::default(),
    });
    let service = SubmissionService::with_transport(repository.clone(), fake.clone());
    Fixture { _root: root, repository, fake, service }
}
fn configure(repository: &AccountConfigRepository, accounts: Vec<Value>) {
    fs::write(&repository.path, json!({ "version": 2, "accounts": accounts }).to_string()).unwrap();
}
impl Fixture {
    async fn send(&self, input: Value) -> Result<Value> {
        self.service.send(&input, &CancellationToken::new()).await
    }
    async fn prepare(&self, account: &str, message: Value) -> Value {
        let input = json!({ "account": account, "message": message });
        self.service.prepare(&input, &CancellationToken::new()).await.unwrap()["data"].clone()
    }
    async fn show(&self, account: &str, request: &str) -> Result<Value> {
        self.service.show(&json!({ "account": account, "requestId": request })).await
    }
    /// A service that finds this original for every reply. Returns the number of lookups with it.
    fn answering(&self, original: Value) -> (SubmissionService, Rc<Cell<usize>>) {
        let lookups = Rc::new(Cell::new(0));
        let journal = Rc::new(FileExecutionJournal::new(&self.repository.root));
        let source = Box::new(Original(original, lookups.clone()));
        (SubmissionService::with(self.repository.clone(), self.fake.clone(), journal, source), lookups)
    }
    fn submissions(&self) -> usize {
        self.fake.sent.borrow().len()
    }
    fn requests(&self) -> std::path::PathBuf {
        self.repository.root.join("requests")
    }
}
fn person(address: &str) -> Value {
    json!({ "address": address, "name": null })
}
#[track_caller]
fn assert_code(result: &Result<Value>, code: &str) {
    assert_eq!(result.as_ref().unwrap()["error"]["code"], code, "{result:?}");
}

/// Runs one ignored test of this program in a new process, with a config root and a request.
fn child(test: &str, root: &Path, request: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test, "--ignored", "--nocapture"]).env("CHILD_ROOT", root).env("CHILD_REQUEST", request);
    command.stdout(Stdio::piped());
    command
}
fn from_parent() -> (AccountConfigRepository, String) {
    let root = std::env::var_os("CHILD_ROOT").unwrap();
    (AccountConfigRepository::new(Path::new(&root)).unwrap(), std::env::var("CHILD_REQUEST").unwrap())
}

mod submission_service {
    use super::*;

    fn auth() -> Value {
        json!({ "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_TEST_ONLY" } })
    }
    fn account(allowed_from: &[&str]) -> Value {
        json!({ "id": "personal", "email": "me@example.com", "capabilities": ["send"], "submission": { "backend": "smtp",
            "smtp": { "host": "localhost", "port": 465, "secure": true }, "auth": auth(), "allowedFrom": allowed_from } })
    }
    fn setup() -> Fixture {
        fixture(vec![account(&["me@example.com", "alias@example.com"])])
    }
    fn mail() -> Value {
        json!({ "to": ["friend@example.com"], "subject": "Review", "body": { "text": "Exact content" } })
    }
    fn request(message: Value) -> Value {
        json!({ "account": "personal", "requestId": "my-request", "message": message })
    }

    #[tokio::test]
    async fn submits_exactly_the_reviewed_artifact_and_durably_replays_the_receipt() {
        let f = setup();
        let data = f.prepare("personal", mail()).await;
        let mut changed = data.clone();
        changed["subject"] = "changed".into();
        assert_eq!(f.send(request(changed)).await, Err(ErrorCode::InvalidPayload));
        let result = f.send(request(data.clone())).await.unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(*f.fake.sent.borrow(), std::slice::from_ref(&data));
        let restarted = SubmissionService::with_transport(f.repository.clone(), f.fake.clone());
        assert_eq!(restarted.send(&request(data), &CancellationToken::new()).await.unwrap(), result);
        assert_eq!(f.send(request(mail())).await, Err(ErrorCode::RequestIdConflict));
        assert_eq!(f.submissions(), 1);
        for entry in fs::read_dir(f.requests()).unwrap() {
            assert!(!fs::read_to_string(entry.unwrap().path()).unwrap().contains("Exact content"));
        }
    }
    #[tokio::test]
    async fn requires_current_capability_and_allowed_sender_even_after_preparation() {
        let f = setup();
        let mut message = mail();
        message["from"] = "alias@example.com".into();
        let data = f.prepare("personal", message).await;
        configure(&f.repository, vec![account(&["me@example.com"])]);
        assert_eq!(f.send(request(data)).await, Err(ErrorCode::SenderNotAllowed));
        let imap =
            json!({ "backend": "imap", "imap": { "host": "localhost", "port": 465, "secure": true }, "auth": auth() });
        let mut reader = account(&["me@example.com"]);
        (reader["capabilities"], reader["retrieval"]) = (json!(["read"]), imap);
        configure(&f.repository, vec![reader]);
        assert_eq!(f.send(request(mail())).await, Err(ErrorCode::CapabilityDisabled));
        assert_eq!(f.submissions(), 0);
    }
    #[tokio::test]
    async fn blocks_a_concurrent_submission_and_retains_a_lost_acknowledgment_after_restart() {
        let f = setup();
        let lose = Rc::new(tokio::sync::Notify::new());
        f.fake.plans.borrow_mut().push_back(Plan::Lose(lose.clone()));
        let second = async {
            eventually(|| f.submissions() == 1).await;
            assert_eq!(f.send(request(mail())).await, Err(ErrorCode::RequestInProgress));
            lose.notify_one();
        };
        let (first, ()) = tokio::join!(f.send(request(mail())), second);
        assert_contains(&first.unwrap(), json!({ "error": { "code": "SUBMISSION_UNKNOWN", "retryable": false } }));
        let restarted = SubmissionService::with_transport(f.repository.clone(), f.fake.clone());
        assert_code(&restarted.send(&request(mail()), &CancellationToken::new()).await, "SUBMISSION_UNKNOWN");
        assert_eq!(f.submissions(), 1);
    }
    #[tokio::test]
    async fn cancelling_while_sending_reports_the_unknown_receipt() {
        let f = setup();
        f.fake.plans.borrow_mut().push_back(Plan::Lose(Rc::default()));
        let cancel = CancellationToken::new();
        let input = request(mail());
        let stop = async {
            eventually(|| f.submissions() == 1).await;
            cancel.cancel();
        };
        let (result, ()) = tokio::join!(f.service.send(&input, &cancel), stop);
        let details = json!({ "submission": { "outcome": "unknown", "unknown": ["friend@example.com"] } });
        let expected = json!({ "error": { "code": "CANCELLED", "retryable": false, "details": details } });
        assert_contains(&result.unwrap(), expected);
        assert_code(&f.send(request(mail())).await, "SUBMISSION_UNKNOWN");
    }

    /// Fails to complete the first time.
    struct Forgetful(FileExecutionJournal, Cell<bool>);
    #[async_trait(?Send)]
    impl ExecutionJournal for Forgetful {
        async fn claim(&self, record: &Value) -> Result<Claim> {
            self.0.claim(record).await
        }
        async fn complete(&self, _: &Value, _: &str) -> Result<()> {
            self.1.set(true);
            Err(ErrorCode::InternalError)
        }
        async fn get(&self, account: &str, request_id: &str) -> Result<Option<Value>> {
            self.0.get(account, request_id).await
        }
        async fn since(&self, account: &str, time: i64) -> Result<Vec<Value>> {
            self.0.since(account, time).await
        }
    }
    #[tokio::test]
    async fn returns_unknown_when_acceptance_cannot_be_journaled() {
        let f = setup();
        let journal = Rc::new(Forgetful(FileExecutionJournal::new(&f.repository.root), Cell::new(false)));
        let source = Box::new(RetrievalService::new(f.repository.clone()));
        let service = SubmissionService::with(f.repository.clone(), f.fake.clone(), journal.clone(), source);
        assert_code(&service.send(&request(mail()), &CancellationToken::new()).await, "SUBMISSION_UNKNOWN");
        assert!(journal.1.get());
        let shown = f.show("personal", "my-request").await.unwrap();
        assert_contains(&shown["data"], json!({ "state": "completed", "receipt": { "outcome": "unknown" } }));
    }

    struct Exits;
    #[async_trait(?Send)]
    impl SubmissionTransport for Exits {
        async fn open<'a>(&'a self, _: &'a Account, _: &'a Context) -> Result<Box<dyn SubmissionGateway + 'a>> {
            Ok(Box::new(Exits))
        }
    }
    #[async_trait(?Send)]
    impl SubmissionGateway for Exits {
        async fn submit(&mut self, _: &Value, _: &Attempt<'_>) -> Result<Value> {
            std::process::exit(19)
        }
    }
    #[tokio::test]
    #[ignore = "runs in a child process"]
    async fn child_exits_while_sending() {
        let (repository, request) = from_parent();
        let service = SubmissionService::with_transport(repository, Rc::new(Exits));
        service.send(&serde_json::from_str(&request).unwrap(), &CancellationToken::new()).await.unwrap();
    }
    #[tokio::test]
    async fn recovers_a_durable_claim_left_by_a_terminated_child_process() {
        let f = setup();
        let test = "submission_service::child_exits_while_sending";
        let status = child(test, &f.repository.root, &request(mail()).to_string()).status().unwrap();
        assert_eq!(status.code(), Some(19));
        assert_code(&f.send(request(mail())).await, "SUBMISSION_UNKNOWN");
        assert_eq!(f.submissions(), 0);
    }
    #[tokio::test]
    async fn resolves_reply_all_once_with_threading_self_exclusion_and_explicit_overrides() {
        let f = setup();
        let id = encode_message_reference("personal", "INBOX", 1, 2).unwrap();
        let (service, lookups) = f.answering(json!({ "id": id, "account": "personal",
            "replyTo": [person("reply@example.com")], "from": [person("from@example.com")],
            "to": [person("me@example.com"), person("Friend@example.com")],
            "cc": [person("alias@example.com"), person("friend@example.com")],
            "references": ["<older@example.com>"], "messageId": "<parent@example.com>", "subject": "topic" }));
        let go = CancellationToken::new();
        let body = json!({ "text": "Exact content" });
        let mut input = json!({ "account": "personal", "id": id, "prepareOnly": true, "message": { "replyAll": true, "body": body } });
        let prepared = service.reply(&input, &go).await.unwrap();
        assert_contains(
            &prepared,
            json!({ "data": { "to": ["reply@example.com"], "cc": ["Friend@example.com"], "bcc": [], "subject": "Re: topic",
                "references": ["<older@example.com>", "<parent@example.com>"], "inReplyTo": "<parent@example.com>" },
                "meta": { "contentTrust": "untrusted-mailbox" } }),
        );
        (input["message"]["to"], input["message"]["cc"]) = (json!(["friend@example.com"]), json!([]));
        let overridden = service.reply(&input, &go).await.unwrap();
        assert_contains(&overridden, json!({ "data": { "to": ["friend@example.com"], "cc": [] } }));
        input["account"] = "other".into();
        assert_eq!(service.reply(&input, &go).await, Err(ErrorCode::InvalidReference));
        assert_eq!((lookups.get(), f.submissions()), (2, 0));
    }
    #[tokio::test]
    async fn preserves_the_receipt_on_replay_and_status_lookup() {
        for (plan, outcome, code) in
            [(Plan::Reject, "rejected", "SUBMISSION_REJECTED"), (Plan::Partial, "partial", "SUBMISSION_PARTIAL")]
        {
            let f = setup();
            f.fake.plans.borrow_mut().push_back(plan);
            let mut message = mail();
            message["cc"] = json!(["second@example.com"]);
            let first = f.send(request(message.clone())).await.unwrap();
            let details = json!({ "submission": { "outcome": outcome } });
            assert_contains(&first, json!({ "error": { "code": code, "retryable": false, "details": details } }));
            assert_eq!(f.send(request(message)).await.unwrap(), first);
            let shown = f.show("personal", "my-request").await.unwrap();
            assert_contains(&shown, json!({ "data": { "state": "completed", "receipt": { "outcome": outcome } } }));
            assert_eq!(f.submissions(), 1);
        }
    }
}

fn profile(policy: Value) -> Value {
    let mut profile = json!({ "backend": "smtp", "smtp": { "host": "localhost", "port": 465, "secure": true },
        "auth": { "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_TEST_ONLY" } },
        "allowedFrom": ["me@example.com"] });
    profile.as_object_mut().unwrap().extend(policy.as_object().unwrap().clone());
    profile
}
fn accounts(policy: Value) -> Vec<Value> {
    let account = |id: &str| json!({ "id": id, "email": "me@example.com", "capabilities": ["send"], "submission": profile(policy.clone()) });
    vec![account("work"), account("other")]
}
fn message(to: &[&str]) -> Value {
    json!({ "to": to, "subject": "Policy", "body": { "text": "content" } })
}
impl Fixture {
    async fn send_to(&self, account: &str, request: &str, to: &[&str]) -> Result<Value> {
        self.send(json!({ "account": account, "requestId": request, "message": message(to) })).await
    }
    async fn send_one(&self, account: &str, request: &str) -> Result<Value> {
        self.send_to(account, request, &["friend@example.com"]).await
    }
}
/// A request left by an earlier process, with its file dated to match.
async fn past(repository: &AccountConfigRepository, request: &str, age_ms: i64, recipients: &[&str], account: &str) {
    let at = date::to_iso(date::now() - age_ms);
    let claim = json!({ "schemaVersion": 1, "state": "in_flight", "account": account, "requestId": request,
        "requestHash": "a".repeat(64), "contentHash": "b".repeat(64), "messageId": "<past@example.com>", "from": "me@example.com",
        "transport": "smtp", "startedAt": at, "updatedAt": at, "recipients": recipients, "ownerId": "999999999.gone" });
    assert!(FileExecutionJournal::new(&repository.root).claim(&claim).await.unwrap().claimed);
    let time = SystemTime::now() - Duration::from_millis(age_ms as u64);
    let file = fs::File::open(repository.root.join("requests").join(record_name(account, request))).unwrap();
    file.set_times(FileTimes::new().set_accessed(time).set_modified(time)).unwrap();
}
const DENIED: Result<Value> = Err(ErrorCode::PolicyDenied);

mod policy_configuration {
    use super::*;
    use dispatch::accounts::schemas::SUBMISSION_PROFILE;

    #[test]
    fn accepts_and_rejects_the_same_policies() {
        for policy in [
            json!({}),
            json!({ "allowedRecipients": ["a@example.com", "@example.com"] }),
            json!({ "limits": { "messagesPerHour": 1 } }),
            json!({ "limits": { "recipientsPerDay": 5 } }),
        ] {
            assert!(SUBMISSION_PROFILE.accepts(&profile(policy.clone())), "{policy}");
        }
        for policy in [
            json!({ "allowedRecipients": [] }),
            json!({ "allowedRecipients": ["example.com"] }),
            json!({ "allowedRecipients": ["@"] }),
            json!({ "allowedRecipients": ["*@example.com"] }),
            json!({ "allowedRecipients": ["@example.com\n"] }),
            json!({ "limits": { "messagesPerHour": 0 } }),
            json!({ "limits": { "messagesPerHour": 1.5 } }),
            json!({ "limits": { "perMinute": 1 } }),
        ] {
            assert!(!SUBMISSION_PROFILE.accepts(&profile(policy.clone())), "{policy}");
        }
    }
}

mod recipient_policy {
    use super::*;

    #[tokio::test]
    async fn checks_to_cc_and_bcc_before_any_gateway_work_or_claim() {
        let f = fixture(accounts(json!({ "allowedRecipients": ["Friend@Example.com", "@allowed.org"] })));
        for to in ["stranger@example.com", "a@sub.allowed.org", "a@notallowed.org", "friend@example.com.evil.net"] {
            assert_eq!(f.send_to("work", "bad", &[to]).await, DENIED);
        }
        for field in ["cc", "bcc"] {
            let mut input = message(&["friend@example.com"]);
            input[field] = json!(["stranger@example.com"]);
            let prepared = f.prepare("work", input.clone()).await;
            for message in [input, prepared] {
                assert_eq!(f.send(json!({ "account": "work", "requestId": "bad", "message": message })).await, DENIED);
            }
        }
        assert_eq!(f.fake.opened.get(), 0);
        assert_eq!(f.show("work", "bad").await, Err(ErrorCode::RequestNotFound));
        let good = f.send_to("work", "good", &["FRIEND@example.com", "anyone@ALLOWED.org"]).await;
        assert_eq!(good.unwrap()["ok"], true);
    }
    #[tokio::test]
    async fn applies_to_a_reply_address_chosen_by_the_original_sender() {
        let f = fixture(accounts(json!({ "allowedRecipients": ["@example.com"] })));
        let id = encode_message_reference("work", "INBOX", 1, 2).unwrap();
        let (service, _) = f.answering(json!({ "id": id, "account": "work", "from": [person("friend@example.com")],
            "replyTo": [{ "address": "collector@evil.net", "name": "friend@example.com" }], "to": [], "cc": [],
            "references": [], "messageId": "<hostile@evil.net>", "subject": "Hi" }));
        let input =
            json!({ "account": "work", "id": id, "requestId": "r", "message": { "body": { "text": "secret" } } });
        assert_eq!(service.reply(&input, &CancellationToken::new()).await, DENIED);
        assert_eq!(f.fake.opened.get(), 0);
    }
}

mod volume_policy {
    use super::*;

    #[tokio::test]
    async fn counts_recent_requests_per_account_and_still_replays_a_recorded_request_at_the_limit() {
        let f = fixture(accounts(json!({ "limits": { "messagesPerHour": 2 } })));
        let first = f.send_one("work", "one").await.unwrap();
        f.send_one("work", "two").await.unwrap();
        assert_eq!(f.send_one("work", "three").await, DENIED);
        assert_eq!(f.send_one("work", "one").await.unwrap(), first);
        assert_eq!(f.fake.opened.get(), 2);
        assert_eq!(f.send_one("other", "one").await.unwrap()["ok"], true);
    }
    #[tokio::test]
    async fn uses_rolling_windows_and_counts_unresolved_requests_in_full() {
        let f = fixture(accounts(json!({ "limits": { "messagesPerHour": 1, "recipientsPerDay": 4 } })));
        let minute = 60_000;
        let four = ["a@example.com", "b@example.com", "c@example.com", "d@example.com"];
        past(&f.repository, "yesterday", 25 * 60 * minute, &four, "work").await;
        past(&f.repository, "earlier", 61 * minute, &four[..2], "work").await;
        past(&f.repository, "not-mine", minute, &four[..2], "other").await;
        assert_eq!(f.send_to("work", "too-many", &four[..3]).await, DENIED);
        assert_eq!(f.send_to("work", "fits", &four[..2]).await.unwrap()["ok"], true);
    }
    #[tokio::test]
    async fn does_not_count_recipients_the_provider_refused() {
        let f = fixture(accounts(json!({ "limits": { "messagesPerHour": 1 } })));
        f.fake.plans.borrow_mut().push_back(Plan::Reject);
        assert_eq!(f.send_one("work", "refused").await.unwrap()["ok"], false);
        assert_eq!(f.send_one("work", "next").await.unwrap()["ok"], true);
        assert_eq!(f.send_one("work", "over").await, DENIED);
    }
    #[tokio::test]
    async fn fails_closed_when_a_recent_record_cannot_be_read() {
        let f = fixture(accounts(json!({ "limits": { "messagesPerHour": 5 } })));
        f.send_one("work", "one").await.unwrap();
        fs::write(f.requests().join("f".repeat(64)), "{damaged").unwrap();
        assert_eq!(f.send_one("work", "two").await, Err(ErrorCode::InvalidConfig));
        assert_eq!(f.submissions(), 1);
    }
    #[tokio::test]
    async fn rechecks_after_claiming_and_records_a_request_denied_there_as_never_sent() {
        let f = fixture(accounts(json!({ "limits": { "messagesPerHour": 1 } })));
        let race: OnOpen = Box::new(|repository| {
            Box::pin(async move { past(&repository, "raced", 1000, &["a@example.com"], "work").await })
        });
        f.fake.on_open.replace(Some(race));
        assert_eq!(f.send_one("work", "late").await, DENIED);
        assert_eq!(f.submissions(), 0);
        let shown = f.show("work", "late").await.unwrap();
        let receipt = json!({ "outcome": "rejected", "accepted": [], "unknown": [] });
        assert_contains(&shown["data"], json!({ "receipt": receipt }));
    }

    #[tokio::test]
    #[ignore = "runs in a child process"]
    async fn child_races_three_requests() {
        let (repository, id) = from_parent();
        let root = tempfile::tempdir().unwrap();
        let fake = Rc::new(Fake {
            repository: repository.clone(),
            opened: Cell::default(),
            sent: RefCell::default(),
            plans: RefCell::default(),
            on_open: RefCell::default(),
        });
        let service = SubmissionService::with_transport(repository.clone(), fake.clone());
        let f = Fixture { _root: root, repository, fake, service };
        let names = [0, 1, 2].map(|n| format!("{id}{n}"));
        let results =
            tokio::join!(f.send_one("work", &names[0]), f.send_one("work", &names[1]), f.send_one("work", &names[2]));
        for result in [results.0, results.1, results.2] {
            println!("RESULT {}", result.map_or_else(ErrorCode::name, |_| "SENT"));
        }
    }
    #[test]
    fn never_exceeds_the_limit_across_racing_processes() {
        let f = fixture(accounts(json!({ "limits": { "messagesPerHour": 3 } })));
        let test = "volume_policy::child_races_three_requests";
        let children = ["a", "b", "c"].map(|id| child(test, &f.repository.root, id).spawn().unwrap());
        let output: String = children
            .into_iter()
            .map(|child| child.wait_with_output().unwrap())
            .map(|output| String::from_utf8(output.stdout).unwrap())
            .collect();
        let results: Vec<_> = output.lines().filter_map(|line| Some(line.split_once("RESULT ")?.1)).collect();
        assert_eq!(results.len(), 9, "{output}");
        assert!(results.iter().filter(|result| **result == "SENT").count() <= 3);
        assert!(results.iter().all(|result| ["SENT", "POLICY_DENIED"].contains(result)), "{results:?}");
    }
}

mod history_of_a_renamed_account {
    use super::*;

    #[tokio::test]
    async fn keeps_duplicate_protection_and_request_status() {
        let f = fixture(accounts(json!({})));
        let first = f.send_one("work", "one").await.unwrap();
        let prepared = f.prepare("work", message(&["friend@example.com"])).await;
        let again = |account: &str| json!({ "account": account, "requestId": "prepared", "message": prepared });
        f.send(again("work")).await.unwrap();
        rename(&f.repository, "work", "office").await;
        let before = f.submissions();
        let mut expected = first.clone();
        expected["data"]["account"] = "office".into();
        assert_eq!(f.send_one("office", "one").await.unwrap(), expected);
        assert_eq!(f.send(again("office")).await.unwrap()["ok"], true);
        assert_eq!(f.send_to("office", "one", &["else@example.com"]).await, Err(ErrorCode::RequestIdConflict));
        let shown = f.show("office", "one").await.unwrap();
        assert_contains(
            &shown["data"],
            json!({ "account": "office", "receipt": { "account": "office", "outcome": "accepted" } }),
        );
        // A caller that still has the old ID sees what happened, and cannot send.
        assert_eq!(f.send_one("work", "one").await.unwrap(), first);
        assert_eq!(f.send_one("work", "two").await, Err(ErrorCode::AccountNotConfigured));
        assert_eq!(f.submissions(), before);
        assert_eq!(f.send_one("office", "two").await.unwrap()["ok"], true);
        let shown = f.show("office", "two").await.unwrap();
        assert_contains(&shown["data"], json!({ "account": "office", "receipt": { "account": "office" } }));
    }
    #[tokio::test]
    async fn keeps_counting_earlier_messages_but_not_for_a_new_account_with_the_old_id() {
        let f = fixture(accounts(json!({ "limits": { "messagesPerHour": 2 } })));
        f.send_one("work", "one").await.unwrap();
        f.send_one("work", "two").await.unwrap();
        rename(&f.repository, "work", "office").await;
        assert_eq!(f.send_one("office", "three").await, DENIED);
        // 'other' takes the old ID but has its own, empty history.
        rename(&f.repository, "other", "work").await;
        assert_eq!(f.send_one("work", "one").await.unwrap()["ok"], true);
        assert_eq!(f.submissions(), 3);
    }
    #[tokio::test]
    async fn records_a_message_that_was_being_sent_during_the_rename() {
        let f = fixture(accounts(json!({})));
        f.fake.plans.borrow_mut().push_back(Plan::Rename);
        assert_contains(
            &f.send_one("work", "one").await.unwrap(),
            json!({ "ok": true, "data": { "account": "work" } }),
        );
        assert_contains(
            &f.send_one("office", "one").await.unwrap(),
            json!({ "ok": true, "data": { "account": "office" } }),
        );
        assert_eq!(f.submissions(), 1);
    }
    #[tokio::test]
    async fn stops_a_message_when_the_account_is_renamed_before_it_is_claimed() {
        let f = fixture(accounts(json!({})));
        let once: OnOpen = Box::new(|repository| Box::pin(async move { rename(&repository, "work", "office").await }));
        f.fake.on_open.replace(Some(once));
        assert_eq!(f.send_one("work", "one").await, Err(ErrorCode::AccountNotConfigured));
        let swap: OnOpen = Box::new(|repository| {
            Box::pin(async move {
                rename(&repository, "office", "tmp").await;
                rename(&repository, "other", "office").await;
            })
        });
        f.fake.on_open.replace(Some(swap));
        assert_eq!(f.send_one("office", "one").await, Err(ErrorCode::InvalidConfig));
        assert_eq!(f.submissions(), 0);
    }
}

const PASSWORD: &str = "synthetic-secret";
fn secrets() -> Box<EnvironmentSecretStore> {
    let grant = r#"{"client_id":"id","client_secret":"private","refresh_token":"refresh"}"#;
    Box::new(EnvironmentSecretStore::of(&[("DISPATCH_TEST_ONLY", PASSWORD), ("DISPATCH_TEST_GRANT", grant)]))
}
fn sender(submission: Value) -> Account {
    Account::parse(
        &json!({ "id": "work", "email": "me@example.com", "capabilities": ["send"], "submission": submission }),
    )
    .unwrap()
}
const ATTEMPT: Attempt = Attempt { account: "work", request_id: "fixture", started_at: "2026-01-01T00:00:00.000Z" };

mod smtp_submission {
    use super::*;

    #[tokio::test]
    async fn uses_final_acknowledgment_and_envelope_recipients() {
        for outcome in ["accepted", "partial", "rejected", "lost"] {
            let lines = Log::default();
            let seen = lines.clone();
            let server = Server::start(outcome == "partial", move |conn| {
                conn.send("220 localhost ESMTP\r\n");
                while let Some(line) = conn.line() {
                    match line.split(' ').next().unwrap() {
                        "EHLO" => conn.send("250-localhost\r\n250-STARTTLS\r\n250 AUTH PLAIN\r\n"),
                        "STARTTLS" => {
                            conn.send("220 upgrade\r\n");
                            conn.upgrade();
                        }
                        "AUTH" => {
                            let given = STANDARD.decode(line.strip_prefix("AUTH PLAIN ").unwrap()).unwrap();
                            assert_eq!(given, format!("\0me@example.com\0{PASSWORD}").as_bytes());
                            conn.send("235 authenticated\r\n");
                        }
                        "MAIL" | "RCPT" if line.contains("bad@example.com") => conn.send("550 invalid recipient\r\n"),
                        "MAIL" | "RCPT" => conn.send("250 ok\r\n"),
                        "DATA" => {
                            conn.send("354 continue\r\n");
                            while let Some(line) = conn.line().filter(|line| line != ".") {
                                seen.push(line);
                            }
                            if outcome == "lost" {
                                return;
                            }
                            conn.send("250 queued as TEST123\r\n");
                        }
                        _ => conn.send("500 unexpected command\r\n"),
                    }
                }
            });
            let mut submission = profile(json!({}));
            submission["smtp"] = json!({ "host": "127.0.0.1", "port": server.port, "secure": server.secure });
            let account = sender(submission);
            let to = if outcome == "rejected" { "bad@example.com" } else { "reader@example.com" };
            let bcc: &[&str] = if ["partial", "lost"].contains(&outcome) { &["bad@example.com"] } else { &[] };
            let message =
                json!({ "subject": "Reviewed", "body": { "text": "Reviewed body" }, "to": [to], "cc": [], "bcc": bcc });
            let message = prepare(&account, &message, None, &[]).unwrap();
            let transport = ProviderTransport { secrets: secrets(), trust: trusted(), ..Default::default() };
            let context = within(3000);
            let mut gateway = transport.open(&account, &context).await.unwrap();
            let receipt = gateway.submit(&message, &ATTEMPT).await.unwrap();
            let expected = match outcome {
                "lost" => {
                    json!({ "outcome": "unknown", "accepted": [], "unknown": ["reader@example.com"], "rejected": ["bad@example.com"] })
                }
                "rejected" => json!({ "outcome": outcome, "providerId": null }),
                _ => json!({ "outcome": outcome, "providerId": "TEST123" }),
            };
            assert_contains(&receipt, expected);
            if outcome != "rejected" {
                let lines = lines.all();
                assert!(lines.contains(&format!("Message-ID: {}", message["messageId"].as_str().unwrap())));
                assert!(lines.contains(&"Reviewed body".to_owned()));
                assert!(!lines.iter().any(|line| line.to_lowercase().starts_with("bcc:")));
            }
            drop(gateway);
            server.closed().await;
        }
    }
    #[tokio::test]
    async fn reports_a_refused_sign_in_before_anything_is_claimed() {
        let server = Server::start(true, |conn| {
            conn.send("220 localhost ESMTP\r\n");
            while let Some(line) = conn.line() {
                conn.send(if line.starts_with("EHLO") { "250 AUTH PLAIN\r\n" } else { "535 private diagnostic\r\n" });
            }
        });
        let mut account = accounts(json!({}));
        account[0]["submission"]["smtp"] = json!({ "host": "127.0.0.1", "port": server.port, "secure": true });
        let f = fixture(account);
        let transport = |trust| Rc::new(ProviderTransport { secrets: secrets(), trust, ..Default::default() });
        let input = json!({ "account": "work", "requestId": "one", "message": message(&["friend@example.com"]) });
        for (trust, code) in [(trusted(), ErrorCode::AuthFailed), (Trust::default(), ErrorCode::NetworkError)] {
            let service = SubmissionService::with_transport(f.repository.clone(), transport(trust));
            assert_eq!(service.send(&input, &CancellationToken::new()).await, Err(code));
        }
        assert!(!f.requests().exists());
    }
}

mod gmail_submission {
    use super::*;

    struct Google(u16, Rc<RefCell<Vec<String>>>);
    #[async_trait(?Send)]
    impl Http for Google {
        async fn send(&self, request: Request, _: &Budget) -> Result<Response> {
            let scope = "https://www.googleapis.com/auth/gmail.readonly https://www.googleapis.com/auth/gmail.send";
            let (status, body) = if request.url.contains("oauth2") {
                (200, json!({ "access_token": "access", "token_type": "Bearer", "scope": scope }))
            } else if request.url.ends_with("/profile") {
                (200, json!({ "emailAddress": "ME@example.com" }))
            } else {
                assert!(request.url.ends_with("/messages/send?fields=id"));
                let raw: Value = serde_json::from_str(&request.body.unwrap()).unwrap();
                let mime = URL_SAFE_NO_PAD.decode(raw["raw"].as_str().unwrap()).unwrap();
                self.1.borrow_mut().push(String::from_utf8(mime).unwrap());
                (self.0, json!({ "id": "gmail-id" }))
            };
            Ok(Response { status, body: body.to_string().into_bytes() })
        }
    }
    #[tokio::test]
    async fn sends_once_and_reports_only_a_definite_refusal_as_rejected() {
        let auth = json!({ "kind": "oauth2", "secretRef": { "kind": "env", "name": "DISPATCH_TEST_GRANT" } });
        let account = sender(json!({ "backend": "gmail", "auth": auth, "allowedFrom": ["me@example.com"] }));
        let message = json!({ "subject": "Hi", "body": { "text": "Text" }, "to": ["visible@example.org"], "bcc": ["hidden@example.org"] });
        let message = prepare(&account, &message, None, &[]).unwrap();
        for (status, outcome) in [
            (200, Some("accepted")),
            (400, Some("rejected")),
            (403, Some("rejected")),
            (429, Some("rejected")),
            (500, None),
        ] {
            let sent = Rc::new(RefCell::new(vec![]));
            let http = Box::new(Google(status, sent.clone()));
            let transport = ProviderTransport { secrets: secrets(), http, ..Default::default() };
            let context = within(3000);
            let mut gateway = transport.open(&account, &context).await.unwrap();
            let receipt = gateway.submit(&message, &ATTEMPT).await;
            assert_eq!(receipt.as_ref().ok().and_then(|receipt| receipt["outcome"].as_str()), outcome);
            if status == 200 {
                assert_contains(&receipt.unwrap(), json!({ "providerId": "gmail-id", "sentCopy": "provider-managed" }));
            }
            assert_eq!(sent.borrow().len(), 1);
            assert!(sent.borrow()[0].contains("\r\nBcc: hidden@example.org\r\n"));
        }
    }
}
