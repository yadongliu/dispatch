//! The operator's limits on who may be written to, and how much may be sent.

use super::journal::time_of;
use crate::accounts::model::Policy;
use crate::retrieval::errors::{ErrorCode, Result};
use serde_json::Value;
use std::collections::HashSet;

const HOUR_MS: i64 = 60 * 60 * 1000;
pub const WINDOW_MS: i64 = 24 * HOUR_MS;

/// Entries are exact addresses or @domain. A domain entry does not cover its subdomains.
pub fn assert_recipients(policy: &Policy, recipients: &[&str]) -> Result<()> {
    let Some(allowed) = &policy.allowed_recipients else { return Ok(()) };
    let allowed: HashSet<String> = allowed.iter().map(|entry| entry.to_lowercase()).collect();
    let permitted = recipients.iter().all(|recipient| {
        let address = recipient.to_lowercase();
        allowed.contains(&address) || address.rfind('@').is_some_and(|at| allowed.contains(&address[at..]))
    });
    permitted.then_some(()).ok_or(ErrorCode::PolicyDenied)
}

/// Recipients the provider may have delivered to. Unresolved requests count in full.
fn possibly_sent(record: &Value) -> usize {
    let count = |list: &Value| list.as_array().map_or(0, Vec::len);
    if record["state"] == "in_flight" {
        count(&record["recipients"])
    } else {
        count(&record["receipt"]["accepted"]) + count(&record["receipt"]["unknown"])
    }
}

/// What a request would add to the totals.
#[derive(Clone, Copy, Default)]
pub struct Volume {
    pub messages: usize,
    pub recipients: usize,
}
/// Rolling limits. A record dated in the future, after a clock change, still counts.
pub fn assert_volume(policy: &Policy, records: &[Value], next: Volume, now: i64) -> Result<()> {
    let Some(limits) = &policy.limits else { return Ok(()) };
    let Volume { mut messages, mut recipients } = next;
    for record in records {
        let (count, age) = (possibly_sent(record), now - time_of(record, "startedAt"));
        if count > 0 && age < HOUR_MS {
            messages += 1;
        }
        if age < WINDOW_MS {
            recipients += count;
        }
    }
    let within = limits.messages_per_hour.is_none_or(|most| messages <= most)
        && limits.recipients_per_day.is_none_or(|most| recipients <= most);
    within.then_some(()).ok_or(ErrorCode::PolicyDenied)
}
