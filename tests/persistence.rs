//! Ports of AccountConfigRepository.test.ts, journalFiles.test.ts, and secrets.test.ts.

use async_trait::async_trait;
use dispatch::accounts::model::SecretRef;
use dispatch::config::files::*;
use dispatch::config::repository::{validate_account_config, CONFIG_BYTE_LIMIT};
use dispatch::config::{resolve_config_root, AccountConfigRepository};
use dispatch::js::date;
use dispatch::moves::journal::MoveJournal;
use dispatch::operation::CancellationToken;
use dispatch::retrieval::errors::{ErrorCode, Result};
use dispatch::secrets::*;
use dispatch::submission::journal::{ExecutionJournal, FileExecutionJournal};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::fs::{self, FileTimes};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;
use zeroize::Zeroizing;

fn fixture() -> (TempDir, AccountConfigRepository) {
    let root = tempfile::tempdir().unwrap();
    let repo = AccountConfigRepository::new(root.path()).unwrap();
    (root, repo)
}
fn account(id: &str) -> Value {
    json!({ "id": id, "email": format!("{id}@example.com"), "capabilities": ["read"], "retrieval": {
        "backend": "imap", "imap": { "host": "imap.example.com", "port": 993, "secure": true },
        "auth": { "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_WORK_PASSWORD" } },
    } })
}
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> =
        fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

mod config_roots_and_validation {
    use super::*;

    #[test]
    fn resolves_explicit_environment_and_default_roots_in_order() {
        let resolve = |explicit: Option<&str>, env: Option<&str>| {
            resolve_config_root(explicit, env.map(Into::into), Path::new("/home/user"), Path::new("/project"))
        };
        assert_eq!(resolve(Some("local"), Some("/env")), Ok("/project/local".into()));
        assert_eq!(resolve(Some("../other/./x"), None), Ok("/other/x".into()));
        assert_eq!(resolve(None, Some("/env")), Ok("/env".into()));
        assert_eq!(resolve(None, None), Ok("/home/user/.dispatch".into()));
        for blank in ["", " ", "a\0b"] {
            assert_eq!(resolve(Some(blank), None), Err(ErrorCode::InvalidArgument));
        }
        assert!(AccountConfigRepository::new(Path::new("relative")).is_err());
    }
    #[test]
    fn accepts_read_only_profiles_without_smtp_or_ai_settings() {
        let config = validate_account_config(&json!({ "version": 2, "accounts": [account("work")] })).unwrap();
        assert_eq!(config.accounts.len(), 1);
    }
    #[test]
    fn rejects_invalid_or_secret_bearing_config() {
        let with = |key: &str, value: Value| {
            let mut account = account("work");
            account[key] = value;
            json!({ "version": 2, "accounts": [account] })
        };
        let mut retrieval = account("work")["retrieval"].clone();
        retrieval["imap"]["port"] = 0.into();
        for value in [
            json!({ "version": 3, "accounts": [] }),
            json!({ "version": 2, "accounts": [account("work"), account("work")] }),
            with("id", "../work".into()),
            with("password", "secret".into()),
            with("retrieval", retrieval),
            json!({ "version": 2, "accounts": [], "settings": { "ai": { "apiKey": "secret" } } }),
        ] {
            assert_eq!(validate_account_config(&value), Err(ErrorCode::InvalidConfig), "{value}");
        }
    }
}

mod read_only_snapshots {
    use super::*;

    #[test]
    fn does_not_create_files_or_directories_for_an_absent_store() {
        let (root, _) = fixture();
        let repo = AccountConfigRepository::new(&root.path().join("missing")).unwrap();
        assert_eq!(Value::from(repo.read().unwrap()), json!({ "version": 2, "accounts": [] }));
        assert!(names(root.path()).is_empty());
    }
    #[tokio::test]
    async fn returns_independent_snapshots_and_preserves_existing_file_metadata() {
        let (root, repo) = fixture();
        repo.replace(&[account("work")]).await.unwrap();
        let before = fs::metadata(&repo.path).unwrap().modified().unwrap();
        let mut first = repo.read().unwrap();
        first.accounts.clear();
        assert_eq!(repo.read().unwrap().accounts.len(), 1);
        assert_eq!(fs::metadata(&repo.path).unwrap().modified().unwrap(), before);
        assert_eq!(names(root.path()), ["config.json"]);
    }
    #[tokio::test]
    async fn requires_explicit_migration_and_never_overwrites_legacy_contents() {
        let (root, repo) = fixture();
        let legacy =
            json!({ "version": "1.0.0", "accounts": { "work": { "credentials": { "password": "old-secret" } } } });
        fs::write(&repo.path, legacy.to_string()).unwrap();
        fs::write(root.path().join("triage.jsonl"), "historical data").unwrap();
        assert_eq!(repo.read(), Err(ErrorCode::ConfigMigrationRequired));
        assert_eq!(repo.replace(&[]).await, Err(ErrorCode::ConfigMigrationRequired));
        assert_eq!(fs::read_to_string(&repo.path).unwrap(), legacy.to_string());
        assert_eq!(fs::read_to_string(root.path().join("triage.jsonl")).unwrap(), "historical data");
        assert_eq!(names(root.path()).len(), 2);
    }
    #[test]
    fn redacts_malformed_config_errors_and_bounds_file_reads() {
        let (_root, repo) = fixture();
        for content in [b"secret-invalid-json".to_vec(), vec![0xff], vec![0; CONFIG_BYTE_LIMIT + 1]] {
            fs::write(&repo.path, content).unwrap();
            assert_eq!(repo.read(), Err(ErrorCode::InvalidConfig));
        }
    }
    #[test]
    fn rejects_symlinked_roots_and_files() {
        let (root, repo) = fixture();
        let target = root.path().join("target.json");
        fs::write(&target, r#"{"version":2,"accounts":[]}"#).unwrap();
        symlink(&target, &repo.path).unwrap();
        assert_eq!(repo.read(), Err(ErrorCode::InvalidConfig));
        let link = root.path().join("linked");
        symlink(root.path(), &link).unwrap();
        assert_eq!(AccountConfigRepository::new(&link).unwrap().read(), Err(ErrorCode::InvalidConfig));
    }
}

mod serialized_atomic_updates {
    use super::*;

    #[tokio::test]
    async fn writes_private_files_and_releases_locks_after_invalid_and_failing_transforms() {
        let (root, repo) = fixture();
        repo.replace(&[account("work")]).await.unwrap();
        let before = fs::read_to_string(&repo.path).unwrap();
        // The bytes that the TypeScript version writes for the same account.
        let expected = json!({ "version": 2, "accounts": [account("work")] });
        assert_eq!(before, serde_json::to_string_pretty(&expected).unwrap() + "\n");
        assert_eq!(repo.replace(&[json!({ "password": "secret" })]).await, Err(ErrorCode::InvalidConfig));
        assert_eq!(repo.update(async |_| Err(ErrorCode::AuthFailed)).await, Err(ErrorCode::AuthFailed));
        assert_eq!(fs::read_to_string(&repo.path).unwrap(), before);
        assert_eq!(names(root.path()), ["config.json"]);
        assert_eq!(mode(&repo.path), 0o600);
        assert_eq!(mode(root.path()), 0o700);
        repo.replace(&[account("work"), account("second")]).await.unwrap();
        assert_eq!(repo.read().unwrap().accounts.len(), 2);
    }
    #[tokio::test]
    async fn releases_the_lock_when_an_update_is_dropped() {
        let (root, repo) = fixture();
        let stalled = repo.update(async |_| std::future::pending().await);
        assert!(tokio::time::timeout(Duration::from_millis(30), stalled).await.is_err());
        assert!(names(root.path()).is_empty());
    }
    #[tokio::test]
    async fn cleans_temporary_files_and_releases_the_lock_when_replacement_fails() {
        let (root, repo) = fixture();
        let result = repo
            .update(async |_| {
                fs::create_dir(&repo.path).unwrap(); // Force rename to fail after the temporary file is written.
                Ok(json!({ "version": 2, "accounts": [] }))
            })
            .await;
        assert_eq!(result, Err(ErrorCode::InvalidConfig));
        assert_eq!(names(root.path()), ["config.json"]);
        fs::remove_dir(&repo.path).unwrap();
        repo.replace(&[account("retry")]).await.unwrap();
        assert_eq!(repo.read().unwrap().accounts[0].id, "retry");
    }
    #[tokio::test]
    async fn times_out_without_stealing_an_existing_lock() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(".config-v2.lock")).unwrap();
        let repo = AccountConfigRepository::with_lock_timeout(root.path(), 30).unwrap();
        assert_eq!(repo.replace(&[]).await, Err(ErrorCode::Timeout));
        assert_eq!(names(root.path()), [".config-v2.lock"]);
    }

    /// Runs only as a child of the test below.
    #[tokio::test]
    async fn child_appends_an_account() {
        let (Ok(root), Ok(id)) = (std::env::var("CHILD_ROOT"), std::env::var("CHILD_ACCOUNT")) else { return };
        let repo = AccountConfigRepository::new(Path::new(&root)).unwrap();
        repo.update(async |current| {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let mut next = Value::from(current);
            next["accounts"].as_array_mut().unwrap().push(account(&id));
            Ok(next)
        })
        .await
        .unwrap();
    }
    #[test]
    fn does_not_lose_updates_from_separate_processes() {
        let (root, repo) = fixture();
        let children: Vec<Child> = ["one", "two", "three", "four"]
            .iter()
            .map(|id| {
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "serialized_atomic_updates::child_appends_an_account"])
                    .env("CHILD_ROOT", root.path())
                    .env("CHILD_ACCOUNT", id)
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        let mut ids: Vec<_> = repo.read().unwrap().accounts.into_iter().map(|account| account.id).collect();
        ids.sort();
        assert_eq!(ids, ["four", "one", "three", "two"]);
        assert_eq!(names(root.path()), ["config.json"]);
    }
}

const HOUR: i64 = 3_600_000;

/// A live process of ours, killed when the test ends.
struct Other(Child);
impl Other {
    fn start() -> Self {
        Self(Command::new("/bin/sleep").arg("60").spawn().unwrap())
    }
    fn owner(&self) -> String {
        format!("{}.owner", self.0.id())
    }
    fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Drop for Other {
    fn drop(&mut self) {
        self.stop();
    }
}
fn claim(owner: &str, started_at: i64) -> Value {
    let at = date::to_iso(started_at);
    json!({ "schemaVersion": 1, "state": "in_flight", "account": "work", "requestId": "r1", "requestHash": "a".repeat(64),
        "contentHash": "b".repeat(64), "messageId": "<m@example.com>", "from": "me@example.com", "transport": "smtp",
        "startedAt": at, "updatedAt": at, "recipients": ["you@example.com"], "ownerId": owner })
}
fn movement(account: &str, id: &str) -> Value {
    json!({ "account": account, "requestId": "r1", "action": "archive", "id": id })
}
fn only(root: &Path, dir: &str) -> PathBuf {
    let names = names(&root.join(dir));
    assert_eq!(names.len(), 1);
    root.join(dir).join(&names[0])
}

mod claim_ownership {
    use super::*;

    #[tokio::test]
    async fn tells_a_live_owner_from_a_process_that_later_reused_its_id() {
        let mut other = Other::start();
        assert_eq!(is_active(&other.owner(), date::now()).await, Ok(true));
        assert_eq!(is_active(&other.owner(), date::now() - HOUR).await, Ok(false));
        other.stop();
        assert_eq!(is_active(&other.owner(), date::now()).await, Ok(false));
    }
    #[tokio::test]
    async fn judges_a_process_of_another_user_by_the_same_rule() {
        assert_eq!(is_active("1.owner", date::now()).await, Ok(true));
        assert_eq!(is_active("1.owner", 0).await, Ok(false));
    }
    #[tokio::test]
    async fn tracks_owners_in_this_process_and_rejects_malformed_ones() {
        let owner = Owner::begin();
        let id = owner.id.clone();
        assert_eq!(is_active(&id, 0).await, Ok(true));
        drop(owner);
        assert_eq!(is_active(&id, date::now()).await, Ok(false));
        for id in ["", "0.x", "-1.x", "abc.x"] {
            assert_eq!(is_active(id, 0).await, Err(ErrorCode::InvalidConfig));
        }
    }
    #[tokio::test]
    async fn resolves_a_submission_whose_owner_id_was_reused_to_unknown() {
        let (root, other) = (tempfile::tempdir().unwrap(), Other::start());
        let journal = FileExecutionJournal::new(root.path());
        journal.claim(&claim(&other.owner(), date::now() - HOUR)).await.unwrap();
        let record = journal.get("work", "r1").await.unwrap().unwrap();
        assert_eq!(record["state"], "completed");
        assert_eq!(record["receipt"]["outcome"], "unknown");
        assert_eq!(record["receipt"]["unknown"], json!(["you@example.com"]));
    }
    #[tokio::test]
    async fn keeps_a_submission_with_a_live_owner_in_progress() {
        let (root, other) = (tempfile::tempdir().unwrap(), Other::start());
        let journal = FileExecutionJournal::new(root.path());
        journal.claim(&claim(&other.owner(), date::now())).await.unwrap();
        assert_eq!(journal.get("work", "r1").await.unwrap().unwrap()["state"], "in_flight");
    }
    #[tokio::test]
    async fn applies_to_moves_using_the_time_the_claim_was_written() {
        let (root, other) = (tempfile::tempdir().unwrap(), Other::start());
        let journal = MoveJournal::new(root.path(), movement("work", "reference"), "work");
        assert_eq!(journal.claim(&other.owner()), Ok(true));
        assert_eq!(journal.replay().await, Err(ErrorCode::RequestInProgress));
        let past = FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(3600));
        let file = fs::OpenOptions::new().write(true).open(only(root.path(), "moves")).unwrap();
        file.set_times(past).unwrap();
        assert_eq!(journal.replay().await, Err(ErrorCode::MoveUnknown));
    }
}

mod move_history_of_a_renamed_account {
    use super::*;

    fn journal(root: &Path, account: &str, id: &str) -> MoveJournal {
        MoveJournal::new(root, movement(account, id), "work")
    }
    fn receipt(account: &str) -> Value {
        json!({ "account": account, "requestId": "r1", "action": "archive", "id": "reference",
            "folder": "Archive", "destinationId": null })
    }
    #[tokio::test]
    async fn replays_an_old_receipt_under_the_new_id_and_refuses_it_for_another_message() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(journal(root.path(), "work", "reference").claim("1.owner"), Ok(true));
        journal(root.path(), "work", "reference").complete(&receipt("work")).unwrap();
        let office = journal(root.path(), "office", "reference");
        assert_eq!(office.replay().await, Ok(Some(receipt("office"))));
        assert_eq!(office.claim("1.owner"), Ok(false));
        let other = journal(root.path(), "office", "new-reference");
        assert_eq!(other.replay().await, Err(ErrorCode::RequestIdConflict));
    }
    #[tokio::test]
    async fn reads_a_receipt_written_after_the_rename_under_either_id() {
        let root = tempfile::tempdir().unwrap();
        let office = journal(root.path(), "office", "reference");
        office.claim("1.owner").unwrap();
        office.complete(&receipt("office")).unwrap();
        assert_eq!(office.replay().await, Ok(Some(receipt("office"))));
        assert_eq!(journal(root.path(), "work", "reference").replay().await, Ok(Some(receipt("work"))));
    }
}

mod record_files {
    use super::*;

    #[tokio::test]
    async fn refuses_symlinked_and_oversized_records() {
        for dir in ["requests", "moves"] {
            let (root, other) = (tempfile::tempdir().unwrap(), Other::start());
            let moves = MoveJournal::new(root.path(), movement("work", "reference"), "work");
            let requests = FileExecutionJournal::new(root.path());
            if dir == "moves" {
                moves.claim(&other.owner()).unwrap();
            } else {
                requests.claim(&claim(&other.owner(), date::now())).await.unwrap();
            }
            let read = async || if dir == "moves" { moves.replay().await } else { requests.get("work", "r1").await };
            let path = only(root.path(), dir);
            // Trailing whitespace keeps the JSON valid, so only the size can be at fault.
            let padded = fs::read_to_string(&path).unwrap() + &" ".repeat(RECORD_BYTE_LIMIT);
            fs::write(&path, padded).unwrap();
            assert_eq!(read().await, Err(ErrorCode::InvalidConfig));
            fs::rename(&path, root.path().join("elsewhere")).unwrap();
            symlink(root.path().join("elsewhere"), &path).unwrap();
            assert_eq!(read().await, Err(ErrorCode::InvalidConfig));
            fs::remove_file(&path).unwrap();
            assert_eq!(read().await, Ok(None));
        }
    }
    #[test]
    fn reads_up_to_the_limit_exactly_and_rejects_special_files_and_invalid_utf8() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, "x".repeat(10)).unwrap();
        assert_eq!(read_bounded(&path, 10).unwrap().unwrap().text, "x".repeat(10));
        assert!(read_bounded(&path, 9).is_err());
        fs::write(&path, [0xff]).unwrap();
        assert!(read_bounded(&path, 10).is_err());
        fs::create_dir(root.path().join("dir")).unwrap();
        assert!(read_bounded(&root.path().join("dir"), 10).is_err());
        assert!(Command::new("/usr/bin/mkfifo").arg(root.path().join("fifo")).status().unwrap().success());
        assert!(read_bounded(&root.path().join("fifo"), 10).is_err());
        assert!(read_bounded(&root.path().join("missing"), 10).unwrap().is_none());
    }
}

fn env_ref(name: &str) -> SecretRef {
    SecretRef::Env { name: name.into() }
}
fn work() -> SecretRef {
    env_ref("DISPATCH_WORK_PASSWORD")
}
fn item(service: &str) -> SecretRef {
    SecretRef::Keychain { service: service.into(), account: "work".into() }
}
fn reference() -> SecretRef {
    item("dispatch.v2")
}
fn imap() -> Destination {
    Destination { protocol: Protocol::Imap, host: "imap.example.com".into(), port: 993 }
}
fn anytime() -> SecretContext {
    SecretContext::default()
}
fn code<T>(result: Result<T>) -> ErrorCode {
    result.err().expect("expected a failure")
}

/// Records each request and gives every one the same answer.
#[derive(Clone)]
struct Runner {
    requests: Rc<RefCell<Vec<Value>>>,
    answer: Result<Vec<u8>>,
}
impl Runner {
    fn new(answer: Result<Vec<u8>>) -> Self {
        Self { requests: Rc::default(), answer }
    }
    fn store(&self) -> KeychainStore {
        KeychainStore::new(Box::new(self.clone()), true)
    }
}
#[async_trait(?Send)]
impl KeychainRunner for Runner {
    async fn run(&self, request: KeychainRequest, _: &SecretContext) -> Result<Zeroizing<Vec<u8>>> {
        self.requests.borrow_mut().push(serde_json::to_value(&request).unwrap());
        self.answer.clone().map(Zeroizing::new)
    }
}

mod environment_secrets {
    use super::*;

    #[tokio::test]
    async fn preserves_whitespace_and_unicode_and_observes_rotation_without_caching() {
        let rotated = Rc::new(Cell::new(false));
        let seen = rotated.clone();
        let store = EnvironmentSecretStore::new(move |_| Some(if seen.get() { "rotated" } else { "  p日本\n" }.into()));
        assert_eq!(store.resolve(&work(), &imap(), &anytime()).await.unwrap().reveal(), "  p日本\n");
        rotated.set(true);
        assert_eq!(store.resolve(&work(), &imap(), &anytime()).await.unwrap().reveal(), "rotated");
    }
    #[tokio::test]
    async fn rejects_missing_empty_and_oversized_values() {
        let long = "日".repeat(MAX_SECRET_BYTES);
        for values in [vec![], vec![("DISPATCH_WORK_PASSWORD", "")], vec![("DISPATCH_WORK_PASSWORD", &*long)]] {
            let result = EnvironmentSecretStore::of(&values).resolve(&work(), &imap(), &anytime()).await;
            assert_eq!(code(result), ErrorCode::AuthRequired);
        }
    }
    #[test]
    fn does_not_format_secret_material() {
        let value = SecretValue::new("private-secret").unwrap();
        assert_eq!(format!("{value:?} {:?}", Some(&value)), "[REDACTED] Some([REDACTED])");
    }
    #[tokio::test]
    async fn validates_references_and_cancellation_before_lookup() {
        let store = EnvironmentSecretStore::new(|_| panic!("unexpected lookup"));
        assert_eq!(code(store.resolve(&env_ref("bad name"), &imap(), &anytime()).await), ErrorCode::InvalidConfig);
        let cancelled = anytime();
        cancelled.cancel.cancel();
        assert_eq!(code(store.resolve(&work(), &imap(), &cancelled).await), ErrorCode::Cancelled);
        let now = SecretContext { timeout_ms: Some(0), ..anytime() };
        assert_eq!(code(store.resolve(&work(), &imap(), &now).await), ErrorCode::InvalidArgument);
    }
}

mod mounted_adapter {
    use super::*;

    const BOUND: &str = "dispatch.binding.v1 imap:imap.example.com:993 smtp:smtp.example.com:587\n";

    fn mounted(contents: impl AsRef<[u8]>) -> (TempDir, MountedStore) {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("dispatch.v2.work"), contents).unwrap();
        let store = MountedStore::new(root.path().into());
        (root, store)
    }
    fn server(protocol: Protocol, host: &str, port: u16) -> Destination {
        Destination { protocol, host: host.into(), port }
    }

    #[tokio::test]
    async fn reads_the_secret_without_the_binding_or_one_final_newline() {
        for (stored, expected) in [("pass word", "pass word"), (" 日本\n", " 日本"), ("a\nb\n\n", "a\nb\n")] {
            let (_root, store) = mounted(format!("{BOUND}{stored}"));
            assert_eq!(store.resolve(&reference(), &imap(), &anytime()).await.unwrap().reveal(), expected);
        }
    }
    #[tokio::test]
    async fn releases_the_secret_only_for_a_listed_server() {
        let (_root, store) = mounted(format!("{BOUND}secret"));
        store.resolve(&reference(), &server(Protocol::Imap, "IMAP.example.com.", 993), &anytime()).await.unwrap();
        for other in [
            server(Protocol::Imap, "attacker.example", 993),
            server(Protocol::Imap, "imap.example.com", 143),
            server(Protocol::Smtp, "imap.example.com", 993),
        ] {
            assert_eq!(code(store.resolve(&reference(), &other, &anytime()).await), ErrorCode::AuthRequired);
            assert_eq!(code(store.bind(&reference(), &[imap(), other], &anytime()).await), ErrorCode::AuthRequired);
        }
        assert_eq!(store.bind(&reference(), &[imap()], &anytime()).await, Ok(()));
    }
    #[tokio::test]
    async fn ignores_case_and_a_trailing_dot_in_listed_hosts() {
        let (_root, store) = mounted("dispatch.binding.v1 imap:IMAP.Example.com.:993\nsecret");
        for host in ["IMAP.Example.com.", "imap.example.com"] {
            store.resolve(&reference(), &server(Protocol::Imap, host, 993), &anytime()).await.unwrap();
        }
        for other in [
            server(Protocol::Imap, "example.com", 993),
            server(Protocol::Imap, "imap.example.com", 143),
            server(Protocol::Smtp, "imap.example.com", 993),
        ] {
            assert_eq!(code(store.resolve(&reference(), &other, &anytime()).await), ErrorCode::AuthRequired);
        }
    }
    #[tokio::test]
    async fn refuses_files_without_a_binding_and_malformed_ones() {
        let oversized = format!("{BOUND}{}", "x".repeat(MAX_SECRET_BYTES + 1));
        let unbounded = "x".repeat(1024 * 1024);
        for contents in ["", "secret", "secret\n", "imap:imap.example.com:993\nsecret", BOUND, &oversized, &unbounded] {
            let (_root, store) = mounted(contents);
            assert_eq!(code(store.resolve(&reference(), &imap(), &anytime()).await), ErrorCode::AuthRequired);
        }
        let (_root, store) = mounted([BOUND.as_bytes(), &[0xff]].concat());
        assert_eq!(code(store.resolve(&reference(), &imap(), &anytime()).await), ErrorCode::AuthRequired);
    }
    #[tokio::test]
    async fn never_leaves_its_directory_or_reads_other_names() {
        let (root, _) = mounted(format!("{BOUND}secret"));
        fs::create_dir(root.path().join("dispatch.v2.")).unwrap();
        let store = MountedStore::new(root.path().into());
        for account in ["/../dispatch.v2.work", "../work", "a/b", "missing", "w\u{f6}rk"] {
            let reference = SecretRef::Keychain { service: "dispatch.v2".into(), account: account.into() };
            assert_eq!(code(store.resolve(&reference, &imap(), &anytime()).await), ErrorCode::AuthRequired);
        }
        assert_eq!(code(store.resolve(&item("login"), &imap(), &anytime()).await), ErrorCode::AuthRequired);
        assert_eq!(code(store.resolve(&work(), &imap(), &anytime()).await), ErrorCode::InvalidConfig);
    }
    #[tokio::test]
    async fn follows_kubernetes_links_but_never_blocks_on_a_fifo() {
        let (root, store) = mounted(format!("{BOUND}secret"));
        let path = root.path().join("dispatch.v2.work");
        fs::rename(&path, root.path().join("data")).unwrap();
        symlink("data", &path).unwrap();
        store.resolve(&reference(), &imap(), &anytime()).await.unwrap();
        fs::remove_file(&path).unwrap();
        assert!(Command::new("/usr/bin/mkfifo").arg(&path).status().unwrap().success());
        assert_eq!(code(store.resolve(&reference(), &imap(), &anytime()).await), ErrorCode::AuthRequired);
    }
    #[tokio::test]
    async fn never_writes_or_releases_a_secret() {
        let (root, store) = mounted(format!("{BOUND}secret"));
        let value = SecretValue::new("new").unwrap();
        assert_eq!(code(store.create(&reference(), &value, &[imap()], &anytime()).await), ErrorCode::AuthRequired);
        assert_eq!(code(store.release(&reference(), &anytime()).await), ErrorCode::AuthRequired);
        assert_eq!(fs::read_to_string(root.path().join("dispatch.v2.work")).unwrap(), format!("{BOUND}secret"));
    }
}

mod keychain_adapter {
    use super::*;

    #[tokio::test]
    async fn reads_exact_bytes() {
        let run = Runner::new(Ok(" 日本\n\n".into()));
        assert_eq!(run.store().resolve(&reference(), &imap(), &anytime()).await.unwrap().reveal(), " 日本\n\n");
        assert_eq!(
            *run.requests.borrow(),
            [json!({ "operation": "get", "service": "dispatch.v2", "account": "work",
                "destinations": "imap:imap.example.com:993" })]
        );
    }
    #[tokio::test]
    async fn uses_create_only_semantics_for_new_credentials_without_an_upsert_fallback() {
        let run = Runner::new(Err(ErrorCode::InternalError));
        let secret = SecretValue::new("private-secret").unwrap();
        let result = run.store().create(&reference(), &secret, &[imap()], &anytime()).await;
        assert_eq!(result, Err(ErrorCode::AuthRequired));
        assert_eq!(
            *run.requests.borrow(),
            [json!({ "operation": "create", "service": "dispatch.v2", "account": "work", "value": "private-secret",
                "destinations": "imap:imap.example.com:993" })]
        );
    }
    #[tokio::test]
    async fn hides_backend_errors_and_retains_timeout_and_cancellation() {
        for (error, expected) in [
            (ErrorCode::InternalError, ErrorCode::AuthRequired),
            (ErrorCode::Timeout, ErrorCode::Timeout),
            (ErrorCode::Cancelled, ErrorCode::Cancelled),
        ] {
            let result = Runner::new(Err(error)).store().resolve(&reference(), &imap(), &anytime()).await;
            assert_eq!(code(result), expected);
        }
    }
    #[tokio::test]
    async fn fails_closed_on_unsupported_platforms_without_starting_the_helper() {
        let run = Runner::new(Ok(b"value".into()));
        let store = KeychainStore::new(Box::new(run.clone()), false);
        assert_eq!(code(store.resolve(&reference(), &imap(), &anytime()).await), ErrorCode::AuthRequired);
        assert!(run.requests.borrow().is_empty());
    }
    #[tokio::test]
    async fn rejects_invalid_utf8_empty_and_oversized_outputs() {
        for output in [vec![0xff], vec![], vec![0; MAX_SECRET_BYTES + 1]] {
            let result = Runner::new(Ok(output)).store().resolve(&reference(), &imap(), &anytime()).await;
            assert_eq!(code(result), ErrorCode::AuthRequired);
        }
    }
    #[tokio::test]
    async fn does_not_fall_back_between_secret_sources() {
        let run = Runner::new(Err(ErrorCode::AuthRequired));
        let environment = EnvironmentSecretStore::of(&[("DISPATCH_WORK_PASSWORD", "env-value")]);
        let store = ReferenceSecretStore::new(Box::new(environment), Box::new(run.store()));
        assert_eq!(store.resolve(&work(), &imap(), &anytime()).await.unwrap().reveal(), "env-value");
        assert!(run.requests.borrow().is_empty());
        assert_eq!(code(store.resolve(&reference(), &imap(), &anytime()).await), ErrorCode::AuthRequired);
    }
}

mod credential_destinations {
    use super::*;

    #[tokio::test]
    async fn names_the_server_in_every_read_and_compares_hosts_without_case_or_a_trailing_dot() {
        let run = Runner::new(Ok(b"value".into()));
        let store = run.store();
        let shouted = Destination { host: "IMAP.Example.com.".into(), ..imap() };
        store.resolve(&reference(), &shouted, &anytime()).await.unwrap();
        store.resolve(&reference(), &Destination::gmail(), &anytime()).await.unwrap();
        let smtp = Destination { protocol: Protocol::Smtp, host: "2001:DB8::1".into(), port: 587 };
        store.bind(&reference(), &[imap(), smtp], &anytime()).await.unwrap();
        let expected = |operation: &str, to: &str| json!({ "operation": operation, "service": "dispatch.v2", "account": "work", "destinations": to });
        assert_eq!(
            *run.requests.borrow(),
            [
                expected("get", "imap:imap.example.com:993"),
                expected("get", "gmail:oauth2.googleapis.com:443"),
                expected("bind", "imap:imap.example.com:993 smtp:2001:db8::1:587"),
            ]
        );
    }
    #[tokio::test]
    async fn rejects_a_destination_that_could_name_more_than_one_server() {
        let run = Runner::new(Ok(b"value".into()));
        for (host, port) in [("", 993), ("a b", 993), ("a\nb", 993), ("a smtp:b:1", 993), ("imap.example.com", 0)] {
            let destination = Destination { host: host.into(), port, ..imap() };
            let result = run.store().resolve(&reference(), &destination, &anytime()).await;
            assert_eq!(code(result), ErrorCode::InvalidConfig);
        }
        assert!(run.requests.borrow().is_empty());
    }
    #[tokio::test]
    async fn never_reads_a_variable_or_item_that_is_not_set_aside_for_dispatch() {
        let run = Runner::new(Ok(b"value".into()));
        let environment = || EnvironmentSecretStore::new(|_| panic!("unexpected lookup"));
        let store = ReferenceSecretStore::new(Box::new(environment()), Box::new(run.store()));
        for other in [env_ref("GITHUB_TOKEN"), env_ref("dispatch_x"), item("login"), item("dispatch.v2.other")] {
            assert_eq!(code(store.resolve(&other, &imap(), &anytime()).await), ErrorCode::AuthRequired);
        }
        let direct = environment().resolve(&env_ref("GITHUB_TOKEN"), &imap(), &anytime()).await;
        assert_eq!(code(direct), ErrorCode::AuthRequired);
        assert_eq!(code(run.store().release(&item("login"), &anytime()).await), ErrorCode::AuthRequired);
        assert!(run.requests.borrow().is_empty());
    }
}

mod private_helper_process {
    // Executable fixtures exercise the real pipes, timeout, and process cleanup.
    use super::*;

    fn request(operation: &'static str, value: Option<&str>) -> KeychainRequest {
        KeychainRequest {
            operation,
            service: "test".into(),
            account: "work".into(),
            value: value.map(|value| Zeroizing::new(value.into())),
            destinations: None,
        }
    }
    fn helper(root: &Path, script: &str) -> HelperRunner {
        let path = root.join(random_uuid());
        // Written by another process: a write descriptor inherited by a concurrent test's child blocks execution.
        let mut writer = Command::new("/bin/sh")
            .args(["-c", "cat > \"$0\" && chmod 700 \"$0\""])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut writer.stdin.take().unwrap(), script.as_bytes()).unwrap();
        assert!(writer.wait().unwrap().success());
        HelperRunner::new(path)
    }

    #[tokio::test]
    async fn passes_secret_values_over_stdin_with_empty_environment_and_no_arguments() {
        let root = tempfile::tempdir().unwrap();
        let script = "#!/usr/bin/python3 -I\nimport json, os, sys\nr = json.load(sys.stdin)\n\
            if len(sys.argv) != 1 or os.environ.get('HOME') or os.environ.get('PATH'): sys.exit(3)\n\
            sys.stdout.buffer.write(r['value'].encode())\n";
        let value = "spaces 日本\n";
        let runner = helper(root.path(), script);
        let context = SecretContext { timeout_ms: Some(20000), ..anytime() };
        let output = runner.run(request("create", Some(value)), &context).await.unwrap();
        assert_eq!(output.as_slice(), value.as_bytes());
    }
    #[tokio::test]
    async fn bounds_output_times_out_cancels_and_redacts_process_failures() {
        let root = tempfile::tempdir().unwrap();
        let get = || request("get", None);
        let missing = HelperRunner::new(root.path().join("missing"));
        assert_eq!(code(missing.run(get(), &anytime()).await), ErrorCode::AuthRequired);
        let failing = helper(root.path(), "#!/bin/sh\necho private >&2\nexit 1\n");
        assert_eq!(code(failing.run(get(), &anytime()).await), ErrorCode::AuthRequired);
        let endless = helper(root.path(), "#!/bin/sh\nexec /usr/bin/yes\n");
        assert_eq!(code(endless.run(get(), &anytime()).await), ErrorCode::AuthRequired);
        let stalled = helper(root.path(), "#!/bin/sh\nexec /bin/sleep 30\n");
        let started = Instant::now();
        let brief = SecretContext { timeout_ms: Some(50), ..anytime() };
        assert_eq!(code(stalled.run(get(), &brief).await), ErrorCode::Timeout);
        let cancel = CancellationToken::new();
        let context = SecretContext { cancel: cancel.clone(), ..anytime() };
        let (result, ()) = tokio::join!(stalled.run(get(), &context), async { cancel.cancel() });
        assert_eq!(code(result), ErrorCode::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
