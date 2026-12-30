//! Output for people. Mailbox fields are untrusted terminal text; JSON output keeps the original values.

use super::Action;
use serde_json::Value;

/// DEL, C1 controls, and every bidirectional control.
fn is_unsafe(c: char) -> bool {
    matches!(c, '\u{7f}'..='\u{9f}' | '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
fn escape(text: &str, escaped: impl Fn(char) -> bool) -> String {
    let mut output = String::with_capacity(text.len());
    for c in text.chars() {
        if escaped(c) {
            output.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            output.push(c);
        }
    }
    output
}
pub fn safe_text(text: &str) -> String {
    escape(text, |c| c < ' ' || is_unsafe(c))
}
fn safe(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => safe_text(text),
        value => safe_text(&value.to_string()),
    }
}
/// JSON escapes only C0. The rest can occur only inside strings, so the result is still equivalent JSON.
fn safe_json(value: &Value) -> String {
    escape(&serde_json::to_string_pretty(value).unwrap_or_default(), is_unsafe) + "\n"
}
fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}
fn joined(value: &Value, item: impl Fn(&Value) -> String, separator: &str, none: &str) -> String {
    let text = items(value).iter().map(item).collect::<Vec<_>>().join(separator);
    if text.is_empty() {
        none.into()
    } else {
        text
    }
}

fn account(account: &Value) -> String {
    let mut access: Vec<&str> = items(&account["capabilities"]).iter().filter_map(Value::as_str).collect();
    for (grant, name) in [("allowMoves", "archive/trash"), ("allowReadStatus", "mark-read/unread")] {
        if account[grant] == true {
            access.push(name);
        }
    }
    format!("{}  {}  [{}]", safe(&account["id"]), safe(&account["email"]), access.join(", "))
}
fn metadata(message: &Value) -> String {
    let mut text = format!(
        "ID: {}\nFolder: {}\nFrom: {}\nSubject: {}\nReceived: {}",
        safe(&message["id"]),
        safe(&message["folder"]),
        joined(&message["from"], |from| safe(&from["address"]), ", ", ""),
        safe(&message["subject"]),
        safe(&message["receivedAt"])
    );
    if let Some(preview) = message.get("preview") {
        let truncated = if preview["truncated"] == true { " (truncated)" } else { "" };
        text.push_str(&format!("\nPreview{truncated}: {}", safe(&preview["text"])));
    }
    text
}

fn guidance(action: Option<Action>, code: &str) -> &'static str {
    match code {
        "ACCOUNT_NOT_CONFIGURED" => "Use dispatch account add --config account.json --non-interactive to provision an account.\n",
        // Mounted files name their own servers, so bind-secret cannot approve one.
        #[cfg(target_os = "linux")]
        "AUTH_REQUIRED" => "Supply the configured credential, then run dispatch account test --account <id>. Variables must be named DISPATCH_*. On Linux, Keychain references are read from the file dispatch.v2.<account> in $CREDENTIALS_DIRECTORY or /run/secrets. Its first line must be dispatch.binding.v1 followed by this server, such as imap:imap.example.com:993.\n",
        #[cfg(not(target_os = "linux"))]
        "AUTH_REQUIRED" => "Supply the configured credential, then run dispatch account test --account <id>. Variables must be named DISPATCH_*. Keychain items must use the service dispatch.v2 and be approved for this server: run dispatch account bind-secret --account <id> in a terminal.\n",
        "AUTH_FAILED" => "Check the configured credential, then run dispatch account test --account <id>.\n",
        "CONFIG_MIGRATION_REQUIRED" => "This directory holds a legacy TUI config. Its config.json stores account passwords base64-encoded, which anyone who can read the file can decode. Dispatch does not import or delete it. Revoke and replace those app passwords, then delete config.json and the accounts/ folder of old triage data. Choose a fresh --config-dir and provision a v2 account.\n",
        "POLICY_DENIED" => "The account owner limits who this account may write to or how much it may send. Nothing was sent. Only the owner can change the policy, with dispatch account update --config in a terminal.\n",
        "INTERACTIVE_REQUIRED" => "Run this command yourself in a terminal, without --json or --non-interactive. Unattended callers can only revoke access, or import a read-only account (dispatch account add --config account.json).\n",
        // The code alone does not say which of the two IDs is at fault.
        "INVALID_ARGUMENT" if action == Some(Action::AccountRename) => "The new ID must differ from the old one and from every other account. It starts with a letter or number and uses at most 128 letters, numbers, dots, underscores, and hyphens.\n",
        _ => "",
    }
}

/// `action` is none for help, and for arguments that name no command.
pub fn render(action: Option<Action>, result: &Value) -> String {
    let error = &result["error"];
    if let Some(code) = error["code"].as_str() {
        let details = error.get("details").map(safe_json).unwrap_or_default();
        let message = error["message"].as_str().unwrap_or_default();
        return format!("{details}{code}: {message}\n{}", guidance(action, code));
    }
    let data = &result["data"];
    let Some(action) = action else { return data["help"].as_str().unwrap_or_default().into() };
    let mut output = match action {
        Action::Schema | Action::Prepare | Action::Send | Action::Reply | Action::RequestShow => {
            return safe_json(data)
        }
        Action::AccountList => joined(data, account, "\n", "No accounts configured."),
        Action::AccountUpdate | Action::AccountShow => account(data),
        Action::AccountBindSecret => format!("Credential approved: {}", account(data)),
        Action::AccountRename => format!("Renamed: {}", account(data)),
        Action::AccountAdd => format!("Added {}", account(data)),
        Action::AccountTest => format!("Connection verified: {}", account(data)),
        Action::FolderList => joined(data, |folder| safe(&folder["path"]), "\n", "No folders."),
        Action::Search => {
            let mut output = joined(&data["messages"], metadata, "\n\n", "No matching messages.");
            if data["hasMore"] == true {
                output.push_str(&format!("\nNext cursor: {}", safe(&data["nextCursor"])));
            }
            output
        }
        Action::Move(_) => {
            let mut output = format!("Destination: {}", safe(&data["folder"]));
            if !data["destinationId"].is_null() {
                output.push_str(&format!("\nID: {}", safe(&data["destinationId"])));
            }
            output
        }
        Action::Mark { .. } => {
            let status = if data["read"] == true { "read" } else { "unread" };
            format!("Marked {status}: {}", safe(&data["id"]))
        }
        Action::Get => {
            let (body, mut output) = (&data["body"], metadata(&data["message"]));
            if !body.is_null() {
                let truncated = if body["truncated"] == true { ", truncated" } else { "" };
                let (format, bytes, content) = (safe(&body["format"]), &body["bytes"], safe(&body["content"]));
                output.push_str(&format!("\n\nBody ({format}, {bytes} bytes{truncated}):\n{content}"));
            }
            output
        }
    };
    if result["meta"]["partial"] == true {
        output.push_str("\nPartial result:");
        for warning in items(&result["meta"]["warnings"]) {
            output.push_str(&format!("\n{}: {}", safe(&warning["code"]), safe(&warning["id"])));
        }
    }
    output + "\n"
}
