//! Port of folders.test.ts, search.test.ts, imapBody.test.ts, and bodyParsing.test.ts.
//!
//! The original gateways were single-use objects with a `close` method. Here every request owns its
//! connection, so cancelling the request takes the place of closing the gateway.

mod support;

use async_trait::async_trait;
use dispatch::accounts::model::{Account, SecretRef};
use dispatch::config::{AccountConfig, AccountConfigRepository};
use dispatch::operation::{CancellationToken, Context};
use dispatch::retrieval::errors::{failure, ErrorCode, Result};
use dispatch::retrieval::gateway::{Budgets, GetRequest, RetrievalGateway};
use dispatch::retrieval::identifiers::*;
use dispatch::retrieval::imap_gateway::ImapGateway;
use dispatch::retrieval::imap_operation::ImapOptions;
use dispatch::retrieval::schemas::*;
use dispatch::retrieval::RetrievalService;
use dispatch::schema::{array, Schema};
use dispatch::secrets::*;
use serde_json::{json, Value};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use support::imap::*;
use support::*;
use tempfile::TempDir;

fn options() -> ImapOptions {
    let secrets = EnvironmentSecretStore::of(&[("DISPATCH_TEST_PASSWORD", "synthetic-secret")]);
    ImapOptions { secrets: Rc::new(secrets), trust: trusted() }
}
fn context() -> Context {
    within(4000)
}
fn full() -> Budgets {
    Budgets::default()
}
fn account_on(port: u16, secure: bool, id: &str) -> Account {
    Account::parse(&json!({ "id": id, "email": format!("{id}@example.com"), "capabilities": ["read"], "retrieval": {
        "backend": "imap", "imap": { "host": "127.0.0.1", "port": port, "secure": secure },
        "auth": { "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_TEST_PASSWORD" } } } }))
    .unwrap()
}
fn default_rows() -> [Row; 3] {
    [row(12), row(8), row(2)]
}

/// The calls under test, returning envelopes as the services do.
impl Mailbox {
    fn account(&self) -> Account {
        account_on(self.server.port, self.server.secure, "work")
    }
    fn gateway(&self) -> ImapGateway {
        ImapGateway::new(&self.account(), options()).unwrap()
    }
    async fn folders_with(&self, context: &Context, budgets: Budgets) -> Value {
        self.gateway().list_folders(context, &budgets).await.unwrap_or_else(failure)
    }
    async fn folders(&self) -> Value {
        self.folders_with(&context(), full()).await
    }
    async fn search_with(&self, input: Value, context: &Context, budgets: Budgets) -> Value {
        let mut request = json!({ "account": "work" });
        request.as_object_mut().unwrap().extend(input.as_object().unwrap().clone());
        let run = async { self.gateway().search(&resolve_search_request(&request)?, context, &budgets).await };
        run.await.unwrap_or_else(failure)
    }
    async fn search(&self, input: Value) -> Value {
        self.search_with(input, &context(), full()).await
    }
    async fn page(&self, input: Value) -> Value {
        data(&self.search(input).await, &SEARCH_PAGE)
    }
    fn id(&self) -> String {
        let state = self.state.lock().unwrap();
        encode_message_reference("work", &state.folder, 99, state.rows.first().map_or(12, |row| row.uid).into())
            .unwrap()
    }
    async fn get_with(&self, input: Value, context: &Context, budgets: Budgets) -> Value {
        let mut request = json!({ "account": "work", "id": self.id() });
        request.as_object_mut().unwrap().extend(input.as_object().unwrap().clone());
        let run = async { self.gateway().get(&GetRequest::parse(&request)?, context, &budgets).await };
        run.await.unwrap_or_else(failure)
    }
    async fn get(&self, input: Value) -> Value {
        self.get_with(input, &context(), full()).await
    }
    async fn message(&self, input: Value) -> Value {
        data(&self.get(input).await, &MESSAGE)
    }
}
#[track_caller]
fn data(result: &Value, schema: &Schema) -> Value {
    assert!(is_ok(result), "{result}");
    assert!(mailbox_result_schema(schema.clone()).accepts(result), "{result}");
    result["data"].clone()
}
#[track_caller]
fn assert_code(result: &Value, code: &str) {
    assert_eq!(result["error"]["code"], code, "{result}");
    assert_eq!(result["ok"], false);
    assert!(!result.to_string().contains("synthetic-secret"));
}
fn uid(id: &Value) -> u32 {
    decode_message_reference(id.as_str().unwrap(), "work").unwrap().uid
}
fn uids(page: &Value) -> Vec<u32> {
    page["messages"].as_array().unwrap().iter().map(|message| uid(&message["id"])).collect()
}
fn cursor(page: &Value) -> SearchCursor {
    decode_search_cursor(page["nextCursor"].as_str().unwrap(), "work").unwrap()
}
/// Only commands that read. Anything else could change the mailbox.
fn assert_read_only(mailbox: &Mailbox) {
    let allowed =
        ["CAPABILITY", "AUTHENTICATE", "NAMESPACE", "ID", "LIST", "STARTTLS", "EXAMINE", "UID SEARCH", "UID FETCH"];
    for command in mailbox.commands.all() {
        assert!(allowed.iter().any(|verb| command.starts_with(verb)), "{command}");
    }
}
fn repository(accounts: Vec<Account>) -> (TempDir, AccountConfigRepository) {
    let root = tempfile::tempdir().unwrap();
    let repository = AccountConfigRepository::new(&root.path().join("config")).unwrap();
    std::fs::create_dir(&repository.root).unwrap();
    std::fs::write(&repository.path, Value::from(AccountConfig::new(accounts)).to_string()).unwrap();
    (root, repository)
}
fn service(repository: &AccountConfigRepository) -> RetrievalService {
    RetrievalService::with(repository.clone(), Box::new(|account| Ok(Box::new(ImapGateway::new(account, options())?))))
}
fn unused_service(repository: &AccountConfigRepository) -> RetrievalService {
    RetrievalService::with(repository.clone(), Box::new(|_| panic!("unexpected gateway")))
}
fn send_only() -> Account {
    Account::parse(&json!({ "id": "send", "email": "send@example.com", "capabilities": ["send"], "submission": {
        "backend": "smtp", "smtp": { "host": "example.com", "port": 465, "secure": true }, "allowedFrom": ["send@example.com"],
        "auth": { "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_TEST_PASSWORD" } } } }))
    .unwrap()
}
fn renamed(account: Account, id: &str) -> Account {
    Account { id: id.into(), email: format!("{id}@example.com"), ..account }
}
fn go() -> CancellationToken {
    CancellationToken::new()
}

mod imap_folder_gateway {
    use super::*;

    fn listing(list: &str) -> Mailbox {
        Mailbox::with([], |state| state.list = Some(list.into()))
    }

    #[tokio::test]
    async fn lists_over_validated_tls_and_closes_without_mailbox_mutations() {
        for secure in [true, false] {
            let f = Mailbox::start(secure, [], |_| {});
            let result = f.folders().await;
            assert_eq!(
                result,
                json!({ "schemaVersion": 1, "ok": true,
                    "data": [{ "path": "INBOX", "name": "INBOX", "delimiter": "/", "attributes": ["\\HasNoChildren"] }],
                    "meta": { "partial": false, "warnings": [], "contentTrust": "untrusted-mailbox" } })
            );
            assert!(mailbox_result_schema(array(FOLDER.clone())).accepts(&result));
            assert_eq!(f.users.all(), ["work@example.com"]);
            let allowed = ["CAPABILITY", "AUTHENTICATE PLAIN", "NAMESPACE", "LIST \"\" \"*\"", "STARTTLS"];
            assert!(
                f.commands.all().iter().all(|command| allowed.contains(&command.as_str())),
                "{:?}",
                f.commands.all()
            );
            assert_eq!(f.sent("LIST"), ["LIST \"\" \"*\""]);
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn preserves_nested_names_literals_unicode_leading_delimiters_attributes_and_nil_delimiters() {
        let name = "Projects/&ZeVnLIqe-";
        let f = listing(&format!(
            "* LIST (\\Noselect \\HasChildren) \"/\" \"Projects\"\r\n* LIST (\\HasNoChildren) \"/\" {{{}}}\r\n{name}\r\n\
             * LIST () \"/\" \"Shared/Team space\"\r\n* LIST () \"/\" \"Projects/\\\"quoted\\\"\"\r\n\
             * LIST () NIL \"Flat/Name\"\r\n* LIST () \"/\" \"/Absolute\"\r\n",
            name.len()
        ));
        let folders = data(&f.folders().await, &array(FOLDER.clone()));
        let paths: Vec<_> = folders.as_array().unwrap().iter().map(|folder| folder["path"].as_str().unwrap()).collect();
        assert_eq!(
            paths,
            ["Projects", "Projects/日本語", "Shared/Team space", "Projects/\"quoted\"", "Flat/Name", "/Absolute"]
        );
        assert_eq!(folders[0]["attributes"], json!(["\\Noselect", "\\HasChildren"]));
        assert_eq!(folders[1]["name"], "日本語");
        assert_contains(&folders[4], json!({ "name": "Flat/Name", "delimiter": null }));
        assert_eq!(f.sent("LIST").len(), 1);
    }
    #[tokio::test]
    async fn returns_an_explicit_empty_result_when_no_folders_are_listed() {
        let result = listing("").folders().await;
        assert_contains(&result, json!({ "ok": true, "data": [], "meta": { "partial": false, "warnings": [] } }));
    }
    #[tokio::test]
    async fn redacts_auth_rejection_and_never_retries_credentials() {
        let f = Mailbox::with([], |state| state.reject_auth = true);
        let result = f.folders().await;
        assert_code(&result, "AUTH_FAILED");
        assert_eq!(result["error"]["retryable"], false);
        assert_eq!(f.users.len(), 1);
        assert!(f.sent("LIST").is_empty());
        f.server.closed().await;
    }
    #[tokio::test]
    async fn rejects_untrusted_certificates_before_credentials() {
        for secure in [true, false] {
            let f = Mailbox::start(secure, [], |_| {});
            let untrusting = ImapOptions { trust: Default::default(), ..options() };
            let gateway = ImapGateway::new(&f.account(), untrusting).unwrap();
            assert_eq!(gateway.list_folders(&context(), &full()).await, Err(ErrorCode::NetworkError));
            assert!(f.users.is_empty());
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn requires_starttls_with_no_plaintext_fallback() {
        let f = Mailbox::start(false, [], |state| state.capabilities = "IMAP4rev1 AUTH=PLAIN");
        assert_code(&f.folders().await, "NETWORK_ERROR");
        assert!(f.users.is_empty());
    }
    #[tokio::test]
    async fn refuses_text_injected_before_the_tls_handshake() {
        let log = Log::default();
        let seen = log.clone();
        let server = Server::start(false, move |conn| {
            conn.send("* OK [CAPABILITY IMAP4rev1 STARTTLS AUTH=PLAIN] fixture\r\n");
            conn.line();
            conn.send("1 OK upgrade\r\n* CAPABILITY IMAP4rev1 AUTH=LOGIN\r\n");
            if let Some(more) = conn.line() {
                seen.push(more);
            }
        });
        let gateway = ImapGateway::new(&account_on(server.port, false, "work"), options()).unwrap();
        assert_eq!(gateway.list_folders(&context(), &full()).await, Err(ErrorCode::NetworkError));
        server.closed().await;
        assert!(log.is_empty());
    }
    #[tokio::test]
    async fn fails_a_rejected_or_interrupted_listing_without_partial_data() {
        for disconnect in [false, true] {
            let f = Mailbox::with([], |state| {
                if disconnect {
                    state.disconnect = Some("LIST");
                } else {
                    state.reject = Some("LIST");
                }
            });
            let result = f.folders().await;
            assert_code(&result, "NETWORK_ERROR");
            assert_eq!(result["error"]["retryable"], true);
            assert_eq!(result.get("data"), None);
        }
    }
    #[tokio::test]
    async fn enforces_result_count_transfer_and_parser_limits() {
        let long = format!("* OK {}\r\n", "x".repeat(70000));
        let many = "* LIST () \"/\" A\r\n".repeat(100);
        for (budgets, list) in [
            (Budgets { result_bytes: 1, ..full() }, ""),
            (Budgets { scanned_candidates: 1, ..full() }, "* LIST () \"/\" A\r\n* LIST () \"/\" B\r\n"),
            (Budgets { transfer_bytes: 256, ..full() }, &many),
            (full(), "* LIST () \"/\" {9999999}\r\n"),
            (full(), &long),
        ] {
            let f = listing(list);
            assert_code(&f.folders_with(&context(), budgets).await, "BUDGET_EXCEEDED");
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn times_out_and_closes_during_the_greeting_and_the_listing() {
        for stall in ["greeting", "LIST"] {
            let f = Mailbox::with([], |state| state.stall = Some(stall));
            assert_code(&f.folders_with(&within(200), full()).await, "TIMEOUT");
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn cancels_an_active_listing() {
        let f = Mailbox::with([], |state| state.stall = Some("LIST"));
        let context = context();
        let cancel = async {
            eventually(|| !f.sent("LIST").is_empty()).await;
            context.cancel.cancel();
        };
        let (result, ()) = tokio::join!(f.folders_with(&context, full()), cancel);
        assert_code(&result, "CANCELLED");
        f.server.closed().await;
    }
    #[tokio::test]
    async fn concurrent_requests_on_one_gateway_do_not_interrupt_each_other() {
        let f = Mailbox::with([], |state| state.stall = Some("LIST"));
        let (gateway, first, budgets) = (f.gateway(), context(), full());
        let second = async {
            eventually(|| f.sent("LIST").len() == 1).await;
            f.change(|state| state.stall = None);
            let result = gateway.list_folders(&context(), &full()).await;
            eventually(|| f.server.open() == 1).await;
            first.cancel.cancel();
            result
        };
        let (stalled, completed) = tokio::join!(gateway.list_folders(&first, &budgets), second);
        assert!(completed.is_ok());
        assert_eq!(stalled, Err(ErrorCode::Cancelled));
    }

    /// Counts reads, and can keep the caller waiting.
    struct Secrets(Rc<Cell<usize>>, bool);
    #[async_trait(?Send)]
    impl SecretStore for Secrets {
        async fn resolve(&self, _: &SecretRef, _: &Destination, _: &SecretContext) -> Result<SecretValue> {
            self.0.set(self.0.get() + 1);
            if self.1 {
                std::future::pending::<()>().await;
            }
            SecretValue::new("synthetic-secret")
        }
    }
    #[tokio::test]
    async fn validates_budgets_deadlines_and_cancellation_before_resolving_secrets_or_connecting() {
        let f = Mailbox::new([]);
        let reads = Rc::new(Cell::new(0));
        let secrets = ImapOptions { secrets: Rc::new(Secrets(reads.clone(), false)), trust: trusted() };
        let gateway = ImapGateway::new(&f.account(), secrets).unwrap();
        for budgets in
            [Budgets { transfer_bytes: 0, ..full() }, Budgets { result_bytes: limits::RESULT_BYTES + 1, ..full() }]
        {
            assert_eq!(gateway.list_folders(&context(), &budgets).await, Err(ErrorCode::InvalidArgument));
        }
        assert_eq!(gateway.list_folders(&within(121_000), &full()).await, Err(ErrorCode::InvalidArgument));
        let cancelled = context();
        cancelled.cancel.cancel();
        assert_eq!(gateway.list_folders(&cancelled, &full()).await, Err(ErrorCode::Cancelled));
        assert_eq!(gateway.list_folders(&within(0), &full()).await, Err(ErrorCode::Timeout));
        assert_eq!((reads.get(), f.server.accepted()), (0, 0));
    }
    #[tokio::test]
    async fn times_out_secret_resolution_without_opening_a_late_connection() {
        let f = Mailbox::new([]);
        let secrets = ImapOptions { secrets: Rc::new(Secrets(Rc::default(), true)), trust: trusted() };
        let gateway = ImapGateway::new(&f.account(), secrets).unwrap();
        assert_eq!(gateway.list_folders(&within(20), &full()).await, Err(ErrorCode::Timeout));
        tokio::task::yield_now().await;
        assert_eq!(f.server.accepted(), 0);
    }
    #[tokio::test]
    async fn returns_auth_required_without_opening_a_socket_when_the_referenced_secret_is_absent() {
        let f = Mailbox::new([]);
        let empty = ImapOptions { secrets: Rc::new(EnvironmentSecretStore::of(&[])), trust: trusted() };
        let gateway = ImapGateway::new(&f.account(), empty).unwrap();
        assert_eq!(gateway.list_folders(&context(), &full()).await, Err(ErrorCode::AuthRequired));
        assert_eq!(f.server.accepted(), 0);
    }
    #[tokio::test]
    async fn destroys_a_socket_stalled_in_the_tls_handshake() {
        let server = Server::start(false, |conn| conn.stall());
        let gateway = ImapGateway::new(&account_on(server.port, true, "work"), options()).unwrap();
        assert_eq!(gateway.list_folders(&within(200), &full()).await, Err(ErrorCode::Timeout));
        server.closed().await;
    }
}

mod folder_application_service {
    use super::*;

    #[tokio::test]
    async fn binds_separate_requests_to_their_accounts_without_changing_configuration() {
        let first = Mailbox::new([]);
        let second = Mailbox::with([], |state| state.list = Some("* LIST () \".\" \"Personal.Archive\"\r\n".into()));
        let (_root, repo) = repository(vec![first.account(), renamed(second.account(), "other")]);
        let bytes = std::fs::read(&repo.path).unwrap();
        let before = std::fs::metadata(&repo.path).unwrap().modified().unwrap();
        let service = service(&repo);
        let (go, work, other) = (go(), json!({ "account": "work" }), json!({ "account": "other" }));
        let results = tokio::join!(service.list_folders(&work, &go), service.list_folders(&other, &go));
        assert_contains(&results.0, json!({ "ok": true, "data": [{ "path": "INBOX" }] }));
        assert_contains(&results.1, json!({ "ok": true, "data": [{ "path": "Personal.Archive", "name": "Archive" }] }));
        assert_eq!(first.users.all(), ["work@example.com"]);
        assert_eq!(second.users.all(), ["other@example.com"]);
        assert_eq!(std::fs::read(&repo.path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&repo.path).unwrap().modified().unwrap(), before);
        assert_eq!(std::fs::read_dir(&repo.root).unwrap().count(), 1);
    }
    #[tokio::test]
    async fn rejects_invalid_missing_send_only_and_legacy_accounts_without_creating_a_gateway() {
        let (_root, repo) = repository(vec![send_only()]);
        let service = unused_service(&repo);
        for (account, code) in
            [("../work", "INVALID_ARGUMENT"), ("missing", "ACCOUNT_NOT_CONFIGURED"), ("send", "CAPABILITY_DISABLED")]
        {
            assert_code(&service.list_folders(&json!({ "account": account }), &go()).await, code);
        }
        std::fs::write(&repo.path, r#"{"version":"1.0.0"}"#).unwrap();
        assert_code(&service.list_folders(&json!({ "account": "send" }), &go()).await, "CONFIG_MIGRATION_REQUIRED");
    }
}

mod structured_imap_search {
    use super::*;

    #[tokio::test]
    async fn returns_descending_uids_complete_references_and_metadata_without_bodies_or_mutations() {
        let f = Mailbox::new([
            Row { sent: None, subject: None, ..row(2) },
            Row { attachments: true, ..row(12) },
            row(8).flags(&["\\Seen"]),
        ]);
        let page = f.page(json!({})).await;
        assert_eq!(uids(&page), [12, 8, 2]);
        assert_contains(&page, json!({ "hasMore": false, "nextCursor": null }));
        assert_contains(
            &page["messages"][0],
            json!({ "account": "work", "folder": "INBOX", "receivedAt": "2026-11-03T12:00:00.000Z",
                "from": [{ "address": "sender@example.com", "name": "Display Needle" }],
                "to": [{ "address": "target@example.com", "name": "Recipient" }],
                "replyTo": [{ "address": "reply@example.com", "name": null }],
                "messageId": "<message-12@example.com>", "inReplyTo": "<parent@example.com>",
                "references": ["<first@example.com>", "<second@example.com>"],
                "attachments": [{ "part": "2", "filename": "report.pdf", "contentType": "application/pdf", "size": 1234, "contentId": "<file@example.com>" }] }),
        );
        assert_contains(&page["messages"][2], json!({ "sentAt": null, "subject": null }));
        assert_eq!(page["messages"][0].get("preview"), None);
        assert_eq!(f.sent("EXAMINE ").len(), 1);
        let fetches = f.sent("UID FETCH");
        assert!(fetches
            .iter()
            .all(|fetch| fetch.contains("BODY.PEEK[HEADER.FIELDS (REFERENCES)]") && !fetch.contains("BODY.PEEK[]")));
        assert_read_only(&f);
        f.server.closed().await;
    }
    #[tokio::test]
    async fn keeps_the_initial_bound_across_arrivals_deletions_page_sizes_and_inherited_filters() {
        let f = Mailbox::new(default_rows());
        let first = f.page(json!({ "limit": 1, "query": { "subject": "REPORT" } })).await;
        assert_eq!(uids(&first), [12]);
        let found = cursor(&first);
        assert_eq!((found.initial_uid_upper_bound, found.last_scanned_uid, found.uid_validity), (12, 12, 99));
        assert_eq!(found.query["subject"], "report");
        f.change(|state| {
            state.rows.push(row(20));
            state.rows.retain(|row| row.uid != 8);
        });
        let second = f.page(json!({ "cursor": first["nextCursor"], "limit": 2 })).await;
        assert_eq!(uids(&second), [2]);
        assert_eq!(second["hasMore"], false);
    }
    #[tokio::test]
    async fn uses_bounded_windows_across_sparse_uid_space_and_advances_over_excluded_candidates() {
        let f = Mailbox::new([row(2005).subject("skip"), row(2003), row(2)]);
        let first = f.page(json!({ "query": { "subject": "report" }, "limit": 1 })).await;
        assert_eq!(uids(&first), [2003]);
        assert_eq!(cursor(&first).last_scanned_uid, 1006);
        assert_eq!(uids(&f.page(json!({ "cursor": first["nextCursor"] })).await), [2]);
        assert_eq!(f.sent("UID SEARCH"), ["UID SEARCH UID 1006:2005", "UID SEARCH UID 6:1005", "UID SEARCH UID 1:5"]);
    }
    #[tokio::test]
    async fn ands_address_only_and_decoded_subject_substring_filters() {
        let f = Mailbox::new([row(3).subject("=?UTF-8?B?UsOpc3Vtw6k=?="), row(2)]);
        let page = f.page(json!({ "query": { "from": "SENDER@", "to": "TARGET@", "subject": "RÉSUMÉ" } })).await;
        assert_eq!(uids(&page), [3]);
        for query in [json!({ "from": "needle" }), json!({ "to": "recipient" }), json!({ "subject": "missing" })] {
            assert_eq!(f.page(json!({ "query": query })).await["messages"], json!([]));
        }
    }
    #[tokio::test]
    async fn filters_exact_utc_receipt_instants_independent_of_sent_date() {
        let received = [
            (5, "02-Nov-2026 19:59:59 -0400"),
            (4, "02-Nov-2026 20:00:00 -0400"),
            (3, "04-Nov-2026 00:59:59 +0100"),
            (2, "04-Nov-2026 01:00:00 +0100"),
        ];
        let f = Mailbox::new(received.map(|(uid, received)| Row { received, ..row(uid) }));
        let page = f.page(json!({ "query": { "since": "2026-11-03", "before": "2026-11-04T01:00:00+01:00" } })).await;
        assert_eq!(uids(&page), [4, 3]);
    }
    #[tokio::test]
    async fn returns_empty_unread_and_empty_mailbox_pages_without_broadening_the_query() {
        let f = Mailbox::new([row(2).flags(&["\\Seen"])]);
        assert_eq!(f.page(json!({ "query": { "unread": true } })).await["messages"], json!([]));
        assert_eq!(f.sent("UID SEARCH"), ["UID SEARCH UID 1:2 UNSEEN"]);
        assert!(f.sent("UID FETCH").is_empty());
        assert_eq!(uids(&f.page(json!({ "query": { "unread": false } })).await), [2]);
        let empty = Mailbox::new([]);
        assert_eq!(empty.page(json!({})).await, json!({ "messages": [], "hasMore": false, "nextCursor": null }));
        assert!(empty.sent("UID SEARCH").is_empty());
    }
    #[tokio::test]
    async fn preserves_partial_failures_with_reference_warnings_and_advances_the_cursor_past_them() {
        let f = Mailbox::new([Row { missing: true, ..row(12) }, Row { malformed: true, ..row(10) }, row(8), row(2)]);
        let result = f.search(json!({ "limit": 1 })).await;
        let first = data(&result, &SEARCH_PAGE);
        assert_eq!(uids(&first), [8]);
        assert_contains(
            &result["meta"],
            json!({ "partial": true, "warnings": [{ "code": "MESSAGE_NOT_FOUND" }, { "code": "MESSAGE_PARSE_FAILED" }] }),
        );
        let warned: Vec<u32> =
            result["meta"]["warnings"].as_array().unwrap().iter().map(|warning| uid(&warning["id"])).collect();
        assert_eq!(warned, [12, 10]);
        assert_eq!(uids(&f.page(json!({ "cursor": first["nextCursor"] })).await), [2]);
    }
    #[tokio::test]
    async fn rejects_changed_uidvalidity_before_searching_or_fetching() {
        let f = Mailbox::new(default_rows());
        let first = f.page(json!({ "limit": 1 })).await;
        f.change(|state| state.uid_validity = 100);
        f.commands.clear();
        assert_code(&f.search(json!({ "cursor": first["nextCursor"] })).await, "STALE_REFERENCE");
        assert!(f.sent("UID").is_empty());
    }
    #[tokio::test]
    async fn selects_the_explicit_folder() {
        for (folder, wire) in
            [("Shared/Team", "Shared/Team"), ("/Absolute", "/Absolute"), ("Projects/日本語", "\"Projects/&ZeVnLIqe-\"")]
        {
            let f = Mailbox::with(default_rows(), |state| state.folder = folder.into());
            let page = f.page(json!({ "folder": folder })).await;
            for message in page["messages"].as_array().unwrap() {
                assert_eq!(decode_message_reference(message["id"].as_str().unwrap(), "work").unwrap().folder, folder);
            }
            assert_eq!(f.sent("EXAMINE"), [format!("EXAMINE {wire}")]);
        }
    }
    #[tokio::test]
    async fn fails_provider_refusal_and_disconnection_safely() {
        type Change = fn(&mut State);
        let cases: [(Change, &str); 4] = [
            (|state| state.reject = Some("UID SEARCH"), "UNSUPPORTED_QUERY"),
            (|state| state.reject = Some("UID FETCH"), "NETWORK_ERROR"),
            (|state| state.reject = Some("EXAMINE"), "MAILBOX_NOT_FOUND"),
            (|state| state.disconnect = Some("UID SEARCH"), "NETWORK_ERROR"),
        ];
        for (change, code) in cases {
            let f = Mailbox::with(default_rows(), change);
            assert_code(&f.search(json!({})).await, code);
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn enforces_resource_caps_before_returning_a_partial_page() {
        for budgets in [
            Budgets { result_bytes: 300, ..full() },
            Budgets { scanned_candidates: 1, ..full() },
            Budgets { transfer_bytes: 700, ..full() },
        ] {
            let f = Mailbox::new(default_rows());
            assert_code(&f.search_with(json!({}), &context(), budgets).await, "BUDGET_EXCEEDED");
            f.server.closed().await;
        }
        let literal = "* 1 FETCH (UID 12 BODY[HEADER.FIELDS (REFERENCES)] {9999999}\r\n";
        let f = Mailbox::with(default_rows(), |state| state.raw_fetch = Some(literal.into()));
        assert_code(&f.search(json!({})).await, "BUDGET_EXCEEDED");
        let f = Mailbox::with(default_rows(), |state| {
            state.raw_search = Some(format!("* SEARCH {}\r\n", "2 ".repeat(35000)))
        });
        assert_code(&f.search(json!({})).await, "BUDGET_EXCEEDED");
        f.server.closed().await;
    }
    #[tokio::test]
    async fn rejects_out_of_window_uids_rather_than_leaking_later_arrivals() {
        let f = Mailbox::with(default_rows(), |state| state.raw_search = Some("* SEARCH 1000\r\n".into()));
        assert_code(&f.search(json!({})).await, "NETWORK_ERROR");
    }
    /// The UIDs of each metadata request, highest first.
    fn metadata_sets(f: &Mailbox) -> Vec<Vec<u32>> {
        let sets = f.sent("UID FETCH").into_iter().map(|fetch| uid_set(fetch.split(' ').nth(2).unwrap()));
        sets.map(|set| set.into_iter().rev().collect()).collect()
    }
    #[tokio::test]
    async fn fetches_metadata_in_batches_no_larger_than_the_open_page_slots() {
        let f =
            Mailbox::new((0..10).map(|index| row(index + 1).subject(if index % 3 == 0 { "skip" } else { "A report" })));
        let first = f.page(json!({ "limit": 4, "query": { "subject": "report" } })).await;
        assert_eq!(uids(&first), [9, 8, 6, 5]);
        // Two of four match, leaving two slots: the second batch reads only two more candidates.
        assert_eq!(metadata_sets(&f), [vec![10, 9, 8, 7], vec![6, 5]]);
        assert_eq!(cursor(&first).last_scanned_uid, 5);
        f.commands.clear();
        let second = f.page(json!({ "cursor": first["nextCursor"] })).await;
        assert_eq!(uids(&second), [3, 2]);
        assert_eq!(second["hasMore"], false);
        assert_eq!(metadata_sets(&f), [vec![4, 3, 2, 1]]);
    }
    #[tokio::test]
    async fn caps_a_batch_by_the_remaining_candidate_budget() {
        let f = Mailbox::new(default_rows());
        let budgets = Budgets { scanned_candidates: 2, ..full() };
        assert_code(&f.search_with(json!({}), &context(), budgets).await, "BUDGET_EXCEEDED");
        assert_eq!(metadata_sets(&f), [vec![12, 8]]);
    }
    #[tokio::test]
    async fn matches_batched_rows_by_uid_ignoring_unsolicited_rows_and_merging_split_ones() {
        // Out of order, an unsolicited flag update, an unrequested UID, a split row for 12, and no row for 8.
        let raw = metadata_response(&row(2), 1)
            + "* 7 FETCH (FLAGS (\\Seen))\r\n"
            + &metadata_response(&row(99).subject("unrequested"), 4)
            + &metadata_response(&row(12), 3)
            + "* 3 FETCH (UID 12 FLAGS (\\Seen))\r\n";
        let f = Mailbox::with(default_rows(), |state| state.raw_fetch = Some(raw));
        let result = f.search(json!({})).await;
        let page = data(&result, &SEARCH_PAGE);
        assert_eq!(uids(&page), [12, 2]);
        assert_eq!(page["messages"][0]["flags"], json!(["\\Seen"]));
        let missing = encode_message_reference("work", "INBOX", 99, 8).unwrap();
        assert_contains(
            &result["meta"],
            json!({ "partial": true, "warnings": [{ "id": missing, "code": "MESSAGE_NOT_FOUND" }] }),
        );
        assert_eq!(uids(&f.page(json!({ "query": { "unread": true } })).await), [2]);
    }
    #[tokio::test]
    async fn rechecks_flags_that_change_between_search_and_fetch() {
        let f = Mailbox::with([row(2).flags(&["\\Seen"])], |state| state.raw_search = Some("* SEARCH 2\r\n".into()));
        assert_eq!(f.page(json!({ "query": { "unread": true } })).await["messages"], json!([]));
    }
    #[tokio::test]
    async fn handles_the_largest_uid_and_permits_an_empty_final_continuation() {
        let f = Mailbox::new([row(u32::MAX)]);
        let first = f.page(json!({ "limit": 1 })).await;
        assert_eq!(uids(&first), [u32::MAX]);
        let next = cursor(&first);
        assert_eq!(next.initial_uid_upper_bound, u32::MAX);
        let last = encode_search_cursor(&SearchCursor { last_scanned_uid: 2, ..next }).unwrap();
        assert_eq!(
            f.page(json!({ "cursor": last })).await,
            json!({ "messages": [], "hasMore": false, "nextCursor": null })
        );
    }
    #[tokio::test]
    async fn rejects_cross_account_pre_cancelled_and_invalid_budget_operations_before_connecting() {
        let f = Mailbox::new(default_rows());
        assert_code(&f.search(json!({ "account": "other" })).await, "INVALID_ARGUMENT");
        let cancelled = context();
        cancelled.cancel.cancel();
        assert_code(&f.search_with(json!({}), &cancelled, full()).await, "CANCELLED");
        let none = Budgets { scanned_candidates: 0, ..full() };
        assert_code(&f.search_with(json!({}), &context(), none).await, "INVALID_ARGUMENT");
        assert!(f.commands.is_empty());
    }
    #[tokio::test]
    async fn times_out_and_tears_down_during_search_and_fetch() {
        for stall in ["UID SEARCH", "UID FETCH"] {
            let f = Mailbox::with(default_rows(), |state| state.stall = Some(stall));
            assert_code(&f.search_with(json!({}), &within(200), full()).await, "TIMEOUT");
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn cancels_during_fetch() {
        let f = Mailbox::with(default_rows(), |state| state.stall = Some("UID FETCH"));
        let context = context();
        let cancel = async {
            eventually(|| !f.sent("UID FETCH").is_empty()).await;
            context.cancel.cancel();
        };
        let (result, ()) = tokio::join!(f.search_with(json!({}), &context, full()), cancel);
        assert_code(&result, "CANCELLED");
        f.server.closed().await;
    }
}

mod search_service {
    use super::*;

    #[tokio::test]
    async fn validates_requests_cursor_conflicts_and_preview_limits_before_connecting() {
        let (_root, repo) = repository(vec![]);
        let service = unused_service(&repo);
        let query = json!({ "subject": "report" }).as_object().unwrap().clone();
        let cursor = SearchCursor {
            account: "work".into(),
            folder: "Archive".into(),
            uid_validity: 99,
            initial_uid_upper_bound: 12,
            last_scanned_uid: 8,
            query,
        };
        let cursor = encode_search_cursor(&cursor).unwrap();
        for (input, code) in [
            (json!({ "account": "work", "limit": 101 }), "INVALID_ARGUMENT"),
            (
                json!({ "account": "work", "query": { "since": "2026-11-04", "before": "2026-11-03" } }),
                "INVALID_ARGUMENT",
            ),
            (json!({ "account": "work", "cursor": cursor, "folder": "INBOX" }), "INVALID_CURSOR"),
            (json!({ "account": "other", "cursor": cursor }), "INVALID_CURSOR"),
            (json!({ "account": "work", "cursor": cursor, "query": { "subject": "different" } }), "INVALID_CURSOR"),
            (json!({ "account": "work", "previewBytes": 2049 }), "INVALID_ARGUMENT"),
            (json!({ "account": "work" }), "ACCOUNT_NOT_CONFIGURED"),
        ] {
            assert_code(&service.search(&input, &go()).await, code);
        }
    }
    #[tokio::test]
    async fn binds_isolated_operations_to_explicit_accounts_and_preserves_config() {
        let (first, second) = (Mailbox::new(default_rows()), Mailbox::new([row(55)]));
        let (_root, repo) = repository(vec![first.account(), renamed(second.account(), "other")]);
        let before = std::fs::read(&repo.path).unwrap();
        let service = service(&repo);
        let (go, work, other) = (go(), json!({ "account": "work" }), json!({ "account": "other" }));
        let (a, b) = tokio::join!(service.search(&work, &go), service.search(&other, &go));
        assert_eq!(uids(&data(&a, &SEARCH_PAGE)), [12, 8, 2]);
        let found = data(&b, &SEARCH_PAGE);
        assert_eq!(decode_message_reference(found["messages"][0]["id"].as_str().unwrap(), "other").unwrap().uid, 55);
        assert_eq!(first.users.all(), ["work@example.com"]);
        assert_eq!(second.users.all(), ["other@example.com"]);
        assert_eq!(std::fs::read(&repo.path).unwrap(), before);
    }
    #[tokio::test]
    async fn rejects_send_only_and_legacy_configuration_before_constructing_a_gateway() {
        let (_root, repo) = repository(vec![send_only()]);
        let service = unused_service(&repo);
        assert_code(&service.search(&json!({ "account": "send" }), &go()).await, "CAPABILITY_DISABLED");
        std::fs::write(&repo.path, r#"{"version":"1.0.0"}"#).unwrap();
        assert_code(&service.search(&json!({ "account": "send" }), &go()).await, "CONFIG_MIGRATION_REQUIRED");
    }
    #[tokio::test]
    async fn forwards_preview_limits() {
        let f = Mailbox::new(default_rows());
        let (_root, repo) = repository(vec![f.account()]);
        let result = service(&repo).search(&json!({ "account": "work", "previewBytes": 3 }), &go()).await;
        let page = data(&result, &SEARCH_PAGE);
        assert_eq!(page["messages"][0]["preview"], json!({ "text": "Hel", "bytes": 3, "truncated": true }));
    }
}

mod bounded_message_retrieval_and_previews {
    use super::*;

    fn text(kind: &str, encoding: &str, charset: &str) -> String {
        format!(r#"("TEXT" "{kind}" ("CHARSET" "{charset}") NIL NIL "{encoding}" 999999 1)"#)
    }
    fn plain() -> String {
        text("PLAIN", "8BIT", "UTF-8")
    }
    fn html() -> String {
        text("HTML", "8BIT", "UTF-8")
    }
    fn encode(content: &str, encoding: &str) -> Vec<u8> {
        match encoding {
            "BASE64" => base64::Engine::encode(&base64::engine::general_purpose::STANDARD, content).into_bytes(),
            "QUOTED-PRINTABLE" => content.bytes().flat_map(|byte| format!("={byte:02x}").into_bytes()).collect(),
            _ => content.as_bytes().to_vec(),
        }
    }

    #[tokio::test]
    async fn gets_the_referenced_folder_preserves_headers_and_flags_and_defaults_to_text() {
        let f = Mailbox::with([row(12).flags(&["\\Seen"])], |state| state.folder = "Shared/Team".into());
        let result = f.message(json!({})).await;
        let body =
            json!({ "format": "text", "sourcePart": "1", "content": "Hello body", "bytes": 10, "truncated": false });
        assert_eq!(result["body"], body);
        assert_contains(
            &result["message"],
            json!({ "id": f.id(), "folder": "Shared/Team", "flags": ["\\Seen"], "inReplyTo": "<parent@example.com>",
                "references": ["<first@example.com>", "<second@example.com>"] }),
        );
        assert_eq!(f.sent("EXAMINE"), ["EXAMINE Shared/Team"]);
        let fetches = f.sent("UID FETCH");
        assert!(fetches[0].contains("BODYSTRUCTURE"));
        assert!(fetches[1].contains("BODY.PEEK[1]<0.16384>"));
        assert_read_only(&f);
        f.server.closed().await;
    }
    #[tokio::test]
    async fn body_none_fetches_only_metadata_and_html_does_not_synthesize_a_missing_part() {
        let f = Mailbox::new(default_rows());
        assert_eq!(f.message(json!({ "body": "none" })).await["body"], Value::Null);
        assert_eq!(f.message(json!({ "body": "html" })).await["body"], Value::Null);
        assert!(f.body_reads().is_empty());
    }
    #[tokio::test]
    async fn uses_the_preferred_alternative_and_never_fetches_attachment_contents() {
        let attachment =
            r#"("APPLICATION" "PDF" NIL NIL NIL "BASE64" 999999 NIL ("ATTACHMENT" ("FILENAME" "large.pdf")))"#;
        let structure = format!(r#"(({}{} "ALTERNATIVE"){attachment} "MIXED")"#, plain(), html());
        let f = Mailbox::new([row(12).structure(structure).part("1.1", "plain").part("1.2", "<p>html</p>")]);
        assert_contains(&f.message(json!({})).await["body"], json!({ "sourcePart": "1.1", "content": "plain" }));
        let expected = json!({ "format": "html", "sourcePart": "1.2", "content": "<p>html</p>" });
        assert_contains(&f.message(json!({ "body": "html" })).await["body"], expected);
        assert!(f.body_reads().iter().all(|read| read.contains("BODY.PEEK[1.1]<") || read.contains("BODY.PEEK[1.2]<")));
    }
    #[tokio::test]
    async fn falls_back_to_deterministic_html_to_text_without_loading_resources() {
        let source = r#"<html><head><style>bad</style></head><body><p>Hello &amp; café</p><script>bad()</script><img src="https://invalid.example/image"></body></html>"#;
        let f = Mailbox::new([row(12).structure(html()).part("1", source)]);
        let first = f.message(json!({})).await["body"].clone();
        assert_contains(&first, json!({ "format": "text", "sourcePart": "1", "truncated": false }));
        let content = first["content"].as_str().unwrap();
        assert!(content.contains("Hello & café") && !content.contains("bad"), "{content}");
        assert_eq!(f.message(json!({})).await["body"], first);
        assert_eq!(f.message(json!({ "body": "html" })).await["body"]["content"], source);
    }
    #[tokio::test]
    async fn decodes_each_encoding_and_truncates_without_splitting_a_character() {
        let content = "café日本😀";
        for encoding in ["BASE64", "QUOTED-PRINTABLE", "8BIT"] {
            let f = Mailbox::new([row(12)
                .structure(text("PLAIN", encoding, "UTF-8"))
                .part("1", encode(content, encoding))]);
            let cut = json!({ "content": "café", "bytes": 5, "truncated": true });
            assert_contains(&f.message(json!({ "maxBytes": 7 })).await["body"], cut);
            let whole = json!({ "content": content, "bytes": 15, "truncated": false });
            assert_contains(&f.message(json!({ "maxBytes": 15 })).await["body"], whole);
        }
    }
    #[tokio::test]
    async fn decodes_non_utf8_charset_bytes() {
        let f = Mailbox::new([row(12).structure(text("PLAIN", "8BIT", "ISO-8859-1")).part("1", [99, 97, 102, 233])]);
        assert_contains(
            &f.message(json!({})).await["body"],
            json!({ "content": "café", "bytes": 5, "truncated": false }),
        );
    }
    #[tokio::test]
    async fn preserves_sequences_across_partial_fetch_boundaries() {
        let content = "é日本😀".repeat(3500);
        for encoding in ["BASE64", "QUOTED-PRINTABLE", "8BIT"] {
            let f = Mailbox::new([row(12)
                .structure(text("PLAIN", encoding, "UTF-8"))
                .part("1", encode(&content, encoding))]);
            let expected = json!({ "content": content, "bytes": content.len(), "truncated": false });
            assert_contains(&f.message(json!({ "maxBytes": 65536 })).await["body"], expected);
            assert!(f.body_reads().len() > 1);
        }
    }
    #[tokio::test]
    async fn caps_reads_before_buffering_large_bodies_independent_of_provider_size_claims() {
        let f = Mailbox::new([row(12).part("1", "😀".repeat(1_000_000))]);
        assert_contains(
            &f.message(json!({ "maxBytes": 65536 })).await["body"],
            json!({ "bytes": 65536, "truncated": true }),
        );
        let reads = f.body_reads();
        assert_eq!(reads.len(), 5);
        assert!(reads.iter().all(|read| read.contains(".16384>")));
        assert!(reads[4].contains("<65536.16384>"));
    }
    #[tokio::test]
    async fn bounds_html_input_separately_and_reports_truncation_even_when_output_is_short() {
        let source = format!("<!--{}--><p>end</p>", "x".repeat(50000));
        let f = Mailbox::new([row(12).structure(html()).part("1", source)]);
        let body = f.message(json!({ "maxBytes": 10 })).await["body"].clone();
        assert!(body["bytes"].as_u64().unwrap() <= 10);
        assert_eq!(body["truncated"], true);
        assert_eq!(f.body_reads().len(), 1);
        assert!(f.body_reads()[0].contains("<0.8192>"));
    }
    #[tokio::test]
    async fn reads_the_previews_of_a_batch_with_one_command_per_body_part() {
        let alternative = format!(r#"(({}{} "ALTERNATIVE") "MIXED")"#, plain(), html());
        let f = Mailbox::new([
            row(12),
            row(8).structure(&alternative).part("1.1", "plain eight"),
            Row { body_missing: true, ..row(5) },
            row(2).structure(&alternative).part("1.1", "plain two"),
        ]);
        let result = f.search(json!({ "previewBytes": 64 })).await;
        let page = data(&result, &SEARCH_PAGE);
        let previews: Vec<_> =
            page["messages"].as_array().unwrap().iter().map(|message| message["preview"]["text"].as_str()).collect();
        assert_eq!(previews, [Some("Hello body"), Some("plain eight"), None, Some("plain two")]);
        assert_contains(&result["meta"], json!({ "partial": true, "warnings": [{ "code": "MESSAGE_NOT_FOUND" }] }));
        let reads = f.body_reads();
        assert_eq!(reads.len(), 2);
        assert!(reads[0].starts_with("UID FETCH 12,5 ") && reads[0].contains("BODY.PEEK[1]<0.8192>"), "{}", reads[0]);
        assert!(reads[1].starts_with("UID FETCH 8,2 ") && reads[1].contains("BODY.PEEK[1.1]<0.8192>"), "{}", reads[1]);
    }
    #[tokio::test]
    async fn fetches_previews_only_for_matching_messages_and_only_when_enabled() {
        let f = Mailbox::new([row(12).subject("skip"), row(8).part("1", "café日本")]);
        let page = f.page(json!({ "query": { "subject": "report" }, "previewBytes": 7 })).await;
        assert_eq!(page["messages"][0]["preview"], json!({ "text": "café", "bytes": 5, "truncated": true }));
        assert_eq!(f.body_reads().len(), 1);
        assert!(f.body_reads()[0].starts_with("UID FETCH 8 "));
        f.commands.clear();
        f.search(json!({})).await;
        assert!(f.body_reads().is_empty());
    }
    #[tokio::test]
    async fn retains_metadata_with_explicit_warnings_for_malformed_bodies_and_failed_previews() {
        let f = Mailbox::new([row(12).part("1", [0xff]), Row { body_missing: true, ..row(8) }, row(2)]);
        let get = f.get(json!({})).await;
        assert_eq!(data(&get, &MESSAGE)["body"], Value::Null);
        let warning = json!({ "partial": true, "warnings": [{ "id": f.id(), "code": "MESSAGE_PARSE_FAILED" }] });
        assert_contains(&get["meta"], warning);
        let search = f.search(json!({ "previewBytes": 10 })).await;
        let page = data(&search, &SEARCH_PAGE);
        assert_eq!(page["messages"].as_array().unwrap().len(), 3);
        assert_eq!(page["messages"][0].get("preview"), None);
        assert_eq!(page["messages"][1].get("preview"), None);
        assert_eq!(page["messages"][2]["preview"]["text"], "Hello body");
        let warnings = json!([{ "code": "MESSAGE_PARSE_FAILED" }, { "code": "MESSAGE_NOT_FOUND" }]);
        assert_contains(&search["meta"], json!({ "partial": true, "warnings": warnings }));
    }
    #[tokio::test]
    async fn reports_missing_messages_stale_references_and_malformed_metadata_explicitly() {
        let f = Mailbox::new([Row { missing: true, ..row(12) }]);
        assert_code(&f.get(json!({})).await, "MESSAGE_NOT_FOUND");
        f.change(|state| state.rows[0] = Row { body_missing: true, ..row(12) });
        assert_code(&f.get(json!({})).await, "MESSAGE_NOT_FOUND");
        f.change(|state| state.rows[0].malformed = true);
        assert_code(&f.get(json!({})).await, "INVALID_PAYLOAD");
        f.commands.clear();
        f.change(|state| state.uid_validity = 100);
        assert_code(&f.get(json!({})).await, "STALE_REFERENCE");
        assert!(f.sent("UID FETCH").is_empty());
    }
    #[tokio::test]
    async fn rejects_invalid_and_cross_account_references_before_connecting() {
        let f = Mailbox::new(default_rows());
        let other = encode_message_reference("other", "INBOX", 99, 12).unwrap();
        for input in [json!({ "id": "bad" }), json!({ "account": "other" }), json!({ "account": "other", "id": other })]
        {
            assert_code(&f.get(input).await, "INVALID_REFERENCE");
        }
        assert!(f.commands.is_empty());
    }
    #[tokio::test]
    async fn enforces_result_transfer_and_literal_budgets() {
        let f = Mailbox::new(default_rows());
        for budgets in [Budgets { result_bytes: 50, ..full() }, Budgets { transfer_bytes: 50, ..full() }] {
            assert_code(&f.get_with(json!({}), &context(), budgets).await, "BUDGET_EXCEEDED");
        }
        f.change(|state| state.raw_body = Some("* 1 FETCH (UID 12 BODY[1]<0> {70000}\r\n".into()));
        assert_code(&f.get(json!({})).await, "BUDGET_EXCEEDED");
        f.server.closed().await;
    }
    #[tokio::test]
    async fn rejects_an_overlong_partial_response_and_preview_output_budget_exhaustion() {
        let f = Mailbox::new(default_rows());
        let small = Budgets { result_bytes: 50, ..full() };
        assert_code(&f.search_with(json!({ "previewBytes": 512 }), &context(), small).await, "BUDGET_EXCEEDED");
        let long = format!("* 1 FETCH (UID 12 BODY[1]<0> {{9000}}\r\n{})\r\n", "a".repeat(9000));
        f.change(|state| state.raw_body = Some(long));
        assert_code(&f.get(json!({ "maxBytes": 10 })).await, "BUDGET_EXCEEDED");
    }
    #[tokio::test]
    async fn sanitizes_refusal_and_disconnection_during_a_body_fetch() {
        for disconnect in [false, true] {
            let f = Mailbox::new(default_rows());
            f.change(|state| if disconnect { state.disconnect = Some("BODY") } else { state.reject = Some("BODY") });
            let result = f.get(json!({})).await;
            assert_code(&result, "NETWORK_ERROR");
            assert_eq!(result["error"]["retryable"], true);
            f.server.closed().await;
        }
    }
    #[tokio::test]
    async fn cleans_up_a_stalled_body_on_timeout_and_cancellation() {
        for (ms, cancels, code) in [(300, false, "TIMEOUT"), (4000, true, "CANCELLED")] {
            let f = Mailbox::with(default_rows(), |state| state.stall = Some("BODY"));
            let context = within(ms);
            let cancel = async {
                eventually(|| f.body_reads().len() == 1).await;
                if cancels {
                    context.cancel.cancel();
                }
            };
            let (result, ()) = tokio::join!(f.get_with(json!({}), &context, full()), cancel);
            assert_code(&result, code);
            f.server.closed().await;
        }
    }
}

mod get_service {
    use super::*;

    #[tokio::test]
    async fn validates_reference_body_limits_and_account_before_creating_a_gateway() {
        let (_root, repo) = repository(vec![]);
        let service = unused_service(&repo);
        let id = encode_message_reference("work", "Archive", 99, 12).unwrap();
        for (input, code) in [
            (json!({ "account": "work", "id": id, "maxBytes": 65537 }), "INVALID_ARGUMENT"),
            (json!({ "account": "work", "id": id, "body": "raw" }), "INVALID_ARGUMENT"),
            (json!({ "account": "work", "id": "bad" }), "INVALID_REFERENCE"),
            (json!({ "account": "other", "id": id }), "INVALID_REFERENCE"),
            (json!({ "account": "work", "id": id }), "ACCOUNT_NOT_CONFIGURED"),
        ] {
            assert_code(&service.get(&input, &go()).await, code);
        }
    }
    #[tokio::test]
    async fn rejects_send_only_and_legacy_configurations_before_connection() {
        let (_root, repo) = repository(vec![send_only()]);
        let service = unused_service(&repo);
        let input = json!({ "account": "send", "id": encode_message_reference("send", "INBOX", 99, 12).unwrap() });
        assert_code(&service.get(&input, &go()).await, "CAPABILITY_DISABLED");
        std::fs::write(&repo.path, r#"{"version":"1.0.0"}"#).unwrap();
        assert_code(&service.get(&input, &go()).await, "CONFIG_MIGRATION_REQUIRED");
    }
    #[tokio::test]
    async fn isolates_concurrent_accounts_preserves_config_and_honors_cancellation() {
        let (first, second) = (Mailbox::new(default_rows()), Mailbox::new([row(55).part("1", "second")]));
        let (_root, repo) = repository(vec![first.account(), renamed(second.account(), "other")]);
        let before = std::fs::read(&repo.path).unwrap();
        let service = service(&repo);
        let work = json!({ "account": "work", "id": first.id() });
        let other = json!({ "account": "other", "id": encode_message_reference("other", "INBOX", 99, 55).unwrap() });
        let go = go();
        let (a, b) = tokio::join!(service.get(&work, &go), service.get(&other, &go));
        assert_eq!(data(&a, &MESSAGE)["body"]["content"], "Hello body");
        assert_eq!(data(&b, &MESSAGE)["body"]["content"], "second");
        assert_eq!(first.users.all(), ["work@example.com"]);
        assert_eq!(second.users.all(), ["other@example.com"]);
        assert_eq!(std::fs::read(&repo.path).unwrap(), before);
        go.cancel();
        assert_code(&service.get(&work, &go).await, "CANCELLED");
        assert_eq!(first.users.len(), 1);
    }
}

mod bounded_mime_helpers {
    use dispatch::imap::message::Part;
    use dispatch::retrieval::body::*;
    use dispatch::retrieval::gateway::BodyFormat::{Html, Text};

    fn node(kind: &str, part: &str) -> Part {
        Part { kind: kind.into(), part: Some(part.into()), ..Part::default() }
    }
    fn plain(part: &str) -> Part {
        with(node("text/plain", part), "charset", "utf-8")
    }
    fn with(mut part: Part, name: &str, value: &str) -> Part {
        part.parameters.retain(|(key, _)| key != name);
        part.parameters.push((name.into(), value.into()));
        part
    }
    fn multi(kind: &str, children: Vec<Part>) -> Part {
        Part { kind: kind.into(), children, ..Part::default() }
    }
    fn chosen(root: &Part, format: dispatch::retrieval::gateway::BodyFormat) -> Option<&str> {
        select_body(root, format).unwrap().map(|node| node.part.as_deref().unwrap())
    }

    #[test]
    fn chooses_the_last_alternative_excluding_attachments_and_embedded_messages() {
        let root = multi(
            "multipart/mixed",
            vec![
                Part { disposition: Some("attachment".into()), ..plain("attachment") },
                with(node("text/plain", "named"), "name", "file.txt"),
                multi("message/rfc822", vec![plain("1")]),
                multi("multipart/alternative", vec![plain("1"), node("text/html", "2"), plain("3")]),
            ],
        );
        assert_eq!(chosen(&root, Text), Some("3"));
        assert_eq!(chosen(&root, Html), Some("2"));
        assert_eq!(chosen(&plain("1"), Html), None);
        assert_eq!(chosen(&node("text/html", "2"), Text), Some("2"));
    }
    #[test]
    fn honors_related_root_and_start_and_never_treats_a_resource_as_the_body() {
        let html = Part { id: Some("<root>".into()), ..node("text/html", "2") };
        let root = multi("multipart/related", vec![html, plain("1")]);
        assert_eq!(chosen(&root, Text), Some("2"));
        assert_eq!(chosen(&with(root.clone(), "start", "<root>"), Text), Some("2"));
        assert_eq!(chosen(&with(root, "start", "<missing>"), Text), None);
    }
    #[test]
    fn bounds_nesting_explicitly() {
        let deep = (0..66).fold(plain("1"), |inner, _| multi("multipart/mixed", vec![inner]));
        assert_eq!(select_body(&deep, Text), Err(BodyError::Unreadable));
    }
    #[test]
    fn truncates_utf8_without_replacement_characters() {
        let text = "aé日本😀z";
        for max in 1..=10 {
            let value = bound_text(text.into(), max);
            assert!(value.content.len() <= max && text.starts_with(&value.content) && value.truncated);
        }
    }
    #[test]
    fn preserves_complete_and_empty_text() {
        for (text, max) in [("é", 2), ("", 1)] {
            assert_eq!(bound_text(text.into(), max), Bounded { content: text.into(), truncated: false });
        }
    }
    fn encoded(encoding: &str) -> Part {
        Part { encoding: Some(encoding.into()), ..plain("1") }
    }
    #[test]
    fn decodes_base64_quoted_printable_legacy_charset_and_raw_utf8() {
        let decode = |bytes: &[u8], node: Part| decode_body(bytes, &node, true).unwrap();
        assert_eq!(decode(b"Y2Fmw6k=\r\n", encoded("base64")), "café");
        assert_eq!(decode(b"caf=C3=A9=\r\n!", encoded("quoted-printable")), "café!");
        assert_eq!(decode(&[99, 97, 102, 233], with(plain("1"), "charset", "iso-8859-1")), "café");
        assert_eq!(decode("日本".as_bytes(), plain("1")), "日本");
    }
    #[test]
    fn does_not_emit_incomplete_transfer_units_or_cut_charset_sequences() {
        for length in 0..4 {
            assert_eq!(decode_body(&"😀".as_bytes()[..length], &plain("1"), false).unwrap(), "");
        }
        assert_eq!(decode_body(b"a=C3=A", &encoded("quoted-printable"), false).unwrap(), "a");
        assert_eq!(decode_body(b"Y2Fmw6", &encoded("base64"), false).unwrap(), "caf");
    }
    #[test]
    fn rejects_malformed_or_unsupported_encoding() {
        for (bytes, node) in [
            (&b"a=xx"[..], encoded("quoted-printable")),
            (b"a=", encoded("quoted-printable")),
            (b"$$$=", encoded("base64")),
            (b"YQ", encoded("base64")),
            (&[0xff], plain("1")),
            (b"a", with(plain("1"), "charset", "made-up")),
            (b"a", encoded("made-up")),
        ] {
            assert_eq!(decode_body(bytes, &node, true), Err(BodyError::Unreadable), "{bytes:?}");
        }
    }
}

mod asynchronous_body_conversion_ownership {
    use super::*;
    use dispatch::retrieval::body::{convert, BodyError};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn waits_for_conversion_completion_before_returning_text() {
        let (finish, finished) = oneshot::channel::<String>();
        let context = context();
        let result = convert("<p>Hello</p>".into(), &context, |_| async { finished.await.ok() });
        tokio::pin!(result);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut result).await.is_err());
        finish.send("Hello".into()).unwrap();
        assert_eq!(result.await, Ok("Hello".into()));
    }
    #[tokio::test]
    async fn abandons_a_pending_conversion_on_cancellation_and_timeout() {
        for (context, code) in [(context(), ErrorCode::Cancelled), (within(30), ErrorCode::Timeout)] {
            let (started, start) = oneshot::channel();
            let (finish, finished) = oneshot::channel::<String>();
            let converter = |_| async move {
                started.send(()).unwrap();
                finished.await.ok()
            };
            let cancel = async {
                start.await.unwrap();
                if code == ErrorCode::Cancelled {
                    context.cancel.cancel();
                }
            };
            let (result, ()) = tokio::join!(convert("<p>Hello</p>".into(), &context, converter), cancel);
            assert_eq!(result, Err(BodyError::Code(code)));
            assert!(finish.is_closed());
        }
    }
    #[tokio::test]
    async fn does_not_start_a_conversion_after_cancellation() {
        let context = context();
        context.cancel.cancel();
        let result =
            convert("Hello".into(), &context, |_| -> std::future::Ready<_> { panic!("unexpected conversion") }).await;
        assert_eq!(result, Err(BodyError::Code(ErrorCode::Cancelled)));
        assert!(context.deadline > Instant::now());
    }
}
