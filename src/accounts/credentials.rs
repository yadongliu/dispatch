//! Which Keychain items an account sends to which servers, and which changes only a person may make.

use super::model::{Account, Capability, RetrievalProfile, SecretRef, SubmissionProfile};
use crate::retrieval::errors::Result;
use crate::secrets::Destination;

/// One Keychain item and one server this account sends it to.
#[derive(Clone, Debug, PartialEq)]
pub struct CredentialUse {
    pub reference: SecretRef,
    pub destination: Destination,
}
impl CredentialUse {
    fn matches(&self, other: &Self) -> bool {
        let same_server = |left: Result<String>, right: Result<String>| left.is_ok() && left == right;
        self.reference == other.reference && same_server(self.destination.encode(), other.destination.encode())
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Profiles {
    Enabled,
    Saved,
}

/// Environment variables cannot carry a binding, so they are left out.
pub fn credential_uses(account: &Account, profiles: Profiles) -> Vec<CredentialUse> {
    let has = |capability| profiles == Profiles::Saved || account.can(capability);
    let read = account.retrieval.as_ref().filter(|_| has(Capability::Read));
    let send = account.submission.as_ref().filter(|_| has(Capability::Send));
    let read = read.map(|profile| (profile.auth(), Destination::from(profile)));
    let send = send.map(|profile| (profile.auth(), Destination::from(profile)));
    let mut uses: Vec<CredentialUse> = vec![];
    for (auth, destination) in read.into_iter().chain(send) {
        let found = CredentialUse { reference: auth.secret_ref.clone(), destination };
        let bindable = matches!(found.reference, SecretRef::Keychain { .. });
        if bindable && !uses.iter().any(|known| known.matches(&found)) {
            uses.push(found);
        }
    }
    uses
}
pub fn without_uses(uses: &[CredentialUse], known: &[CredentialUse]) -> Vec<CredentialUse> {
    uses.iter().filter(|found| !known.iter().any(|known| known.matches(found))).cloned().collect()
}
pub fn same_uses(left: &[CredentialUse], right: &[CredentialUse]) -> bool {
    without_uses(left, right).is_empty() && without_uses(right, left).is_empty()
}

fn grants(account: Option<&Account>) -> (bool, bool) {
    match account.and_then(|account| account.retrieval.as_ref()) {
        Some(RetrievalProfile::Imap(imap)) => (imap.allow_moves == Some(true), imap.allow_read_status == Some(true)),
        _ => (false, false),
    }
}
fn widens_submission(before: Option<&SubmissionProfile>, after: Option<&SubmissionProfile>) -> bool {
    let Some(after) = after else { return false };
    let Some(before) = before else { return true };
    // Everything but the sender list must be the same, and the list may only shrink.
    let split = |profile: &SubmissionProfile| {
        let mut rest = profile.clone();
        let senders = std::mem::take(&mut rest.policy_mut().allowed_from);
        (rest, senders.iter().map(|address| address.to_lowercase()).collect::<Vec<_>>())
    };
    let ((old, known), (new, senders)) = (split(before), split(after));
    old != new || senders.iter().any(|address| !known.contains(address))
}

/// Whether a change grants something the stored account does not already allow. Only an operator may
/// do that; revoking access and importing a read-only account stay available to unattended callers.
/// The secrets adapter limits which credentials an import can use.
pub fn widens_authority(before: Option<&Account>, after: &Account) -> bool {
    let held = before.map_or(&[Capability::Read][..], |account| &account.capabilities);
    let ((old_moves, old_status), (moves, status)) = (grants(before), grants(Some(after)));
    after.capabilities.iter().any(|capability| !held.contains(capability))
        || (moves && !old_moves)
        || (status && !old_status)
        || widens_submission(before.and_then(|account| account.submission.as_ref()), after.submission.as_ref())
}
