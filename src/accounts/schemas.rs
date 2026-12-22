use crate::retrieval::schemas::{schemas, ACCOUNT_ID, TIMEOUT_MS};
use crate::schema::*;
use serde_json::json;
use std::sync::LazyLock;

const HOSTNAME: &str =
    r"^[A-Za-z0-9_](?:[A-Za-z0-9_-]{0,61}[A-Za-z0-9_])?(?:\.[A-Za-z0-9_](?:[A-Za-z0-9_-]{0,61}[A-Za-z0-9_])?)*\.?$";
const DOMAIN: &str = r"^@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$";

fn read_only() -> Schema {
    tuple([literal("read")])
}
fn send_only() -> Schema {
    tuple([literal("send")])
}
fn read_send() -> Schema {
    tuple([literal("read"), literal("send")])
}
fn send_read() -> Schema {
    tuple([literal("send"), literal("read")])
}
static SERVER: LazyLock<Schema> = LazyLock::new(|| {
    // Underscores are not valid in public hostnames but do resolve on private networks.
    let host = union([string().max(254).regex(HOSTNAME), ipv6()])
        .describe("A hostname or IP address, without a scheme, port, or brackets.");
    object([("host", host), ("port", integer().min(1).max(65535)), ("secure", boolean())])
});
static PASSWORD: LazyLock<Schema> =
    LazyLock::new(|| object([("kind", literal("password")), ("secretRef", SECRET_REF.clone())]));
static GMAIL_PROFILE: LazyLock<Schema> = LazyLock::new(|| {
    let auth = object([("kind", literal("oauth2")), ("secretRef", SECRET_REF.clone())]);
    object([("backend", literal("gmail")), ("auth", auth)])
});

/// Optional operator policy, enforced on execution. Absent fields impose no restriction.
fn with_policy(profile: Schema) -> Schema {
    let cap = integer().min(1).max(1_000_000).optional();
    profile.extend([
        ("allowedFrom", ALLOWED_FROM.clone()),
        (
            "allowedRecipients",
            array(union([email(), string().max(255).regex(DOMAIN)])).min(1).max(1000).optional().describe(
                "Exact addresses, or @domain entries that match that domain only. Applies to To, Cc, and Bcc.",
            ),
        ),
        (
            "limits",
            object([("messagesPerHour", cap.clone()), ("recipientsPerDay", cap)])
                .optional()
                .describe("Rolling per-account limits counted from the local request journal."),
        ),
    ])
}

fn account_variants() -> [Schema; 3] {
    let account = |capabilities: Schema, retrieval: Schema, submission: Schema| {
        object([
            ("id", ACCOUNT_ID.clone()),
            ("email", email()),
            ("capabilities", capabilities),
            ("retrieval", retrieval),
            ("submission", submission),
        ])
    };
    [
        account(read_only(), RETRIEVAL_PROFILE.clone(), SUBMISSION_PROFILE.optional()),
        account(send_only(), RETRIEVAL_PROFILE.optional(), SUBMISSION_PROFILE.clone()),
        account(union([read_send(), send_read()]), RETRIEVAL_PROFILE.clone(), SUBMISSION_PROFILE.clone()),
    ]
}

schemas! {
    SECRET_REF = discriminated([
        object([("kind", literal("env")), ("name", string().regex("^[A-Za-z_][A-Za-z0-9_]*$"))]),
        object([("kind", literal("keychain")), ("service", string().min(1)), ("account", string().min(1))]),
    ]);
    IMAP_PROFILE = object([
        ("backend", literal("imap")), ("imap", SERVER.clone()), ("auth", PASSWORD.clone()),
        ("allowMoves", boolean().optional()), ("allowReadStatus", boolean().optional()),
    ]);
    RETRIEVAL_PROFILE = discriminated([IMAP_PROFILE.clone(), GMAIL_PROFILE.clone()]);
    ALLOWED_FROM = array(email()).min(1);
    SUBMISSION_PROFILE = discriminated([
        with_policy(object([("backend", literal("smtp")), ("smtp", SERVER.clone()), ("auth", PASSWORD.clone())])),
        with_policy(GMAIL_PROFILE.clone()),
    ]);
    // Capability/profile consistency is structural, so generated schemas enforce it too.
    ACCOUNT = union(account_variants());
    /// Dispatch sets historyId itself, so account input does not accept it.
    STORED_ACCOUNT = union(account_variants().map(|variant| variant.extend([("historyId", ACCOUNT_ID.optional())])));
    /// Only provisioning supplies a default; persisted configuration stays explicit.
    ACCOUNT_PROVISION = {
        let [read, ..] = account_variants();
        union([read.extend([("capabilities", read_only().default(json!(["read"])))]), ACCOUNT.clone()])
    };
    /// File and guided provisioning share the same account contract.
    ACCOUNT_ADD_INPUT = object([("config", ACCOUNT_PROVISION.clone()), ("timeoutMs", TIMEOUT_MS.clone())]);
    ACCOUNT_UPDATE_CONFIG = object([
        ("capabilities", union([read_only(), send_only(), read_send(), send_read()])),
        ("submission", SUBMISSION_PROFILE.optional()),
    ]);
    ACCOUNT_UPDATE_INPUT = {
        let update = |name: &'static str, schema: Schema| object([
            ("account", ACCOUNT_ID.clone()), (name, schema), ("timeoutMs", TIMEOUT_MS.clone()),
        ]);
        union([
            update("config", ACCOUNT_UPDATE_CONFIG.clone()),
            update("allowMoves", boolean()),
            update("allowReadStatus", boolean()),
            update("enableSend", literal(true)),
        ])
    };
    ACCOUNT_RENAME_INPUT = object([
        ("account", ACCOUNT_ID.clone()), ("newAccount", ACCOUNT_ID.clone()), ("timeoutMs", TIMEOUT_MS.clone()),
    ]);
    ACCOUNT_BIND_INPUT = object([("account", ACCOUNT_ID.clone()), ("timeoutMs", TIMEOUT_MS.clone())]);
    ACCOUNT_TEST_INPUT = object([("account", ACCOUNT_ID.clone()), ("timeoutMs", TIMEOUT_MS.clone())]);
    /// Public summaries intentionally omit authentication references and transport internals.
    ACCOUNT_SUMMARY = object([
        ("id", ACCOUNT_ID.clone()), ("email", email()), ("capabilities", array(one_of(&["read", "send"]))),
        ("allowMoves", boolean().optional()), ("allowReadStatus", boolean().optional()),
        ("retrievalBackend", one_of(&["imap", "gmail"]).nullable()),
        ("submissionBackend", one_of(&["smtp", "gmail"]).nullable()),
    ]);
}
