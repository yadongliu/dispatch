//! Moves and read status over IMAP. The original project covers these only through its live checks.

mod support;

use dispatch::accounts::model::{Account, RetrievalProfile};
use dispatch::config::files::Owner;
use dispatch::config::AccountConfigRepository;
use dispatch::moves::journal::MoveJournal;
use dispatch::moves::{MoveAction, MoveService};
use dispatch::operation::CancellationToken;
use dispatch::retrieval::identifiers::{decode_message_reference, encode_message_reference};
use dispatch::retrieval::ReadStatusService;
use serde_json::{json, Value};
use support::imap::*;
use support::*;
use tempfile::TempDir;

const FOLDERS: &str = "* LIST () \"/\" INBOX\r\n* LIST (\\Archive) \"/\" Archive\r\n* LIST (\\Trash) \"/\" Trash\r\n";

struct Fixture {
    mailbox: Mailbox,
    repository: AccountConfigRepository,
    _root: TempDir,
}
fn permitted(mailbox: &Mailbox, moves: bool, read_status: bool) -> Account {
    let mut account = account_on(mailbox.server.port, true, "work");
    let Some(RetrievalProfile::Imap(profile)) = &mut account.retrieval else { unreachable!() };
    (profile.allow_moves, profile.allow_read_status) = (Some(moves), Some(read_status));
    account
}
fn fixture_with(moves: bool, read_status: bool, change: impl FnOnce(&mut State)) -> Fixture {
    let mailbox = Mailbox::with([row(12), row(8).flags(&["\\Seen"])], |state| {
        state.capabilities = "IMAP4rev1 AUTH=PLAIN MOVE UIDPLUS";
        state.list = Some(FOLDERS.into());
        state.moved = "* OK [COPYUID 77 12 40] moved\r\n* 2 EXPUNGE\r\n";
        change(state);
    });
    let (root, repository) = repository(vec![permitted(&mailbox, moves, read_status)]);
    Fixture { mailbox, repository, _root: root }
}
fn fixture(change: impl FnOnce(&mut State)) -> Fixture {
    fixture_with(true, true, change)
}
fn id(uid: u64) -> String {
    encode_message_reference("work", "INBOX", 99, uid).unwrap()
}
impl Fixture {
    async fn request(&self, input: Value, action: MoveAction) -> Value {
        let service = MoveService::with(self.repository.clone(), options());
        service.move_message(&input, action, &CancellationToken::new()).await
    }
    async fn archive(&self, request: &str) -> Value {
        self.request(json!({ "account": "work", "id": id(12), "requestId": request }), MoveAction::Archive).await
    }
    async fn mark(&self, uid: u64, read: bool) -> Value {
        let service = ReadStatusService::with(self.repository.clone(), options());
        service.set(&json!({ "account": "work", "id": id(uid) }), read, &CancellationToken::new()).await
    }
    fn records(&self) -> usize {
        std::fs::read_dir(self.repository.root.join("moves")).map_or(0, |entries| entries.count())
    }
}
#[track_caller]
fn assert_code(result: &Value, code: &str) {
    assert_eq!(result["error"]["code"], code, "{result}");
    assert!(!result.to_string().contains("synthetic-secret"));
}

#[tokio::test]
async fn moves_once_and_replays_the_receipt() {
    let f = fixture(|_| {});
    let first = f.archive("first").await;
    let destination = encode_message_reference("work", "Archive", 77, 40).unwrap();
    assert_eq!(
        first,
        json!({ "schemaVersion": 1, "ok": true, "data": { "account": "work", "id": id(12), "requestId": "first",
            "action": "archive", "folder": "Archive", "destinationId": destination },
            "meta": { "partial": false, "warnings": [] } })
    );
    assert_eq!(f.mailbox.sent("UID MOVE"), ["UID MOVE 12 Archive"]);
    assert_eq!(f.mailbox.sent("SELECT"), ["SELECT INBOX"]);
    f.mailbox.server.closed().await;
    f.mailbox.commands.clear();
    assert_eq!(f.archive("first").await, first);
    assert!(f.mailbox.commands.is_empty());
    let other = json!({ "account": "work", "id": id(12), "requestId": "first" });
    assert_code(&f.request(other, MoveAction::Trash).await, "REQUEST_ID_CONFLICT");
    // The message is gone, so a new request cannot find it.
    assert_code(&f.archive("second").await, "MESSAGE_NOT_FOUND");
    assert_eq!(f.records(), 2);
}
#[tokio::test]
async fn reports_an_unknown_destination_id_when_the_server_gives_no_uid_mapping() {
    let f = fixture(|state| state.moved = "* 2 EXPUNGE\r\n");
    assert_contains(
        &f.archive("first").await,
        json!({ "ok": true, "data": { "folder": "Archive", "destinationId": null } }),
    );
    let f = fixture(|state| (state.moved, state.move_done) = ("", "[COPYUID 77 12 41] moved"));
    let moved = f.archive("first").await;
    assert_eq!(decode_message_reference(moved["data"]["destinationId"].as_str().unwrap(), "work").unwrap().uid, 41);
}
#[tokio::test]
async fn needs_one_selectable_destination_and_native_move() {
    for (list, code) in [
        ("* LIST () \"/\" INBOX\r\n", "MAILBOX_NOT_FOUND"),
        ("* LIST (\\Archive \\Noselect) \"/\" Archive\r\n", "MAILBOX_NOT_FOUND"),
        ("* LIST (\\Archive) \"/\" One\r\n* LIST (\\ARCHIVE) \"/\" Two\r\n", "DESTINATION_AMBIGUOUS"),
    ] {
        let f = fixture(|state| state.list = Some(list.into()));
        assert_code(&f.archive("first").await, code);
        assert_eq!((f.mailbox.sent("UID").len(), f.records()), (0, 0));
    }
    let f = fixture(|state| state.capabilities = "IMAP4rev1 AUTH=PLAIN");
    assert_code(&f.archive("first").await, "MOVE_UNSUPPORTED");
}
#[tokio::test]
async fn returns_the_current_id_when_the_message_is_already_there() {
    let f = fixture(|state| state.list = Some("* LIST (\\Archive) \"/\" INBOX\r\n".into()));
    assert_contains(
        &f.archive("first").await,
        json!({ "ok": true, "data": { "folder": "INBOX", "destinationId": id(12) } }),
    );
    assert!(f.mailbox.sent("UID MOVE").is_empty());
}
#[tokio::test]
async fn checks_the_source_before_claiming() {
    type Change = fn(&mut State);
    let cases: [(Change, &str); 4] = [
        (|state| state.uid_validity = 100, "STALE_REFERENCE"),
        (|state| state.rows.clear(), "MESSAGE_NOT_FOUND"),
        (|state| state.select_done = "[READ-ONLY] opened", "CAPABILITY_DISABLED"),
        (|state| state.reject = Some("SELECT"), "MAILBOX_NOT_FOUND"),
    ];
    for (change, code) in cases {
        let f = fixture(change);
        assert_code(&f.archive("first").await, code);
        assert_eq!((f.mailbox.sent("UID MOVE").len(), f.records()), (0, 0));
    }
}
#[tokio::test]
async fn never_repeats_a_move_whose_outcome_is_unknown() {
    type Change = fn(&mut State);
    let cases: [Change; 2] = [|state| state.reject = Some("UID MOVE"), |state| state.disconnect = Some("UID MOVE")];
    for change in cases {
        let f = fixture(change);
        assert_code(&f.archive("first").await, "MOVE_UNKNOWN");
        f.mailbox.change(|state| (state.reject, state.disconnect) = (None, None));
        assert_code(&f.archive("first").await, "MOVE_UNKNOWN");
        assert_eq!(f.mailbox.sent("UID MOVE").len(), 1);
    }
}
#[tokio::test]
async fn cancelling_after_the_claim_leaves_the_outcome_unknown() {
    let f = fixture(|state| state.stall = Some("UID MOVE"));
    let cancel = CancellationToken::new();
    let service = MoveService::with(f.repository.clone(), options());
    let input = json!({ "account": "work", "id": id(12), "requestId": "first" });
    let stop = async {
        eventually(|| !f.mailbox.sent("UID MOVE").is_empty()).await;
        // The owner is still working, so nobody else may start the move or call it unknown.
        assert_code(&f.archive("first").await, "REQUEST_IN_PROGRESS");
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(service.move_message(&input, MoveAction::Archive, &cancel), stop);
    assert_code(&result, "MOVE_UNKNOWN");
    f.mailbox.server.closed().await;
}
#[tokio::test]
async fn returns_the_receipt_of_a_move_that_finished_during_the_checks() {
    let f = fixture(|state| state.stall = Some("SELECT"));
    let finish = async {
        eventually(|| !f.mailbox.sent("SELECT").is_empty()).await;
        let identity = json!({ "account": "work", "id": id(12), "requestId": "first", "action": "archive" });
        let journal = MoveJournal::new(&f.repository.root, identity.clone(), "work");
        assert!(journal.claim(&Owner::begin().id).unwrap());
        let mut receipt = identity;
        (receipt["folder"], receipt["destinationId"]) = ("Archive".into(), Value::Null);
        journal.complete(&receipt).unwrap();
    };
    let input = json!({ "account": "work", "id": id(12), "requestId": "first", "timeoutMs": 300 });
    let (result, ()) = tokio::join!(f.request(input, MoveAction::Archive), finish);
    assert_contains(&result, json!({ "ok": true, "data": { "folder": "Archive", "destinationId": null } }));
}
#[tokio::test]
async fn permissions_are_independent_and_checked_before_connecting() {
    let f = fixture_with(false, true, |_| {});
    assert_code(&f.archive("first").await, "CAPABILITY_DISABLED");
    assert!(f.mailbox.commands.is_empty());
    assert_eq!(f.mark(12, true).await["ok"], true);
    let f = fixture_with(true, false, |_| {});
    assert_code(&f.mark(12, true).await, "CAPABILITY_DISABLED");
    assert!(f.mailbox.commands.is_empty());
    for (input, code) in [
        (json!({ "account": "work", "id": id(12) }), "INVALID_ARGUMENT"),
        (json!({ "account": "other", "id": id(12), "requestId": "first" }), "INVALID_REFERENCE"),
        (json!({ "account": "work", "id": "bad", "requestId": "first" }), "INVALID_REFERENCE"),
    ] {
        assert_code(&f.request(input, MoveAction::Trash).await, code);
    }
    assert!(f.mailbox.commands.is_empty());
}
#[tokio::test]
async fn marks_read_and_unread_and_verifies_the_stored_flag() {
    let f = fixture(|_| {});
    let result = f.mark(12, true).await;
    assert_eq!(result["data"], json!({ "account": "work", "id": id(12), "read": true }));
    assert_eq!(f.mark(8, false).await["data"]["read"], false);
    assert_eq!(
        f.mailbox.sent("UID STORE"),
        ["UID STORE 12 +FLAGS.SILENT (\\Seen)", "UID STORE 8 -FLAGS.SILENT (\\Seen)"]
    );
    assert_code(&f.mark(500, true).await, "MESSAGE_NOT_FOUND");
}
#[tokio::test]
async fn read_status_fails_when_the_server_refuses_or_the_mailbox_changed() {
    type Change = fn(&mut State);
    let cases: [(Change, &str, usize); 4] = [
        (|state| state.uid_validity = 100, "STALE_REFERENCE", 0),
        (|state| state.select_done = "[READ-ONLY] opened", "CAPABILITY_DISABLED", 0),
        (|state| state.reject = Some("UID STORE"), "NETWORK_ERROR", 1),
        (|state| state.reject = Some("SELECT"), "MAILBOX_NOT_FOUND", 0),
    ];
    for (change, code, stores) in cases {
        let f = fixture(change);
        assert_code(&f.mark(12, true).await, code);
        assert_eq!(f.mailbox.sent("UID STORE").len(), stores);
    }
}
