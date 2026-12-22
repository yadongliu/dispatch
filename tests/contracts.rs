//! Ports of retrieval/contracts.test.ts, submission/contracts.test.ts, and identifiers.test.ts.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use dispatch::accounts::schemas::ACCOUNT;
use dispatch::retrieval::{discovery::discovery, errors::*, identifiers::*, schemas::*};
use dispatch::submission::schemas::*;
use serde_json::{json, Value};

fn patched(base: &Value, patch: &Value) -> Value {
    let mut value = base.clone();
    for (key, field) in patch.as_object().unwrap() {
        value[key] = field.clone();
    }
    value
}
fn without(base: &Value, keys: &[&str]) -> Value {
    let mut value = base.clone();
    keys.iter().for_each(|key| {
        value.as_object_mut().unwrap().shift_remove(*key);
    });
    value
}

mod published {
    use super::*;

    /// Captured from `dispatch schema --json` in the TypeScript CLI.
    #[test]
    fn schema_output_is_byte_identical_to_the_typescript_cli() {
        let golden = include_str!("golden/schema.json");
        let expected: Value = serde_json::from_str(golden).unwrap();
        let actual = success(discovery());
        fn difference(path: String, a: &Value, b: &Value) -> Option<String> {
            match (a, b) {
                (Value::Object(x), Value::Object(y)) => {
                    let keys = |map: &serde_json::Map<String, Value>| map.keys().cloned().collect::<Vec<_>>();
                    if keys(x) != keys(y) {
                        return Some(format!("{path}: {:?} != {:?}", keys(x), keys(y)));
                    }
                    x.iter().find_map(|(key, value)| difference(format!("{path}/{key}"), value, &y[key]))
                }
                (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                    x.iter().zip(y).enumerate().find_map(|(i, (v, w))| difference(format!("{path}/{i}"), v, w))
                }
                _ => (a != b).then(|| format!("{path}: {a} != {b}")),
            }
        }
        assert_eq!(difference(String::new(), &actual, &expected), None);
        assert_eq!(format!("{actual}\n"), golden);
    }
    #[test]
    fn generates_input_defaults_and_output_envelopes_from_the_runtime_schemas() {
        let schema = discovery();
        let input = &schema["operations"]["message.search"]["input"];
        assert_eq!(input["properties"]["limit"]["default"], 25);
        assert_eq!(input["properties"]["limit"]["maximum"], 100);
        assert_eq!(input["required"], json!(["account"]));
        for name in ["message.get", "account.add", "message.send"] {
            assert_eq!(schema["operations"][name]["available"], true);
        }
    }
    #[test]
    fn marks_content_trust_for_exactly_the_operations_that_return_mailbox_text() {
        let schema = discovery();
        let mut marked: Vec<_> = schema["operations"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, operation)| operation["output"].to_string().contains("untrusted-mailbox"))
            .map(|(name, _)| name.as_str())
            .collect();
        marked.sort_unstable();
        assert_eq!(marked, ["folder.list", "message.get", "message.reply", "message.search"]);
        let schema = mailbox_result_schema(SEARCH_PAGE.clone());
        let result = mailbox_result(json!({ "messages": [], "nextCursor": null, "hasMore": false }), vec![]);
        assert!(schema.accepts(&result));
        assert!(!schema.accepts(&patched(&result, &json!({ "meta": { "partial": false, "warnings": [] } }))));
    }
    #[test]
    fn generates_discovery_schemas_for_submission_execution() {
        let schema = discovery();
        for name in ["message.prepare", "message.send", "message.reply", "request.show"] {
            assert_eq!(schema["operations"][name]["available"], true);
            assert!(schema["operations"][name]["input"].get("$schema").is_some());
        }
    }
}

mod retrieval_input {
    use super::*;

    #[test]
    fn applies_bounded_defaults_without_inventing_cursor_query_overrides() {
        assert_eq!(
            validate(&SEARCH_INPUT, &json!({ "account": "work", "cursor": "opaque" })).unwrap(),
            json!({ "account": "work", "cursor": "opaque", "limit": 25, "timeoutMs": 30000 })
        );
        assert_eq!(
            validate(&GET_INPUT, &json!({ "account": "work", "id": "opaque" })).unwrap(),
            json!({ "account": "work", "id": "opaque", "body": "text", "maxBytes": 16384, "timeoutMs": 30000 })
        );
    }
    #[test]
    fn rejects_invalid_input_before_backend_work() {
        for input in [
            json!({}),
            json!({ "account": "" }),
            json!({ "account": "work", "limit": 0 }),
            json!({ "account": "work", "limit": 101 }),
            json!({ "account": "work", "limit": 1.5 }),
            json!({ "account": "work", "timeoutMs": 120001 }),
            json!({ "account": "work", "previewBytes": 2049 }),
            json!({ "account": "work", "previewBytes": 0 }),
            json!({ "account": "work", "query": { "since": "2026-02-30" } }),
            json!({ "account": "work", "query": { "before": "2026-10-01T12:00:00" } }),
            json!({ "account": "work", "query": { "body": "unsupported" } }),
            json!({ "account": "work", "password": "secret" }),
        ] {
            assert_eq!(validate(&SEARCH_INPUT, &input), Err(ErrorCode::InvalidArgument), "{input}");
        }
    }
    #[test]
    fn accepts_utc_dates_and_offset_timestamps() {
        assert!(SEARCH_INPUT.accepts(
            &json!({ "account": "work", "query": { "since": "2026-10-01", "before": "2026-10-04T12:30:00-07:00" } })
        ));
    }
    #[test]
    fn requires_a_continuation_exactly_when_has_more_is_true() {
        let page = |next: Value, more: bool| json!({ "messages": [], "nextCursor": next, "hasMore": more });
        assert!(!SEARCH_PAGE.accepts(&page(Value::Null, true)));
        assert!(!SEARCH_PAGE.accepts(&page("cursor".into(), false)));
        assert!(SEARCH_PAGE.accepts(&page(Value::Null, false)));
    }
    #[test]
    fn rejects_body_budgets_beyond_the_hard_cap_and_unknown_body_modes() {
        for extra in [json!({ "maxBytes": 65537 }), json!({ "maxBytes": -1 }), json!({ "body": "raw" })] {
            assert!(!GET_INPUT.accepts(&patched(&json!({ "account": "work", "id": "opaque" }), &extra)));
        }
    }
    #[test]
    fn matches_the_typescript_format_rules() {
        let time = dispatch::schema::iso_datetime(true);
        for (text, valid) in [
            ("2026-10-01T10:00Z", false),
            ("2026-10-01T10:00:00.123456Z", true),
            ("2026-10-01T24:00:00Z", false),
            ("2026-10-01T10:00:00+0700", false),
            ("2026-10-01T10:00:00+07:00", true),
            ("2023-02-29T00:00:00Z", false),
        ] {
            assert_eq!(time.accepts(&text.into()), valid, "{text}");
        }
        for (text, valid) in [
            ("a@b.co", true),
            ("a..b@c.co", false),
            (".a@c.co", false),
            ("a@-b.co", false),
            ("a'b@c.co", true),
            ("日@c.co", false),
            ("a@b.co\n", false),
        ] {
            assert_eq!(dispatch::schema::email().accepts(&text.into()), valid, "{text}");
        }
        for (text, valid) in [("::1", true), ("fe80::1%en0", false), ("::ffff:1.2.3.4", true), ("[::1]", false)] {
            assert_eq!(dispatch::schema::ipv6().accepts(&text.into()), valid, "{text}");
        }
    }
}

mod accounts {
    use super::*;

    fn account() -> Value {
        json!({ "id": "work", "email": "me@example.com", "capabilities": ["read"], "retrieval": {
            "backend": "imap", "imap": { "host": "imap.example.com", "port": 993, "secure": true },
            "auth": { "kind": "password", "secretRef": { "kind": "env", "name": "DISPATCH_WORK_PASSWORD" } } } })
    }
    #[test]
    fn permits_retrieval_only_accounts_without_smtp() {
        assert!(ACCOUNT.accepts(&account()));
    }
    #[test]
    fn requires_independent_profiles_for_granted_capabilities() {
        assert!(!ACCOUNT.accepts(&without(&account(), &["retrieval"])));
        assert!(!ACCOUNT.accepts(&patched(&account(), &json!({ "capabilities": ["read", "send"] }))));
        assert!(!ACCOUNT.accepts(&patched(&account(), &json!({ "capabilities": ["read", "read"] }))));
    }
    #[test]
    fn rejects_inline_secrets_and_invalid_secret_references() {
        assert!(!ACCOUNT.accepts(&patched(&account(), &json!({ "password": "secret" }))));
        let mut inline = account();
        inline["retrieval"]["auth"] = json!({ "kind": "password", "password": "secret" });
        assert!(!ACCOUNT.accepts(&inline));
    }
}

mod errors {
    use super::*;

    #[test]
    fn failures_match_the_published_schema() {
        for code in ErrorCode::ALL {
            assert!(FAILURE.accepts(&failure(*code)));
            assert_eq!(ErrorCode::parse(code.name()), Some(*code));
        }
    }
    #[test]
    fn maps_all_registered_errors_and_distinguishes_cancellation_signals() {
        let published = discovery()["errorCodes"].clone();
        for code in ErrorCode::ALL {
            assert_eq!(published[code.name()], exit_code(*code, None));
        }
        assert_eq!(exit_code(ErrorCode::Cancelled, Some(Signal::Terminate)), 143);
        assert_eq!(exit_code(ErrorCode::Cancelled, Some(Signal::Interrupt)), 130);
        assert_eq!(failure(ErrorCode::SubmissionUnknown)["error"]["retryable"], false);
    }
}

mod references {
    use super::*;
    const FOLDER: &str = "Projects/日本語";

    fn message() -> String {
        encode_message_reference("work", FOLDER, 42, 700).unwrap()
    }
    fn query(value: Value) -> Query {
        value.as_object().unwrap().clone()
    }
    fn progress() -> SearchCursor {
        SearchCursor {
            account: "work".into(),
            folder: FOLDER.into(),
            uid_validity: 42,
            query: query(json!({ "from": "SENDER@Example.com", "since": "2026-10-01" })),
            initial_uid_upper_bound: 900,
            last_scanned_uid: 700,
        }
    }
    fn raw(value: Value) -> String {
        URL_SAFE_NO_PAD.encode(value.to_string())
    }

    #[test]
    fn round_trips_non_inbox_identity_and_numeric_uid_bounds() {
        for uid in [1, 0xffff_ffff] {
            let token = encode_message_reference("work", FOLDER, 42, uid).unwrap();
            let decoded = decode_message_reference(&token, "work").unwrap();
            assert_eq!((decoded.folder.as_str(), decoded.uid_validity, u64::from(decoded.uid)), (FOLDER, 42, uid));
            decoded.assert_mailbox("work", FOLDER, 42).unwrap();
        }
    }
    /// Tokens saved from the TypeScript CLI keep working, so their bytes are part of the contract.
    #[test]
    fn token_bytes_follow_the_typescript_key_order() {
        let text = String::from_utf8(URL_SAFE_NO_PAD.decode(message()).unwrap()).unwrap();
        assert_eq!(
            text,
            r#"{"version":1,"backend":"imap","account":"work","folder":"Projects/日本語","uidValidity":42,"kind":"message","uid":700}"#
        );
        let text = URL_SAFE_NO_PAD.decode(encode_search_cursor(&progress()).unwrap()).unwrap();
        assert_eq!(
            String::from_utf8(text).unwrap(),
            r#"{"version":1,"backend":"imap","account":"work","folder":"Projects/日本語","uidValidity":42,"kind":"cursor","query":{"from":"sender@example.com","since":"2026-10-01T00:00:00.000Z"},"initialUidUpperBound":900,"lastScannedUid":700}"#
        );
        let text = URL_SAFE_NO_PAD.decode(encode_gmail_reference("work", "INBOX", "m1").unwrap()).unwrap();
        assert_eq!(
            String::from_utf8(text).unwrap(),
            r#"{"version":1,"backend":"gmail","account":"work","folder":"INBOX","kind":"message","messageId":"m1"}"#
        );
    }
    #[test]
    fn rejects_cross_account_access_wrong_mailbox_selection_and_mailbox_resets() {
        assert_eq!(decode_message_reference(&message(), "personal"), Err(ErrorCode::InvalidReference));
        let decoded = decode_message_reference(&message(), "work").unwrap();
        assert_eq!(decoded.assert_mailbox("work", "INBOX", 42), Err(ErrorCode::InvalidReference));
        assert_eq!(decoded.assert_mailbox("work", FOLDER, 43), Err(ErrorCode::StaleReference));
    }
    #[test]
    fn rejects_invalid_uids() {
        for uid in [0, 0x1_0000_0000] {
            assert_eq!(encode_message_reference("work", FOLDER, 42, uid), Err(ErrorCode::InvalidReference));
        }
        for uid in [json!(-1), json!(1.5), Value::Null] {
            let token = raw(json!({ "version": 1, "backend": "imap", "account": "work", "folder": FOLDER,
                "uidValidity": 42, "kind": "message", "uid": uid }));
            assert_eq!(decode_message_reference(&token, "work"), Err(ErrorCode::InvalidReference));
        }
    }
    #[test]
    fn rejects_unsupported_versions_backends_and_additional_fields() {
        let decoded = json!({ "version": 1, "backend": "imap", "account": "work", "folder": FOLDER,
            "uidValidity": 42, "kind": "message", "uid": 700 });
        assert!(decode_message_reference(&raw(decoded.clone()), "work").is_ok());
        for patch in [
            json!({ "version": 2 }),
            json!({ "backend": "gmail" }),
            json!({ "kind": "cursor" }),
            json!({ "uidValidity": 0 }),
            json!({ "password": "secret" }),
        ] {
            let token = raw(patched(&decoded, &patch));
            assert_eq!(decode_message_reference(&token, "work"), Err(ErrorCode::InvalidReference));
        }
    }
    #[test]
    fn rejects_malformed_tokens() {
        let long = "a".repeat(8193);
        let (null, empty, binary) = (raw(Value::Null), raw(json!({})), URL_SAFE_NO_PAD.encode([0xff]));
        for token in ["", "a", "abc=", "abc+", " abc", "ab", &long, &null, &empty, &binary] {
            assert_eq!(decode_message_reference(token, "work"), Err(ErrorCode::InvalidReference));
            assert_eq!(decode_search_cursor(token, "work"), Err(ErrorCode::InvalidCursor));
        }
    }

    #[test]
    fn normalizes_query_ordering_case_and_equivalent_receipt_dates() {
        let equivalent = query(json!({ "since": "2026-09-30T17:00:00-07:00", "from": "sender@example.com" }));
        assert_eq!(
            encode_search_cursor(&progress()),
            encode_search_cursor(&SearchCursor { query: equivalent, ..progress() })
        );
        let normalized = normalize_query(&json!({ "subject": "Hello World", "unread": true })).unwrap();
        assert_eq!(Value::Object(normalized), json!({ "subject": "hello world", "unread": true }));
        for invalid in [json!({ "since": "2026-10-02", "before": "2026-10-01" }), json!({ "since": "2026-02-30" })] {
            assert_eq!(normalize_query(&invalid), Err(ErrorCode::InvalidArgument));
        }
    }
    #[test]
    fn retains_original_folder_query_and_bound_while_allowing_different_page_budgets() {
        let cursor = encode_search_cursor(&progress()).unwrap();
        let request =
            resolve_search_request(&json!({ "account": "work", "cursor": cursor, "limit": 10, "timeoutMs": 5000 }))
                .unwrap();
        assert_eq!(request.folder, FOLDER);
        assert_eq!(
            Value::Object(request.query),
            json!({ "from": "sender@example.com", "since": "2026-10-01T00:00:00.000Z" })
        );
        let Some(Continuation::Imap(cursor)) = request.continuation else { panic!("Expected IMAP cursor") };
        assert_eq!((cursor.initial_uid_upper_bound, cursor.last_scanned_uid), (900, 700));
        assert_eq!((request.limit, request.timeout_ms), (10, 5000));
    }
    #[test]
    fn accepts_matching_explicit_filters_but_rejects_conflicts_and_new_filters() {
        let cursor = encode_search_cursor(&progress()).unwrap();
        let base = json!({ "account": "work", "cursor": cursor });
        assert!(resolve_search_request(&patched(&base, &json!({ "query": { "from": "Sender@example.com" } }))).is_ok());
        for patch in [
            json!({ "folder": "INBOX" }),
            json!({ "query": { "from": "other@example.com" } }),
            json!({ "query": { "unread": true } }),
            json!({ "account": "personal" }),
        ] {
            assert_eq!(resolve_search_request(&patched(&base, &patch)), Err(ErrorCode::InvalidCursor), "{patch}");
        }
    }
    #[test]
    fn requires_monotonic_descending_progress_and_keeps_the_initial_bound() {
        let original = encode_search_cursor(&progress()).unwrap();
        let next_token = advance_search_cursor(&original, "work", 5).unwrap().unwrap();
        let next = decode_search_cursor(&next_token, "work").unwrap();
        assert_eq!(advance_search_cursor(&next_token, "work", 1), Ok(None));
        for uid in [0, 5, 6] {
            assert_eq!(advance_search_cursor(&next_token, "work", uid), Err(ErrorCode::InvalidCursor));
        }
        assert_eq!((next.initial_uid_upper_bound, next.last_scanned_uid), (900, 5));
        for last_scanned_uid in [901, 0] {
            assert_eq!(
                encode_search_cursor(&SearchCursor { last_scanned_uid, ..progress() }),
                Err(ErrorCode::InvalidCursor)
            );
        }
        let decoded = decode_search_cursor(&original, "work").unwrap();
        assert_eq!(decoded.assert_mailbox("work", FOLDER, 99), Err(ErrorCode::StaleReference));
        assert_eq!(decoded.assert_mailbox("work", "INBOX", 42), Err(ErrorCode::InvalidCursor));
    }
    #[test]
    fn separates_token_kinds_and_bounds_encoded_tokens() {
        let cursor = encode_search_cursor(&progress()).unwrap();
        assert_eq!(decode_search_cursor(&message(), "work"), Err(ErrorCode::InvalidCursor));
        assert_eq!(decode_message_reference(&cursor, "work"), Err(ErrorCode::InvalidReference));
        let wide = "日".repeat(1024);
        let query = query(json!({ "from": wide, "to": wide, "subject": wide }));
        assert_eq!(encode_search_cursor(&SearchCursor { query, ..progress() }), Err(ErrorCode::InvalidCursor));
    }
    #[test]
    fn applies_first_page_defaults_and_rejects_unbounded_requests() {
        let first = resolve_search_request(&json!({ "account": "work" })).unwrap();
        assert_eq!(first.folder, "INBOX");
        assert!(first.query.is_empty() && first.continuation.is_none());
        assert_eq!(
            resolve_search_request(&json!({ "account": "work", "limit": 101 })),
            Err(ErrorCode::InvalidArgument)
        );
    }
}

mod submission {
    use super::*;

    fn message() -> Value {
        json!({ "to": ["you@example.com"], "subject": "Hello", "body": { "text": "Line one\nLine two" } })
    }
    fn prepared() -> Value {
        patched(
            &message(),
            &json!({ "cc": [], "bcc": [], "schemaVersion": 1, "kind": "prepared", "account": "work",
            "from": "me@example.com", "messageId": "<id@example.com>", "inReplyTo": null, "references": [],
            "contentHash": "a".repeat(64) }),
        )
    }
    fn receipt() -> Value {
        json!({ "account": "work", "requestId": "req-1", "messageId": "<id@example.com>", "providerId": null,
            "startedAt": "2026-10-01T10:00:00.000Z", "completedAt": "2026-10-01T10:00:01.000Z", "sentCopy": "none",
            "outcome": "accepted", "accepted": ["you@example.com"], "rejected": [], "unknown": [] })
    }
    fn record() -> Value {
        json!({ "schemaVersion": 1, "account": "work", "requestId": "req-1", "messageId": "<id@example.com>",
            "from": "me@example.com", "requestHash": "b".repeat(64), "contentHash": "a".repeat(64), "transport": "smtp",
            "startedAt": "2026-10-01T10:00:00.000Z", "updatedAt": "2026-10-01T10:00:01.000Z", "state": "in_flight",
            "recipients": ["you@example.com"], "ownerId": "process-unique-id" })
    }
    const INVALID: Result<Value> = Err(ErrorCode::InvalidPayload);

    #[test]
    fn preserves_body_content_and_defaults_optional_recipient_lists() {
        let expected = patched(&message(), &json!({ "cc": [], "bcc": [] }));
        assert_eq!(validate_outgoing_message(&message(), false).unwrap(), expected);
        let hidden = patched(&message(), &json!({ "to": [], "bcc": ["hidden@example.com"] }));
        assert_eq!(validate_outgoing_message(&hidden, false).unwrap()["bcc"], json!(["hidden@example.com"]));
    }
    #[test]
    fn rejects_unsupported_or_unsafe_fields() {
        for patch in [
            json!({ "subject": "hello\r\nBcc: attacker@example.com" }),
            json!({ "subject": "nul\0" }),
            json!({ "from": "not an email" }),
            json!({ "to": ["bad@example.com\n"] }),
            json!({ "body": {} }),
            json!({ "attachments": [] }),
            json!({ "headers": { "X-Arbitrary": "value" } }),
            json!({ "password": "secret" }),
        ] {
            assert_eq!(validate_outgoing_message(&patched(&message(), &patch), false), INVALID, "{patch}");
        }
    }
    #[test]
    fn requires_recipients_and_enforces_the_combined_unique_recipient_cap() {
        let to: Vec<_> = (0..100).map(|i| format!("user{i}@example.com")).collect();
        let check = |patch: Value| validate_outgoing_message(&patched(&message(), &patch), false);
        assert_eq!(check(json!({ "to": [] })), INVALID);
        assert_eq!(check(json!({ "to": to, "cc": ["extra@example.com"] })), INVALID);
        assert!(check(json!({ "to": to, "cc": [to[0].to_uppercase()] })).is_ok());
    }
    #[test]
    fn bounds_combined_utf8_body_bytes_without_truncating() {
        let check = |body: Value| validate_outgoing_message(&patched(&message(), &json!({ "body": body })), false);
        let full = "a".repeat(submission_limits::BODY_BYTES);
        assert!(check(json!({ "text": full })).is_ok());
        assert_eq!(check(json!({ "text": full, "html": "x" })), INVALID);
        assert_eq!(check(json!({ "text": "日".repeat(100000) })), INVALID);
    }
    #[test]
    fn bounds_json_before_parsing_and_rejects_malformed_utf8_or_json() {
        assert_eq!(parse_submission_json(message().to_string().as_bytes()).unwrap(), message());
        for input in [vec![0; submission_limits::INPUT_BYTES + 1], vec![0xff], b"\"\xff\"".to_vec(), b"{".to_vec()] {
            assert_eq!(parse_submission_json(&input), INVALID);
        }
    }
    #[test]
    fn requires_normalized_prepared_fields() {
        assert!(PREPARED_MESSAGE.accepts(&prepared()));
        assert!(!PREPARED_MESSAGE.accepts(&without(&prepared(), &["cc"])));
        for patch in [
            json!({ "contentHash": "invalid" }),
            json!({ "messageId": "missing-brackets" }),
            json!({ "approved": true }),
        ] {
            assert!(!PREPARED_MESSAGE.accepts(&patched(&prepared(), &patch)));
        }
        assert!(!PLAIN_MESSAGE.accepts(&prepared()));
    }
    #[test]
    fn requires_request_ids_and_caps_submission_timeouts_independently() {
        let request = json!({ "account": "work", "requestId": "req-1", "message": message() });
        assert_eq!(validate(&SEND_INPUT, &request).unwrap()["timeoutMs"], 60000);
        assert!(!SEND_INPUT.accepts(&without(&request, &["requestId"])));
        for patch in [json!({ "requestId": "../file" }), json!({ "timeoutMs": 300001 })] {
            assert!(!SEND_INPUT.accepts(&patched(&request, &patch)));
        }
    }
    #[test]
    fn keeps_preparation_only_replies_separate_from_execution() {
        let request =
            json!({ "account": "work", "id": "reference", "message": { "body": { "html": "<p>Hello</p>" } } });
        assert!(REPLY_INPUT.accepts(&patched(&request, &json!({ "prepareOnly": true }))));
        assert!(REPLY_INPUT.accepts(&patched(&request, &json!({ "requestId": "req-1" }))));
        assert!(!REPLY_INPUT.accepts(&request));
        assert!(!REPLY_INPUT.accepts(&patched(&request, &json!({ "prepareOnly": true, "requestId": "req-1" }))));
    }
    #[test]
    fn requires_unknown_outcomes_to_include_a_matching_receipt_and_prohibit_retry() {
        let unknown =
            patched(&receipt(), &json!({ "outcome": "unknown", "accepted": [], "unknown": ["you@example.com"] }));
        let error = json!({ "code": "SUBMISSION_UNKNOWN", "message": "submission unknown", "retryable": false,
            "details": { "submission": unknown } });
        let accepts =
            |error: Value| SUBMISSION_RESULT.accepts(&json!({ "schemaVersion": 1, "ok": false, "error": error }));
        assert!(accepts(error.clone()));
        assert!(!accepts(without(&error, &["details"])));
        for patch in [json!({ "retryable": true }), json!({ "details": { "submission": receipt() } })] {
            assert!(!accepts(patched(&error, &patch)));
        }
    }
    #[test]
    fn distinguishes_partial_recipient_acceptance_from_retrieval_partial_results() {
        let partial = patched(&receipt(), &json!({ "outcome": "partial", "rejected": ["other@example.com"] }));
        assert!(validate_submission_receipt(&partial).is_ok());
        assert!(!SUBMISSION_RESULT.accepts(&success(partial)));
        assert!(SUBMISSION_RESULT.accepts(&success(receipt())));
    }
    #[test]
    fn rejects_contradictory_recipients_and_timestamps() {
        for patch in [
            json!({ "outcome": "partial", "rejected": ["YOU@example.com"] }),
            json!({ "completedAt": "2026-09-01T00:00:00Z" }),
        ] {
            assert_eq!(validate_submission_receipt(&patched(&receipt(), &patch)), INVALID);
        }
    }
    #[test]
    fn keeps_journal_records_body_free_and_consistent_with_their_receipt() {
        assert!(validate_journal_record(&record()).is_ok());
        let completed = patched(
            &without(&record(), &["ownerId", "recipients"]),
            &json!({ "state": "completed", "receipt": receipt() }),
        );
        assert!(validate_journal_record(&completed).is_ok());
        for patch in [
            json!({ "body": message()["body"] }),
            json!({ "password": "secret" }),
            json!({ "receipt": patched(&receipt(), &json!({ "account": "personal" })) }),
        ] {
            assert_eq!(validate_journal_record(&patched(&completed, &patch)), INVALID);
        }
    }
}
