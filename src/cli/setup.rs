//! Conversations with the account owner: guided account setup, and approval of credential servers.

use super::prompts::{Prompts, Question};
use super::render::safe_text;
use crate::accounts::credentials::CredentialUse;
use crate::accounts::model::SecretRef;
use crate::accounts::providers::Provider;
use crate::accounts::schemas::{ACCOUNT_ADD_INPUT, ACCOUNT_SUMMARY, ALLOWED_FROM, IMAP_PROFILE, SECRET_REF};
use crate::accounts::{AccountService, AdminOptions};
use crate::config::files::random_uuid;
use crate::operation::{begin, CancellationToken, MAX_TIMEOUT_MS};
use crate::retrieval::errors::{ErrorCode, Result};
use crate::retrieval::schemas::ACCOUNT_ID;
use crate::secrets::SecretValue;
use serde_json::{json, Value};

async fn choose(prompts: &mut dyn Prompts, label: &str, options: &[&str], default: &str) -> Result<String> {
    let valid = |value: &str| options.contains(&value);
    let question = Question { default: Some(default), valid: Some(&valid), ..Default::default() };
    prompts.ask(label, question).await.map(|answer| answer.to_string())
}
async fn ask(prompts: &mut dyn Prompts, label: &str, valid: impl Fn(&str) -> bool) -> Result<String> {
    let question = Question { valid: Some(&valid), ..Default::default() };
    prompts.ask(label, question).await.map(|answer| answer.to_string())
}

/// Shows where the saved credential would go, and continues only if the person agrees.
pub async fn confirm_binding(prompts: &mut dyn Prompts, account: &str, uses: &[CredentialUse]) -> Result<()> {
    prompts.write(&format!("Account {account} sends its saved Keychain credential to:\n"));
    for CredentialUse { reference, destination } in uses {
        let SecretRef::Keychain { account, .. } = reference else { return Err(ErrorCode::InvalidConfig) };
        let protocol = destination.protocol.name().to_uppercase();
        let (host, port, item) = (&destination.host, destination.port, safe_text(account));
        prompts.write(&format!("  {protocol}  {host}  port {port}  (Keychain account {item})\n"));
    }
    prompts.write("Dispatch will sign in there now, then allow this credential only for servers approved this way.\n");
    let answer = choose(prompts, "Is every server correct? (yes/no)", &["yes", "no"], "no").await?;
    (answer == "yes").then_some(()).ok_or(ErrorCode::Cancelled)
}

/// Asks for the host, security, and port of a server without a preset.
async fn ask_server(prompts: &mut dyn Prompts, name: &str, secure_default: bool, ports: [&str; 2]) -> Result<Value> {
    let server = IMAP_PROFILE.field("imap");
    let host = ask(prompts, &format!("{name} host"), |value| server.field("host").accepts(&value.into())).await?;
    // The first question of the IMAP server is labelled without its protocol.
    let label = if name == "IMAP" { "Security (tls/starttls)" } else { "SMTP security (tls/starttls)" };
    let default = if secure_default { "tls" } else { "starttls" };
    let secure = choose(prompts, label, &["tls", "starttls"], default).await? == "tls";
    let number = |value: &str| super::args::integer(value).ok();
    let valid = |value: &str| number(value).is_some_and(|port| server.field("port").accepts(&port.into()));
    let default = Some(if secure { ports[0] } else { ports[1] });
    let question = Question { default, valid: Some(&valid), ..Default::default() };
    let port = prompts.ask(&format!("{name} port"), question).await?;
    Ok(json!({ "host": host, "port": number(&port), "secure": secure }))
}

pub struct Setup<'a> {
    pub accounts: &'a AccountService,
    pub cancel: &'a CancellationToken,
    /// Bounds verification and saving. Human input has no deadline.
    pub timeout_ms: u64,
    pub keychain: bool,
    pub enable_send: bool,
}
pub async fn guided_setup<P: Prompts>(setup: Setup<'_>, open: impl FnOnce() -> Result<P>) -> Result<Value> {
    let Setup { accounts, cancel, timeout_ms, keychain, enable_send } = setup;
    // Detects legacy and invalid stores and duplicate IDs before collecting any credential.
    let existing = begin(cancel, timeout_ms, MAX_TIMEOUT_MS)?.run(async { accounts.list() }).await?;
    // Raw mode lasts until the end, so pasted input cannot echo while a secret is in use.
    let mut terminal = open()?;
    let prompts: &mut dyn Prompts = &mut terminal;
    prompts.write("Set up read access over IMAP. Nothing is saved until authentication succeeds.\n");
    let unused = |id: &str| ACCOUNT_ID.accepts(&id.into()) && !existing.iter().any(|account| account["id"] == *id);
    let id = ask(prompts, "Account ID", unused).await?;
    let email = ask(prompts, "Email address", |value| ACCOUNT_SUMMARY.field("email").accepts(&value.into())).await?;
    let suggested = match Provider::detect(&email) {
        Provider::Gmail => "gmail",
        Provider::Yahoo => "yahoo",
        _ => "custom",
    };
    prompts.write("Presets require password/app-password IMAP access. OAuth is not implemented; Outlook.com/Microsoft 365 OAuth accounts are not supported.\n");
    let providers = ["gmail", "yahoo", "custom"];
    let preset = match &*choose(prompts, "Provider (gmail/yahoo/custom)", &providers, suggested).await? {
        "gmail" => {
            prompts.write("Gmail: use an app password with 2-Step Verification, if your account policy permits it.\n");
            Provider::Gmail.preset()
        }
        "yahoo" => {
            prompts.write("Yahoo: use a generated app password.\n");
            Provider::Yahoo.preset()
        }
        _ => None,
    };
    let imap = match &preset {
        Some(preset) => json!(preset.imap),
        None => ask_server(prompts, "IMAP", true, ["993", "143"]).await?,
    };
    let (sources, explanation): (&[&str], _) = if keychain {
        (&["env", "keychain", "new-keychain"], "env uses an exported variable named DISPATCH_*; keychain uses an existing item stored under the service dispatch.v2; new-keychain stores a masked password in a new item. Keychain requires the native helper.\n")
    } else {
        (&["env"], "Use an exported environment variable named DISPATCH_* containing the password/app password. Keychain is available only on macOS.\n")
    };
    prompts.write(explanation);
    let mut credential = None;
    let item = |account: String| json!({ "kind": "keychain", "service": "dispatch.v2", "account": account });
    let source = choose(prompts, &format!("Credential source ({})", sources.join("/")), sources, "env").await?;
    let secret_ref = match &*source {
        "env" => {
            let variable = |name: &str| json!({ "kind": "env", "name": name });
            let valid = |name: &str| name.starts_with("DISPATCH_") && SECRET_REF.accepts(&variable(name));
            variable(&ask(prompts, "Environment variable name", valid).await?)
        }
        "keychain" => item(ask(prompts, "Keychain account", |_| true).await?),
        _ => {
            let question = Question { secret: true, ..Default::default() };
            let password = prompts.ask("Password/app password (masked)", question).await?;
            credential = Some(SecretValue::new(&**password)?);
            item(format!("{id}.{}", random_uuid()))
        }
    };
    let auth = json!({ "kind": "password", "secretRef": secret_ref });
    let mut config = json!({ "id": id, "email": email,
        "retrieval": { "backend": "imap", "imap": imap, "auth": auth } });
    if enable_send {
        let smtp = match &preset {
            Some(preset) => json!(preset.smtp),
            None => ask_server(prompts, "SMTP", false, ["465", "587"]).await?,
        };
        let host = smtp["host"].as_str().unwrap_or_default();
        prompts.write(&format!("SMTP uses {host} and the selected credential.\n"));
        let split = |value: &str| -> Value { value.split(',').map(str::trim).collect() };
        let valid = |value: &str| ALLOWED_FROM.accepts(&split(value));
        let question = Question { default: Some(&email), valid: Some(&valid), ..Default::default() };
        let senders = prompts.ask("Allowed From addresses (comma-separated)", question).await?;
        config["capabilities"] = json!(["read", "send"]);
        config["submission"] = json!({ "backend": "smtp", "smtp": smtp, "auth": auth, "allowedFrom": split(&senders) });
    }
    let input = json!({ "config": config, "timeoutMs": timeout_ms });
    let parsed = ACCOUNT_ADD_INPUT.parse(&input).map_err(|_| ErrorCode::InvalidConfig)?;
    if cancel.is_cancelled() {
        return Err(ErrorCode::Cancelled);
    }
    prompts.write(if enable_send {
        "Verifying IMAP and SMTP authentication...\n"
    } else {
        "Verifying read access and saving the account...\n"
    });
    let (cancel, timeout_ms) = (cancel.clone(), Some(timeout_ms));
    let options = AdminOptions { cancel, timeout_ms, operator_present: true, credential };
    accounts.provision(&parsed["config"], &options).await
}
