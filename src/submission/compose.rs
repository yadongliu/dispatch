//! Prepares the exact message that will be sent, so that it can be reviewed first.

use super::journal::sha256_hex;
use super::schemas::{strings, validate_outgoing_message};
use crate::accounts::model::{Account, Capability};
use crate::config::files::random_uuid;
use crate::retrieval::errors::{ErrorCode, Result};
use crate::retrieval::schemas::limits;
use serde_json::{json, Value};
use std::collections::HashSet;

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().map(|(key, value)| (key.clone(), sorted(value))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().collect())
        }
        Value::Array(items) => items.iter().map(sorted).collect(),
        value => value.clone(),
    }
}
/// The same for equal values, whatever the order of their fields.
pub fn digest(value: &Value) -> String {
    sha256_hex(sorted(value).to_string().as_bytes())
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}
fn allowed_from(account: &Account) -> &[String] {
    account.submission.as_ref().map_or(&[], |profile| &profile.policy().allowed_from)
}
/// Sending needs the capability and a listed sender. A message may be prepared without either.
pub fn assert_sender(account: &Account, from: &str, sending: bool) -> Result<()> {
    if sending && !account.can(Capability::Send) {
        return Err(ErrorCode::CapabilityDisabled);
    }
    let listed = allowed_from(account).iter().any(|address| same(address, from));
    (listed || (!sending && same(&account.email, from))).then_some(()).ok_or(ErrorCode::SenderNotAllowed)
}

/// Addresses not seen before, which are then remembered.
fn unique<'a>(seen: &mut HashSet<String>, addresses: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    addresses.into_iter().filter(|address| seen.insert(address.to_lowercase())).collect()
}
pub fn prepare(account: &Account, message: &Value, in_reply_to: Option<&str>, references: &[&str]) -> Result<Value> {
    let message = validate_outgoing_message(message, false)?;
    let from = message["from"].as_str().unwrap_or(&account.email).to_owned();
    assert_sender(account, &from, false)?;
    let mut content = message.clone();
    let mut seen = HashSet::new();
    for key in ["to", "cc", "bcc"] {
        content[key] = unique(&mut seen, strings(&message, &[key])).into();
    }
    let domain = from.split('@').nth(1).unwrap_or_default();
    content["schemaVersion"] = 1.into();
    content["kind"] = "prepared".into();
    content["messageId"] = format!("<{}@{domain}>", random_uuid()).into();
    content["from"] = from.into();
    content["account"] = account.id.as_str().into();
    content["inReplyTo"] = in_reply_to.into();
    content["references"] = references.into();
    content["contentHash"] = digest(&content).into();
    validate_outgoing_message(&content, true)?;
    // Leaves room for the envelope around it.
    if content.to_string().len() + 100 > limits::RESULT_BYTES {
        return Err(ErrorCode::BudgetExceeded);
    }
    Ok(content)
}

/// `original` is the metadata of the message being answered.
pub fn prepare_reply(account: &Account, input: &Value, original: &Value) -> Result<Value> {
    let people = |key: &str| -> Vec<&str> {
        original[key].as_array().into_iter().flatten().filter_map(|person| person["address"].as_str()).collect()
    };
    let reply_to = people("replyTo");
    let targets = if reply_to.is_empty() { people("from") } else { reply_to };
    let mut seen: HashSet<String> =
        allowed_from(account).iter().chain([&account.email]).map(|address| address.to_lowercase()).collect();
    let reply_all = input["replyAll"] == true;
    let given = |key: &str| input[key].is_array().then(|| strings(input, &[key]));
    let to = given("to").unwrap_or_else(|| if reply_all { unique(&mut seen, targets) } else { targets });
    let mut everyone = || unique(&mut seen, people("to").into_iter().chain(people("cc")));
    let cc = given("cc").unwrap_or_else(|| if reply_all { everyone() } else { vec![] });
    let subject = match input["subject"].as_str() {
        Some(subject) => subject.to_owned(),
        None => {
            let subject = original["subject"].as_str().unwrap_or_default();
            let answered = subject.get(..3).is_some_and(|start| start.eq_ignore_ascii_case("re:"));
            if answered {
                subject.to_owned()
            } else {
                format!("Re: {subject}")
            }
        }
    };
    let parent = original["messageId"].as_str();
    let mut known = HashSet::new();
    let mut references = strings(original, &["references"]);
    references.extend(parent.filter(|id| !id.is_empty()));
    references.retain(|id| known.insert(*id));
    let from = input["from"].as_str().unwrap_or(&account.email);
    let message = json!({ "from": from, "to": to, "cc": cc, "bcc": given("bcc").unwrap_or_default(), "body": input["body"],
        "subject": subject });
    prepare(account, &message, parent, &references)
}
