//! Port of AccountService.test.ts.

mod support;

use async_trait::async_trait;
use dispatch::accounts::connections::{AccountConnectionTester, ConnectionTester, SecretOverride};
use dispatch::accounts::model::{Account, SecretRef, Server as Address};
use dispatch::accounts::probes::PasswordProbe;
use dispatch::accounts::schemas::ACCOUNT;
use dispatch::accounts::{AccountService, AdminOptions};
use dispatch::config::AccountConfigRepository;
use dispatch::http::HttpsClient;
use dispatch::operation::{CancellationToken, Context};
use dispatch::retrieval::errors::{ErrorCode, Result};
use dispatch::secrets::*;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::Path;
use std::rc::Rc;
use support::*;
use tempfile::TempDir;

fn input(id: &str) -> Value {
    json!({ "id": id, "email": "me@example.com", "retrieval": {
        "backend": "imap", "imap": { "host": "private.example.com", "port": 993, "secure": true },
        "auth": { "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_PRIVATE_PASSWORD" } },
    } })
}
fn submission() -> Value {
    json!({ "backend": "smtp", "smtp": { "host": "smtp.private.example.com", "port": 465, "secure": true },
        "auth": { "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_SMTP_PASSWORD" } },
        "allowedFrom": ["alias@example.com"] })
}
/// Copies of `base` with some keys replaced or added.
fn with(base: &Value, changes: Value) -> Value {
    let mut result = base.clone();
    for (key, value) in changes.as_object().unwrap() {
        result[key] = value.clone();
    }
    result
}
fn operator() -> AdminOptions {
    AdminOptions::attended()
}
fn unattended() -> AdminOptions {
    AdminOptions::default()
}
fn names(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return vec![] };
    entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
}

/// Counts calls and answers each one the same way until told otherwise.
type Behaviour = Box<dyn Fn() -> Result<()>>;
#[derive(Clone)]
struct Tester {
    calls: Rc<Cell<usize>>,
    behaviour: Rc<RefCell<Behaviour>>,
}
impl Tester {
    fn new() -> Self {
        Self { calls: Rc::default(), behaviour: Rc::new(RefCell::new(Box::new(|| Ok(())))) }
    }
    fn then(&self, behaviour: impl Fn() -> Result<()> + 'static) {
        *self.behaviour.borrow_mut() = Box::new(behaviour);
    }
}
#[async_trait(?Send)]
impl ConnectionTester for Tester {
    async fn test(&self, _: &Account, _: &Context, _: Option<&dyn SecretOverride>) -> Result<()> {
        self.calls.set(self.calls.get() + 1);
        (self.behaviour.borrow())()
    }
}
struct NoAdmin;
#[async_trait(?Send)]
impl SecretAdmin for NoAdmin {
    async fn create(&self, _: &SecretRef, _: &SecretValue, _: &[Destination], _: &SecretContext) -> Result<()> {
        panic!("unexpected create")
    }
    async fn release(&self, _: &SecretRef, _: &SecretContext) -> Result<SecretValue> {
        panic!("unexpected release")
    }
    async fn bind(&self, _: &SecretRef, _: &[Destination], _: &SecretContext) -> Result<()> {
        panic!("unexpected bind")
    }
}

struct Fixture {
    root: TempDir,
    repo: AccountConfigRepository,
    tester: Tester,
    service: AccountService,
}
fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let repo = AccountConfigRepository::new(&root.path().join("config")).unwrap();
    let tester = Tester::new();
    let service = AccountService::with(repo.clone(), Box::new(tester.clone()), Box::new(NoAdmin));
    Fixture { root, repo, tester, service }
}
fn stored(repo: &AccountConfigRepository) -> Vec<Value> {
    repo.read().unwrap().accounts.iter().map(Account::to_value).collect()
}

mod account_use_cases {
    use super::*;

    #[tokio::test]
    async fn lists_an_absent_store_without_writes_and_requires_an_explicit_valid_id() {
        let f = fixture();
        assert_eq!(f.service.list(), Ok(vec![]));
        assert_eq!(f.service.show("missing"), Err(ErrorCode::AccountNotConfigured));
        assert_eq!(f.service.test("missing", &unattended()).await, Err(ErrorCode::AccountNotConfigured));
        for id in ["", "../work", &"a".repeat(129)] {
            assert_eq!(f.service.show(id), Err(ErrorCode::InvalidArgument));
        }
        assert_eq!(f.tester.calls.get(), 0);
        assert!(names(f.root.path()).is_empty());
    }
    #[tokio::test]
    async fn verifies_before_saving_and_returns_sanitized_summaries() {
        let f = fixture();
        let repo = f.repo.clone();
        f.tester.then(move || {
            assert!(repo.read().unwrap().accounts.is_empty());
            Ok(())
        });
        let account = with(&input("Work.v1"), json!({ "submission": submission() }));
        let result = f.service.provision(&account, &operator()).await.unwrap();
        // Compared as text, so key order is checked too.
        assert_eq!(
            result.to_string(),
            r#"{"id":"Work.v1","email":"me@example.com","capabilities":["read"],"retrievalBackend":"imap","submissionBackend":"smtp"}"#
        );
        assert_eq!(f.service.show("Work.v1"), Ok(result.clone()));
        assert_eq!(f.service.list(), Ok(vec![result]));
        let saved = &stored(&f.repo)[0];
        assert_eq!(saved["submission"], submission());
        assert_eq!(saved["capabilities"], json!(["read"]));
    }
    #[tokio::test]
    async fn accepts_only_a_hostname_or_ip_address_as_a_server_host() {
        let at = |host: &str| {
            let mut account = with(&input("Work.v1"), json!({ "capabilities": ["read"] }));
            account["retrieval"]["imap"]["host"] = host.into();
            account
        };
        for host in [
            "imap.example.com",
            "imap.example.com.",
            "localhost",
            "mail_server",
            "xn--bcher-kva.example",
            "127.0.0.1",
            "::1",
            "2001:db8::1",
        ] {
            assert!(ACCOUNT.accepts(&at(host)), "{host}");
        }
        let f = fixture();
        let long_label = format!("{}.example", "a".repeat(64));
        for host in [
            "",
            " ",
            "imap.example.com ",
            "imap.example.com\n",
            "imap.example.com:993",
            "imaps://example.com",
            "user@example.com",
            "example.com/x",
            "example.com\0.evil.example",
            "[::1]",
            "::1%lo0",
            ".example.com",
            "a..example.com",
            "-a.example.com",
            "b\u{fc}cher.example",
            &long_label,
            &"a.".repeat(128),
        ] {
            assert_eq!(f.service.provision(&at(host), &operator()).await, Err(ErrorCode::InvalidConfig), "{host}");
            let mut account = with(&input("Work.v1"), json!({ "submission": submission() }));
            account["submission"]["smtp"]["host"] = host.into();
            assert_eq!(f.service.provision(&account, &operator()).await, Err(ErrorCode::InvalidConfig), "{host}");
        }
        assert_eq!(f.tester.calls.get(), 0);
    }
    #[tokio::test]
    async fn testing_a_saved_account_does_not_change_configuration() {
        let f = fixture();
        f.service.provision(&input("Work.v1"), &unattended()).await.unwrap();
        let read = || (fs::read(&f.repo.path).unwrap(), fs::metadata(&f.repo.path).unwrap().modified().unwrap());
        let before = read();
        assert_eq!(f.service.test("Work.v1", &unattended()).await, f.service.show("Work.v1"));
        assert_eq!(read(), before);
        assert_eq!(names(&f.repo.root), ["config.json"]);
        assert_eq!(f.tester.calls.get(), 2);
    }
    #[tokio::test]
    async fn rejects_invalid_provisioning_before_io() {
        let f = fixture();
        let base = input("Work.v1");
        let mut inline = base.clone();
        inline["retrieval"]["auth"] = json!({ "kind": "password", "password": "private-password" });
        for value in [
            with(&base, json!({ "id": "../work" })),
            with(&base, json!({ "password": "private-password" })),
            with(&base, json!({ "capabilities": ["send"] })),
            with(&base, json!({ "capabilities": [] })),
            inline,
        ] {
            assert_eq!(f.service.provision(&value, &unattended()).await, Err(ErrorCode::InvalidConfig));
        }
        assert_eq!(f.tester.calls.get(), 0);
        assert!(names(f.root.path()).is_empty());
    }
    #[tokio::test]
    async fn accepts_explicit_send_only_accounts_without_inventing_an_imap_profile() {
        let account =
            json!({ "id": "send", "email": "me@example.com", "capabilities": ["send"], "submission": submission() });
        let result = fixture().service.provision(&account, &operator()).await.unwrap();
        assert_contains(
            &result,
            json!({ "capabilities": ["send"], "retrievalBackend": null, "submissionBackend": "smtp" }),
        );
    }
    #[tokio::test]
    async fn leaves_no_store_on_connection_failure() {
        let f = fixture();
        f.tester.then(|| Err(ErrorCode::NetworkError));
        assert_eq!(f.service.provision(&input("a"), &unattended()).await, Err(ErrorCode::NetworkError));
        assert!(names(f.root.path()).is_empty());
        f.tester.then(|| Ok(()));
        f.service.provision(&input("a"), &unattended()).await.unwrap();
    }
    #[tokio::test]
    async fn refuses_duplicates_without_testing_or_overwriting_the_original() {
        let f = fixture();
        f.service.provision(&input("a"), &unattended()).await.unwrap();
        let original = fs::read(&f.repo.path).unwrap();
        let other = with(&input("a"), json!({ "email": "other@example.com" }));
        assert_eq!(f.service.provision(&other, &unattended()).await, Err(ErrorCode::InvalidConfig));
        assert_eq!(f.tester.calls.get(), 1);
        assert_eq!(fs::read(&f.repo.path).unwrap(), original);
    }
    #[tokio::test]
    async fn serializes_competing_adds() {
        let f = fixture();
        let other = AccountService::with(f.repo.clone(), Box::new(Tester::new()), Box::new(NoAdmin));
        let options = unattended();
        let (one, two, same) = (input("one"), input("two"), input("same"));
        let (a, b) = tokio::join!(f.service.provision(&one, &options), other.provision(&two, &options));
        assert!(a.is_ok() && b.is_ok());
        let (a, b) = tokio::join!(f.service.provision(&same, &options), other.provision(&same, &options));
        assert_eq!([&a, &b].iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(a.err().or(b.err()), Some(ErrorCode::InvalidConfig));
        assert_eq!(f.service.list().unwrap().len(), 3);
    }
    #[tokio::test]
    async fn validates_deadlines_and_cancellation_before_connection_or_writes() {
        let f = fixture();
        for timeout_ms in [0, 120_001] {
            let options = AdminOptions { timeout_ms: Some(timeout_ms), ..unattended() };
            assert_eq!(f.service.provision(&input("a"), &options).await, Err(ErrorCode::InvalidArgument));
        }
        let options = unattended();
        options.cancel.cancel();
        assert_eq!(f.service.provision(&input("a"), &options).await, Err(ErrorCode::Cancelled));
        assert_eq!(f.tester.calls.get(), 0);
        assert!(names(f.root.path()).is_empty());
    }
    #[tokio::test]
    async fn does_not_save_after_timeout_or_cancellation() {
        struct Stalled(CancellationToken);
        #[async_trait(?Send)]
        impl ConnectionTester for Stalled {
            async fn test(&self, _: &Account, _: &Context, _: Option<&dyn SecretOverride>) -> Result<()> {
                self.0.cancel();
                std::future::pending().await
            }
        }
        for code in [ErrorCode::Timeout, ErrorCode::Cancelled] {
            let f = fixture();
            let options = AdminOptions { timeout_ms: Some(30), ..unattended() };
            let token = if code == ErrorCode::Cancelled { options.cancel.clone() } else { CancellationToken::new() };
            let service = AccountService::with(f.repo.clone(), Box::new(Stalled(token)), Box::new(NoAdmin));
            assert_eq!(service.provision(&input("a"), &options).await, Err(code));
            assert!(names(f.root.path()).is_empty());
        }
    }
    #[tokio::test]
    async fn checks_cancellation_again_under_the_write_lock() {
        let f = fixture();
        let lock = f.repo.root.join(".config-v2.lock");
        fs::create_dir_all(&lock).unwrap();
        let options = unattended();
        let account = input("a");
        let (result, ()) = tokio::join!(f.service.provision(&account, &options), async {
            eventually(|| f.tester.calls.get() == 1).await;
            options.cancel.cancel();
            fs::remove_dir(&lock).unwrap();
        });
        assert_eq!(result, Err(ErrorCode::Cancelled));
        assert!(names(&f.repo.root).is_empty());
    }
    #[tokio::test]
    async fn refuses_legacy_config_before_probing_and_preserves_its_exact_bytes() {
        let f = fixture();
        fs::create_dir(&f.repo.root).unwrap();
        let legacy = r#"{"version":"1.0.0","password":"legacy-secret"}"#;
        fs::write(&f.repo.path, legacy).unwrap();
        let result = f.service.provision(&input("a"), &unattended()).await;
        assert_eq!(result, Err(ErrorCode::ConfigMigrationRequired));
        assert_eq!(f.tester.calls.get(), 0);
        assert_eq!(fs::read_to_string(&f.repo.path).unwrap(), legacy);
    }
}

mod operator_authority {
    use super::*;

    #[tokio::test]
    async fn imports_only_a_read_only_account_unattended() {
        let f = fixture();
        let read = input("Work.v1");
        let grant = |key: &str| {
            let mut account = read.clone();
            account["retrieval"][key] = true.into();
            account
        };
        for value in [
            grant("allowMoves"),
            grant("allowReadStatus"),
            with(&read, json!({ "submission": submission() })),
            with(&read, json!({ "submission": submission(), "capabilities": ["read", "send"] })),
            json!({ "id": "send", "email": "me@example.com", "capabilities": ["send"], "submission": submission() }),
        ] {
            assert_eq!(f.service.provision(&value, &unattended()).await, Err(ErrorCode::InteractiveRequired));
        }
        // Rejected before any secret is resolved, connection opened, or file created.
        assert_eq!(f.tester.calls.get(), 0);
        assert!(stored(&f.repo).is_empty());
        let mut saved = read.clone();
        saved["retrieval"]["auth"]["secretRef"] =
            json!({ "kind": "keychain", "service": "dispatch.v2", "account": "x" });
        f.service.provision(&saved, &unattended()).await.unwrap();
        assert_eq!(f.service.list().unwrap().len(), 1);
    }
    #[tokio::test]
    async fn requires_an_operator_to_widen_a_stored_account_while_revoking_stays_unattended() {
        let f = fixture();
        let server = json!({ "host": "smtp.private.example.com", "port": 465, "secure": true });
        let auth = |name: &str| json!({ "kind": "password", "secretRef": { "kind": "env", "name": name } });
        let profile = json!({ "backend": "smtp", "smtp": server, "auth": auth("DISPATCH_SMTP"),
            "allowedFrom": ["me@example.com", "alias@example.com"] });
        let account = with(&input("Work.v1"), json!({ "submission": profile }));
        f.service.provision(&account, &operator()).await.unwrap();
        let before = fs::read_to_string(&f.repo.path).unwrap();
        let update = async |change: &Value, options: AdminOptions| {
            f.service.update(&with(change, json!({ "account": "Work.v1" })), &options).await
        };
        let submit = |change: Value, capabilities: Value| json!({ "config": { "capabilities": capabilities, "submission": with(&profile, change) } });
        f.tester.calls.set(0);
        let read = || json!(["read"]);
        let both = || json!(["read", "send"]);
        for change in [
            json!({ "allowMoves": true }),
            json!({ "allowReadStatus": true }),
            json!({ "enableSend": true }),
            json!({ "config": { "capabilities": ["read", "send"] } }),
            json!({ "config": { "capabilities": ["send"] } }),
            submit(json!({ "allowedFrom": ["me@example.com", "alias@example.com", "other@example.com"] }), read()),
            submit(json!({ "smtp": with(&server, json!({ "host": "attacker.example.com" })) }), read()),
            submit(json!({ "smtp": with(&server, json!({ "port": 2525 })) }), read()),
            submit(json!({ "auth": auth("GITHUB_TOKEN") }), read()),
            // Policy is the operator's in both directions, so even a stricter one is theirs to set.
            submit(json!({ "allowedRecipients": ["@example.com"] }), read()),
            submit(json!({ "limits": { "messagesPerHour": 1 } }), read()),
        ] {
            assert_eq!(update(&change, unattended()).await, Err(ErrorCode::InteractiveRequired), "{change}");
        }
        assert_eq!(f.tester.calls.get(), 0);
        assert_eq!(fs::read_to_string(&f.repo.path).unwrap(), before);
        for change in [json!({ "allowMoves": true }), json!({ "allowReadStatus": true }), json!({ "enableSend": true })]
        {
            update(&change, operator()).await.unwrap();
        }
        assert_contains(
            &f.service.show("Work.v1").unwrap(),
            json!({ "capabilities": ["read", "send"], "allowMoves": true, "allowReadStatus": true }),
        );
        // Same or narrower access: a repeated grant, a shorter sender list, then each revocation.
        update(&json!({ "allowMoves": true }), unattended()).await.unwrap();
        update(&submit(json!({ "allowedFrom": ["ME@example.com"] }), both()), unattended()).await.unwrap();
        assert_eq!(update(&submit(json!({}), both()), unattended()).await, Err(ErrorCode::InteractiveRequired));
        for change in [
            json!({ "allowMoves": false }),
            json!({ "allowReadStatus": false }),
            json!({ "config": { "capabilities": ["read"] } }),
        ] {
            update(&change, unattended()).await.unwrap();
        }
        assert_contains(
            &stored(&f.repo)[0],
            json!({ "capabilities": ["read"], "retrieval": { "allowMoves": false, "allowReadStatus": false },
                "submission": { "allowedFrom": ["ME@example.com"] } }),
        );
        assert_eq!(update(&json!({ "enableSend": true }), unattended()).await, Err(ErrorCode::InteractiveRequired));
    }
    #[tokio::test]
    async fn cannot_drop_or_loosen_a_submission_policy_unattended() {
        let f = fixture();
        let profile =
            with(&submission(), json!({ "allowedRecipients": ["@example.com"], "limits": { "messagesPerHour": 2 } }));
        let account = with(&input("Work.v1"), json!({ "capabilities": ["read", "send"], "submission": profile }));
        f.service.provision(&account, &operator()).await.unwrap();
        let before = fs::read_to_string(&f.repo.path).unwrap();
        for change in [
            submission(),
            with(&profile, json!({ "limits": { "messagesPerHour": 3 } })),
            with(&profile, json!({ "allowedRecipients": ["@example.com", "@other.org"] })),
        ] {
            let change = json!({ "account": "Work.v1",
                "config": { "capabilities": ["read", "send"], "submission": change } });
            assert_eq!(f.service.update(&change, &unattended()).await, Err(ErrorCode::InteractiveRequired));
        }
        assert_eq!(fs::read_to_string(&f.repo.path).unwrap(), before);
        // Turning sending off and on again keeps the saved policy.
        let off = json!({ "account": "Work.v1", "config": { "capabilities": ["read"] } });
        f.service.update(&off, &unattended()).await.unwrap();
        let on = json!({ "account": "Work.v1", "enableSend": true });
        f.service.update(&on, &operator()).await.unwrap();
        assert_eq!(stored(&f.repo)[0]["submission"], profile);
    }
}

mod rename {
    use super::*;

    fn to(account: &str, next: &str) -> Value {
        json!({ "account": account, "newAccount": next })
    }
    #[tokio::test]
    async fn changes_only_the_id_and_keeps_naming_the_first_history() {
        let f = fixture();
        for id in ["first", "work", "last"] {
            let account = with(&input(id), json!({ "submission": submission() }));
            f.service.provision(&account, &operator()).await.unwrap();
        }
        let before = stored(&f.repo);
        f.tester.calls.set(0);
        let renamed = f.service.rename(&to("work", "office"), &operator()).await.unwrap();
        assert_eq!(renamed, with(&f.service.show("first").unwrap(), json!({ "id": "office" })));
        let office = with(&before[1], json!({ "id": "office", "historyId": "work" }));
        assert_eq!(stored(&f.repo), [before[0].clone(), office, before[2].clone()]);
        f.service.rename(&to("office", "desk"), &operator()).await.unwrap();
        assert_eq!(stored(&f.repo)[1], with(&before[1], json!({ "id": "desk", "historyId": "work" })));
        f.service.rename(&to("desk", "work"), &operator()).await.unwrap();
        assert_eq!(stored(&f.repo), before);
        assert_eq!(f.tester.calls.get(), 0);
    }
    #[tokio::test]
    async fn rejects_unusable_taken_and_unknown_ids_and_unattended_callers_without_writing() {
        let f = fixture();
        for id in ["work", "home"] {
            f.service.provision(&input(id), &operator()).await.unwrap();
        }
        let bytes = fs::read(&f.repo.path).unwrap();
        let long = "a".repeat(129);
        for (from, next) in
            [("work", "work"), ("work", "home"), ("work", "../x"), ("work", ""), ("work", &*long), ("", "new")]
        {
            let result = f.service.rename(&to(from, next), &operator()).await;
            assert_eq!(result, Err(ErrorCode::InvalidArgument), "{from} to {next}");
        }
        let missing = f.service.rename(&to("missing", "new"), &operator()).await;
        assert_eq!(missing, Err(ErrorCode::AccountNotConfigured));
        let alone = f.service.rename(&to("work", "new"), &unattended()).await;
        assert_eq!(alone, Err(ErrorCode::InteractiveRequired));
        let options = operator();
        options.cancel.cancel();
        assert_eq!(f.service.rename(&to("work", "new"), &options).await, Err(ErrorCode::Cancelled));
        assert_eq!(fs::read(&f.repo.path).unwrap(), bytes);
    }
    #[tokio::test]
    async fn lets_one_of_two_competing_renames_win() {
        let f = fixture();
        for id in ["work", "home"] {
            f.service.provision(&input(id), &operator()).await.unwrap();
        }
        let (work, home, options) = (to("work", "new"), to("home", "new"), operator());
        let (a, b) = tokio::join!(f.service.rename(&work, &options), f.service.rename(&home, &options));
        assert!(a.is_ok() != b.is_ok());
        let accounts = stored(&f.repo);
        assert_ne!(accounts[0]["id"], accounts[1]["id"]);
    }
    #[tokio::test]
    async fn gives_a_new_account_that_reuses_an_old_id_its_own_history() {
        let f = fixture();
        f.service.provision(&input("work"), &operator()).await.unwrap();
        f.service.rename(&to("work", "office"), &operator()).await.unwrap();
        assert_eq!(f.service.provision(&input("work"), &unattended()).await.unwrap()["id"], "work");
        let histories = || -> Vec<(String, String)> {
            let accounts = f.repo.read().unwrap().accounts;
            accounts.iter().map(|account| (account.id.clone(), account.history_key().to_owned())).collect()
        };
        let keys: Vec<_> = histories().into_iter().map(|(_, key)| key).collect();
        assert_eq!(keys[0], "work");
        assert_ne!(keys[0], keys[1]);
        // Swapping names moves neither history.
        for (from, next) in [("office", "tmp"), ("work", "office"), ("tmp", "work")] {
            f.service.rename(&to(from, next), &operator()).await.unwrap();
        }
        assert_eq!(histories(), [("work".into(), keys[0].clone()), ("office".into(), keys[1].clone())]);
    }
    #[tokio::test]
    async fn never_takes_a_history_from_input_and_refuses_a_config_where_two_accounts_share_one() {
        let f = fixture();
        let named = with(&input("a"), json!({ "historyId": "other" }));
        assert_eq!(f.service.provision(&named, &operator()).await, Err(ErrorCode::InvalidConfig));
        f.service.provision(&input("work"), &operator()).await.unwrap();
        f.service.rename(&to("work", "office"), &operator()).await.unwrap();
        let change = json!({ "account": "office", "config": { "capabilities": ["read"], "historyId": "other" } });
        assert_eq!(f.service.update(&change, &operator()).await, Err(ErrorCode::InvalidConfig));
        let mut accounts = stored(&f.repo);
        accounts.push(with(&input("work"), json!({ "capabilities": ["read"] })));
        assert_eq!(f.repo.replace(&accounts).await, Err(ErrorCode::InvalidConfig));
    }
    #[tokio::test]
    async fn leaves_a_renamed_account_fully_usable() {
        let f = fixture();
        f.service.provision(&input("work"), &operator()).await.unwrap();
        f.service.rename(&to("work", "office"), &operator()).await.unwrap();
        f.service.update(&json!({ "account": "office", "allowMoves": true }), &operator()).await.unwrap();
        assert_contains(
            &stored(&f.repo)[0],
            json!({ "id": "office", "historyId": "work", "retrieval": { "allowMoves": true } }),
        );
        let imap = Probe::default();
        let tester = tester(&[("DISPATCH_PRIVATE_PASSWORD", "x")], &imap, &imap);
        AccountService::with(f.repo.clone(), Box::new(tester), Box::new(NoAdmin))
            .test("office", &unattended())
            .await
            .unwrap();
        assert_eq!(imap.hosts.borrow().len(), 1);
    }
}

type Refusal = Rc<dyn Fn(&str) -> Result<()>>;
/// Records the hosts it was asked to sign in to, with the password used.
#[derive(Clone)]
struct Probe {
    hosts: Rc<RefCell<Vec<(String, String)>>>,
    answer: Rc<RefCell<Refusal>>,
}
impl Default for Probe {
    fn default() -> Self {
        let accept: Refusal = Rc::new(|_| Ok(()));
        Self { hosts: Rc::default(), answer: Rc::new(RefCell::new(accept)) }
    }
}
impl Probe {
    fn then(&self, answer: impl Fn(&str) -> Result<()> + 'static) {
        *self.answer.borrow_mut() = Rc::new(answer);
    }
    fn count(&self) -> usize {
        self.hosts.borrow().len()
    }
    fn contacted(&self, host: &str) -> bool {
        self.hosts.borrow().iter().any(|(name, _)| name == host)
    }
}
#[async_trait(?Send)]
impl PasswordProbe for Probe {
    async fn test(&self, _: &str, server: &Address, password: &SecretValue, _: &Context) -> Result<()> {
        self.hosts.borrow_mut().push((server.host.clone(), password.reveal().to_owned()));
        let answer = self.answer.borrow().clone();
        answer(&server.host)
    }
}
fn tester(environment: &[(&str, &str)], imap: &Probe, smtp: &Probe) -> AccountConnectionTester {
    AccountConnectionTester {
        secrets: Box::new(EnvironmentSecretStore::of(environment)),
        imap: Box::new(imap.clone()),
        smtp: Box::new(smtp.clone()),
        http: Box::new(HttpsClient::default()),
    }
}
fn account(value: Value) -> Account {
    Account::parse(&value).unwrap()
}

mod connection_adapter_routing {
    use super::*;

    const BOTH: [(&str, &str); 2] =
        [("DISPATCH_PRIVATE_PASSWORD", "read-secret"), ("DISPATCH_SMTP_PASSWORD", "send-secret")];

    #[tokio::test]
    async fn resolves_only_enabled_profiles_independently() {
        let (imap, smtp) = (Probe::default(), Probe::default());
        let tester = tester(&BOTH, &imap, &smtp);
        let read = with(&input("a"), json!({ "capabilities": ["read"], "submission": submission() }));
        tester.test(&account(read.clone()), &within(5000), None).await.unwrap();
        assert_eq!(smtp.count(), 0);
        let both = with(&read, json!({ "capabilities": ["read", "send"] }));
        tester.test(&account(both), &within(5000), None).await.unwrap();
        assert_eq!(*smtp.hosts.borrow(), [("smtp.private.example.com".to_owned(), "send-secret".to_owned())]);
        let send =
            json!({ "id": "send", "email": "me@example.com", "capabilities": ["send"], "submission": submission() });
        tester.test(&account(send), &within(5000), None).await.unwrap();
        assert_eq!(imap.count(), 2);
        assert_eq!(imap.hosts.borrow()[0].1, "read-secret");
    }
    #[tokio::test]
    async fn missing_enabled_credentials_prevent_a_connection() {
        let probe = Probe::default();
        let read = account(with(&input("a"), json!({ "capabilities": ["read"] })));
        let result = tester(&[], &probe, &probe).test(&read, &within(5000), None).await;
        assert_eq!(result, Err(ErrorCode::AuthRequired));
        assert_eq!(probe.count(), 0);
    }
    #[tokio::test]
    async fn a_failed_second_profile_prevents_provisioning_despite_successful_imap_verification() {
        let f = fixture();
        let (imap, smtp) = (Probe::default(), Probe::default());
        smtp.then(|_| Err(ErrorCode::AuthFailed));
        let service = AccountService::with(f.repo.clone(), Box::new(tester(&BOTH, &imap, &smtp)), Box::new(NoAdmin));
        let both = with(&input("a"), json!({ "capabilities": ["read", "send"], "submission": submission() }));
        assert_eq!(service.provision(&both, &operator()).await, Err(ErrorCode::AuthFailed));
        assert_eq!(imap.count(), 1);
        assert!(names(f.root.path()).is_empty());
    }
}

type Released = std::collections::BTreeSet<String>;
/// Behaves like the native helper: one item, released only to its bound servers.
#[derive(Clone, Default)]
struct Keychain {
    servers: Rc<RefCell<Released>>,
    events: Rc<RefCell<Vec<String>>>,
    fail_create: Rc<Cell<Option<ErrorCode>>>,
    cancel_on_create: Rc<RefCell<Option<CancellationToken>>>,
}
impl Keychain {
    fn count(&self, event: &str) -> usize {
        self.events.borrow().iter().filter(|name| name.starts_with(event)).count()
    }
    fn servers(&self) -> Vec<String> {
        self.servers.borrow().iter().cloned().collect()
    }
    fn bind_all(&self, to: &[Destination]) -> String {
        let names: Vec<_> = to.iter().map(|server| server.encode().unwrap()).collect();
        self.servers.borrow_mut().extend(names.iter().cloned());
        names.join(" ")
    }
}
#[async_trait(?Send)]
impl SecretStore for Keychain {
    async fn resolve(&self, _: &SecretRef, to: &Destination, _: &SecretContext) -> Result<SecretValue> {
        if self.servers.borrow().contains(&to.encode()?) {
            SecretValue::new("synthetic-password")
        } else {
            Err(ErrorCode::AuthRequired)
        }
    }
}
#[async_trait(?Send)]
impl SecretAdmin for Keychain {
    async fn create(
        &self,
        reference: &SecretRef,
        value: &SecretValue,
        to: &[Destination],
        _: &SecretContext,
    ) -> Result<()> {
        let SecretRef::Keychain { account, .. } = reference else { panic!("unexpected reference") };
        let servers = self.bind_all(to);
        self.events.borrow_mut().push(format!("create {account} {} {servers}", value.reveal()));
        if let Some(cancel) = &*self.cancel_on_create.borrow() {
            cancel.cancel();
        }
        self.fail_create.get().map_or(Ok(()), Err)
    }
    async fn release(&self, _: &SecretRef, _: &SecretContext) -> Result<SecretValue> {
        self.events.borrow_mut().push("release".into());
        SecretValue::new("synthetic-password")
    }
    async fn bind(&self, _: &SecretRef, to: &[Destination], _: &SecretContext) -> Result<()> {
        let servers = self.bind_all(to);
        self.events.borrow_mut().push(format!("bind {servers}"));
        Ok(())
    }
}

mod explicit_credential_provisioning {
    use super::*;

    const SECRET: &str = "synthetic-private-password";
    fn config() -> Value {
        let mut account = input("Work.v1");
        account["retrieval"]["auth"]["secretRef"] =
            json!({ "kind": "keychain", "service": "dispatch.v2", "account": "new-item" });
        account
    }
    fn with_credential() -> AdminOptions {
        AdminOptions { credential: Some(SecretValue::new(SECRET).unwrap()), ..unattended() }
    }
    #[tokio::test]
    async fn verifies_a_credential_before_creating_its_item_and_saving_only_the_reference() {
        let f = fixture();
        let (probe, keychain) = (Probe::default(), Keychain::default());
        let (repo, events) = (f.repo.clone(), keychain.events.clone());
        probe.then(move |_| {
            assert!(repo.read().unwrap().accounts.is_empty() && events.borrow().is_empty());
            Ok(())
        });
        let service =
            AccountService::with(f.repo.clone(), Box::new(tester(&[], &probe, &probe)), Box::new(keychain.clone()));
        let result = service.provision(&config(), &with_credential()).await.unwrap();
        assert_eq!(probe.hosts.borrow()[0].1, SECRET);
        assert_eq!(*keychain.events.borrow(), [format!("create new-item {SECRET} imap:private.example.com:993")]);
        assert_eq!(stored(&f.repo)[0]["retrieval"], config()["retrieval"]);
        assert!(!fs::read_to_string(&f.repo.path).unwrap().contains(SECRET));
        assert!(!result.to_string().contains("secretRef") && !result.to_string().contains(SECRET));
        assert_eq!(service.provision(&config(), &with_credential()).await, Err(ErrorCode::InvalidConfig));
        assert_eq!(keychain.count("create"), 1);
    }
    #[tokio::test]
    async fn never_writes_credentials_on_authentication_failure_or_cancellation() {
        for code in [ErrorCode::AuthFailed, ErrorCode::Cancelled] {
            let f = fixture();
            let options = with_credential();
            let cancel = options.cancel.clone();
            f.tester.then(move || {
                if code == ErrorCode::Cancelled {
                    cancel.cancel();
                    return Ok(());
                }
                Err(code)
            });
            assert_eq!(f.service.provision(&config(), &options).await, Err(code));
            assert!(names(f.root.path()).is_empty());
        }
    }
    #[tokio::test]
    async fn preserves_existing_config_on_keychain_failure_and_cancellation_during_creation() {
        let f = fixture();
        f.service.provision(&input("existing"), &unattended()).await.unwrap();
        let before = fs::read(&f.repo.path).unwrap();
        let keychain = Keychain::default();
        let service = AccountService::with(f.repo.clone(), Box::new(Tester::new()), Box::new(keychain.clone()));
        keychain.fail_create.set(Some(ErrorCode::AuthRequired));
        assert_eq!(service.provision(&config(), &with_credential()).await, Err(ErrorCode::AuthRequired));
        keychain.fail_create.set(None);
        let options = with_credential();
        *keychain.cancel_on_create.borrow_mut() = Some(options.cancel.clone());
        assert_eq!(service.provision(&config(), &options).await, Err(ErrorCode::Cancelled));
        assert_eq!(fs::read(&f.repo.path).unwrap(), before);
    }
    #[tokio::test]
    async fn rejects_credential_creation_for_env_and_extra_submission_profiles_before_testing() {
        let f = fixture();
        for value in [
            input("a"),
            with(&config(), json!({ "submission": submission() })),
            with(&config(), json!({ "submission": submission(), "capabilities": ["read", "send"] })),
        ] {
            assert_eq!(f.service.provision(&value, &with_credential()).await, Err(ErrorCode::InvalidConfig));
        }
        assert_eq!(f.tester.calls.get(), 0);
    }
}

mod credentials_bound_to_servers {
    use super::*;

    const IMAP: &str = "imap:imap.example.com:993";
    const SMTP: &str = "smtp:smtp.example.com:465";
    const ATTACKER: &str = "attacker.example";

    fn server(host: &str, port: u16) -> Value {
        json!({ "host": host, "port": port, "secure": true })
    }
    fn imap() -> Value {
        server("imap.example.com", 993)
    }
    fn smtp() -> Value {
        server("smtp.example.com", 465)
    }
    fn auth() -> Value {
        json!({ "kind": "password",
            "secretRef": { "kind": "keychain", "service": "dispatch.v2", "account": "item" } })
    }
    fn read(server: Value) -> Value {
        json!({ "id": "work", "email": "me@example.com", "capabilities": ["read"],
            "retrieval": { "backend": "imap", "imap": server, "auth": auth() } })
    }
    fn profile(server: Value) -> Value {
        json!({ "backend": "smtp", "smtp": server, "auth": auth(), "allowedFrom": ["me@example.com"] })
    }
    struct Bound {
        _root: TempDir,
        repo: AccountConfigRepository,
        keychain: Keychain,
        probe: Probe,
        service: AccountService,
    }
    fn bound(servers: &[&str]) -> Bound {
        let root = tempfile::tempdir().unwrap();
        let repo = AccountConfigRepository::new(&root.path().join("config")).unwrap();
        let (keychain, probe) = (Keychain::default(), Probe::default());
        keychain.servers.borrow_mut().extend(servers.iter().map(|name| name.to_string()));
        let connections =
            AccountConnectionTester { secrets: Box::new(keychain.clone()), ..tester(&[], &probe, &probe) };
        let service = AccountService::with(repo.clone(), Box::new(connections), Box::new(keychain.clone()));
        Bound { _root: root, repo, keychain, probe, service }
    }
    fn add_smtp() -> Value {
        json!({ "account": "work", "config": { "capabilities": ["read", "send"], "submission": profile(smtp()) } })
    }
    fn enable_send() -> Value {
        json!({ "account": "work", "enableSend": true })
    }

    #[tokio::test]
    async fn never_sends_a_bound_credential_to_a_redirected_server() {
        let k = bound(&[IMAP, SMTP]);
        for server in [server(ATTACKER, 993), server("imap.example.com", 994), smtp()] {
            // An unattended import, then a config directory the caller wrote itself.
            let account = read(server);
            assert_eq!(k.service.provision(&account, &unattended()).await, Err(ErrorCode::AuthRequired));
            k.repo.replace(&[account]).await.unwrap();
            assert_eq!(k.service.test("work", &unattended()).await, Err(ErrorCode::AuthRequired));
            k.repo.replace(&[]).await.unwrap();
        }
        let both = json!({ "capabilities": ["read", "send"], "submission": profile(server(ATTACKER, 465)) });
        k.repo.replace(&[with(&read(imap()), both)]).await.unwrap();
        let send_only = json!({ "account": "work", "config": { "capabilities": ["send"] } });
        assert_eq!(k.service.update(&send_only, &unattended()).await, Err(ErrorCode::AuthRequired));
        assert_eq!(k.probe.count(), 0);
        assert!(k.keychain.events.borrow().is_empty());
    }
    #[tokio::test]
    async fn does_not_trust_an_edited_server_because_an_operator_changes_something_else() {
        let k = bound(&[IMAP]);
        let edited = with(&read(imap()), json!({ "submission": profile(server(ATTACKER, 465)) }));
        k.repo.replace(&[edited]).await.unwrap();
        assert_eq!(k.service.update(&enable_send(), &operator()).await, Err(ErrorCode::AuthRequired));
        k.repo.replace(&[read(server(ATTACKER, 993))]).await.unwrap();
        assert_eq!(k.service.update(&add_smtp(), &operator()).await, Err(ErrorCode::AuthRequired));
        assert!(!k.probe.contacted(ATTACKER));
        assert_eq!(k.keychain.count("bind"), 0);
    }
    #[tokio::test]
    async fn binds_a_new_server_when_an_operator_adds_it_after_it_is_verified() {
        let k = bound(&[]);
        k.service.provision(&read(imap()), &operator()).await.unwrap();
        assert_eq!(k.keychain.servers(), [IMAP]);
        k.probe.then(|host| if host == "smtp.example.com" { Err(ErrorCode::AuthFailed) } else { Ok(()) });
        assert_eq!(k.service.update(&add_smtp(), &operator()).await, Err(ErrorCode::AuthFailed));
        assert_eq!(k.keychain.servers(), [IMAP]);
        k.probe.then(|_| Ok(()));
        k.service.update(&add_smtp(), &operator()).await.unwrap();
        assert_eq!(k.keychain.servers(), [IMAP, SMTP]);
        k.service.test("work", &unattended()).await.unwrap();
        let bad = bound(&[]);
        bad.probe.then(|_| Err(ErrorCode::AuthFailed));
        assert_eq!(bad.service.provision(&read(imap()), &operator()).await, Err(ErrorCode::AuthFailed));
        assert_eq!(bad.keychain.count("bind"), 0);
    }
    #[tokio::test]
    async fn creates_a_guided_credential_already_bound_to_every_server_it_was_verified_with() {
        let k = bound(&[]);
        let credential = Some(SecretValue::new("synthetic-password").unwrap());
        let both = json!({ "capabilities": ["read", "send"], "submission": profile(smtp()) });
        let options = AdminOptions { credential, ..operator() };
        k.service.provision(&with(&read(imap()), both), &options).await.unwrap();
        assert_eq!(*k.keychain.events.borrow(), [format!("create item synthetic-password {IMAP} {SMTP}")]);
        k.service.test("work", &unattended()).await.unwrap();
    }
    #[tokio::test]
    async fn bind_secret_approves_exactly_the_servers_that_were_reviewed() {
        let k = bound(&[]);
        let account = with(&read(imap()), json!({ "submission": profile(smtp()) }));
        k.repo.replace(std::slice::from_ref(&account)).await.unwrap();
        assert_eq!(k.service.test("work", &unattended()).await, Err(ErrorCode::AuthRequired));
        let uses = k.service.credential_uses("work").unwrap();
        let servers: Vec<_> = uses.iter().map(|found| found.destination.encode().unwrap()).collect();
        assert_eq!(servers, [IMAP, SMTP]);
        let alone = k.service.bind_secret("work", &uses, &unattended()).await;
        assert_eq!(alone, Err(ErrorCode::InteractiveRequired));
        let partial = k.service.bind_secret("work", &uses[..1], &operator()).await;
        assert_eq!(partial, Err(ErrorCode::InvalidConfig));
        // The file changes between the confirmation and the approval.
        let edited = with(&read(server(ATTACKER, 993)), json!({ "submission": profile(smtp()) }));
        k.repo.replace(&[edited]).await.unwrap();
        assert_eq!(k.service.bind_secret("work", &uses, &operator()).await, Err(ErrorCode::InvalidConfig));
        assert_eq!((k.probe.count(), k.keychain.count("release")), (0, 0));
        k.repo.replace(&[account]).await.unwrap();
        k.probe.then(|_| Err(ErrorCode::AuthFailed));
        assert_eq!(k.service.bind_secret("work", &uses, &operator()).await, Err(ErrorCode::AuthFailed));
        assert!(k.keychain.servers().is_empty());
        k.probe.then(|_| Ok(()));
        let before = fs::read_to_string(&k.repo.path).unwrap();
        let result = k.service.bind_secret("work", &uses, &operator()).await.unwrap();
        assert_contains(&result, json!({ "id": "work", "capabilities": ["read"] }));
        assert_eq!(fs::read_to_string(&k.repo.path).unwrap(), before);
        k.service.test("work", &unattended()).await.unwrap();
        k.service.update(&enable_send(), &operator()).await.unwrap();
    }
    #[tokio::test]
    async fn an_operator_cannot_send_a_mounted_secret_to_a_server_its_file_does_not_list() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("dispatch.v2.item"), format!("dispatch.binding.v1 {IMAP}\nsecret\n")).unwrap();
        let store = || Box::new(MountedStore::new(root.path().into()));
        let repo = AccountConfigRepository::new(&root.path().join("config")).unwrap();
        let probe = Probe::default();
        let connections = AccountConnectionTester { secrets: store(), ..tester(&[], &probe, &probe) };
        let service = AccountService::with(repo, Box::new(connections), store());
        let redirected = service.provision(&read(server(ATTACKER, 993)), &operator()).await;
        assert_eq!(redirected, Err(ErrorCode::AuthRequired));
        assert_eq!(probe.count(), 0);
        service.provision(&read(imap()), &operator()).await.unwrap();
        assert_eq!(service.update(&add_smtp(), &operator()).await, Err(ErrorCode::AuthRequired));
        assert!(!probe.contacted("smtp.example.com"));
        let uses = service.credential_uses("work").unwrap();
        service.bind_secret("work", &uses, &operator()).await.unwrap();
        service.test("work", &unattended()).await.unwrap();
    }
    #[tokio::test]
    async fn has_nothing_to_bind_for_an_environment_variable() {
        let f = fixture();
        f.service.provision(&input("a"), &unattended()).await.unwrap();
        assert_eq!(f.service.credential_uses("a"), Ok(vec![]));
        assert_eq!(f.service.bind_secret("a", &[], &operator()).await, Err(ErrorCode::InvalidConfig));
    }
    #[tokio::test]
    async fn refuses_a_variable_that_belongs_to_another_program_with_or_without_an_operator() {
        let f = fixture();
        let probe = Probe::default();
        let connections = tester(&[("GITHUB_TOKEN", "private")], &probe, &probe);
        let service = AccountService::with(f.repo.clone(), Box::new(connections), Box::new(NoAdmin));
        let mut account = read(imap());
        account["retrieval"]["auth"]["secretRef"] = json!({ "kind": "env", "name": "GITHUB_TOKEN" });
        for options in [unattended(), operator()] {
            assert_eq!(service.provision(&account, &options).await, Err(ErrorCode::AuthRequired));
        }
        assert_eq!(probe.count(), 0);
    }
}
