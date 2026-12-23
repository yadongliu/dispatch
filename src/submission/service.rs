//! Sends one message per request ID. The claim is on disk before anything is sent, and a request
//! whose outcome is unknown is never repeated.

use super::compose::{assert_sender, digest, prepare, prepare_reply};
use super::gateway::{Attempt, ProviderTransport, SubmissionTransport};
use super::journal::{uncertain, AccountHistory, ExecutionJournal, FileExecutionJournal};
use super::policy::{assert_recipients, assert_volume, Volume, WINDOW_MS};
use super::schemas::*;
use crate::accounts::model::{Account, Capability};
use crate::config::files::Owner;
use crate::config::AccountConfigRepository;
use crate::js::date;
use crate::operation::{begin, CancellationToken, Context, MAX_TIMEOUT_MS};
use crate::retrieval::errors::{failure, ErrorCode, Result};
use crate::retrieval::identifiers::decode_retrieval_reference;
use crate::retrieval::schemas::{success, validate};
use crate::retrieval::RetrievalService;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

/// Reads the message that a reply answers.
#[async_trait(?Send)]
pub trait MessageSource {
    async fn get(&self, input: &Value, cancel: &CancellationToken) -> Value;
}
#[async_trait(?Send)]
impl MessageSource for RetrievalService {
    async fn get(&self, input: &Value, cancel: &CancellationToken) -> Value {
        RetrievalService::get(self, input, cancel).await
    }
}

pub struct SubmissionService {
    repository: AccountConfigRepository,
    transport: Rc<dyn SubmissionTransport>,
    journal: Rc<dyn ExecutionJournal>,
    source: Box<dyn MessageSource>,
}

/// What the caller asked for, before the message is known.
struct Request<'a> {
    account: &'a str,
    id: &'a str,
    hash: String,
}

fn result(receipt: &Value, cancelled: bool) -> Value {
    let code = match receipt["outcome"].as_str().unwrap_or_default() {
        "accepted" => return success(receipt.clone()),
        _ if cancelled => ErrorCode::Cancelled,
        "partial" => ErrorCode::SubmissionPartial,
        "rejected" => ErrorCode::SubmissionRejected,
        _ => ErrorCode::SubmissionUnknown,
    };
    let mut result = failure(code);
    result["error"]["retryable"] = false.into();
    result["error"]["details"] = json!({ "submission": receipt });
    result
}
fn duplicate(record: &Value, hash: &str) -> Result<Value> {
    if record["requestHash"] != *hash {
        return Err(ErrorCode::RequestIdConflict);
    }
    if record["state"] == "in_flight" {
        return Err(ErrorCode::RequestInProgress);
    }
    Ok(result(&record["receipt"], false))
}
/// Checks that a receipt is about this claim and accounts for every recipient.
fn checked(receipt: &Value, claim: &Value) -> Result<Value> {
    let receipt = validate_submission_receipt(receipt)?;
    let lowercase = |values: Vec<&str>| values.into_iter().map(str::to_lowercase).collect::<HashSet<_>>();
    let observed = strings(&receipt, &["accepted", "rejected", "unknown"]);
    let recipients = strings(claim, &["recipients"]);
    let same = ["account", "requestId", "messageId", "startedAt"].iter().all(|key| receipt[*key] == claim[*key]);
    if !same || observed.len() != recipients.len() || lowercase(observed) != lowercase(recipients) {
        return Err(ErrorCode::InvalidPayload);
    }
    Ok(receipt)
}
/// The message as it was reviewed. Any change since then is refused.
fn reviewed(account: &Account, message: &Value) -> Result<Value> {
    validate_outgoing_message(message, true)?;
    let mut content = message.clone();
    let hash = content.as_object_mut().and_then(|fields| fields.shift_remove("contentHash"));
    let addresses = strings(message, &["to", "cc", "bcc"]);
    let unique: HashSet<_> = addresses.iter().map(|address| address.to_lowercase()).collect();
    if message["account"] != *account.id || hash != Some(digest(&content).into()) || unique.len() != addresses.len() {
        return Err(ErrorCode::InvalidPayload);
    }
    Ok(message.clone())
}
fn text<'a>(request: &'a Value, key: &str) -> &'a str {
    request[key].as_str().unwrap_or_default()
}
fn start(request: &Value, cancel: &CancellationToken) -> Result<Context> {
    begin(cancel, request["timeoutMs"].as_u64().unwrap_or_default(), submission_limits::TIMEOUT_MAX as u64)
}

impl SubmissionService {
    pub fn new(repository: AccountConfigRepository) -> Self {
        Self::with_transport(repository, Rc::new(ProviderTransport::default()))
    }
    pub fn with_transport(repository: AccountConfigRepository, transport: Rc<dyn SubmissionTransport>) -> Self {
        let journal = Rc::new(FileExecutionJournal::new(&repository.root));
        let source = Box::new(RetrievalService::new(repository.clone()));
        Self::with(repository, transport, journal, source)
    }
    pub fn with(
        repository: AccountConfigRepository,
        transport: Rc<dyn SubmissionTransport>,
        journal: Rc<dyn ExecutionJournal>,
        source: Box<dyn MessageSource>,
    ) -> Self {
        Self { repository, transport, journal, source }
    }
    fn find(&self, id: &str) -> Result<Option<Account>> {
        Ok(self.repository.read()?.find(id).cloned())
    }
    fn account(&self, id: &str) -> Result<Account> {
        self.find(id)?.ok_or(ErrorCode::AccountNotConfigured)
    }
    /// Records outlive their account: an ID that is no longer configured still finds its own.
    fn history(&self, id: &str) -> Result<AccountHistory> {
        let history = self.find(id)?.map_or_else(|| id.to_owned(), |account| account.history_key().to_owned());
        Ok(AccountHistory { journal: self.journal.clone(), account: id.to_owned(), history })
    }

    pub async fn show(&self, input: &Value) -> Result<Value> {
        let request = validate(&REQUEST_SHOW_INPUT, input)?;
        let history = self.history(text(&request, "account"))?;
        history.get(text(&request, "requestId")).await?.map(success).ok_or(ErrorCode::RequestNotFound)
    }
    pub async fn prepare(&self, input: &Value, cancel: &CancellationToken) -> Result<Value> {
        let request = validate(&PREPARE_INPUT, input)?;
        start(&request, cancel)?.check()?;
        let account = self.account(text(&request, "account"))?;
        Ok(success(prepare(&account, &request["message"], None, &[])?))
    }
    pub async fn send(&self, input: &Value, cancel: &CancellationToken) -> Result<Value> {
        let request = validate(&SEND_INPUT, input)?;
        let context = start(&request, cancel)?;
        let message = &request["message"];
        let compose = async |account: &Account| match message.get("kind") {
            Some(_) => reviewed(account, message),
            None => prepare(account, message, None, &[]),
        };
        let hash = digest(&json!({ "send": message }));
        let target = Request { account: text(&request, "account"), id: text(&request, "requestId"), hash };
        self.execute(target, &context, compose).await
    }
    pub async fn reply(&self, input: &Value, cancel: &CancellationToken) -> Result<Value> {
        let request = validate(&REPLY_INPUT, input)?;
        let (id, message) = (&request["id"], &request["message"]);
        let account = text(&request, "account");
        decode_retrieval_reference(text(&request, "id"), account)?;
        let context = start(&request, cancel)?;
        let compose = async |current: &Account| {
            let timeout = (context.remaining().as_millis() as u64).clamp(1, MAX_TIMEOUT_MS);
            let input = json!({ "account": account, "id": id, "body": "none", "timeoutMs": timeout });
            let original = self.source.get(&input, &context.cancel).await;
            if original["ok"] != true {
                let code = original["error"]["code"].as_str().and_then(ErrorCode::parse);
                return Err(code.unwrap_or(ErrorCode::InternalError));
            }
            prepare_reply(current, message, &original["data"]["message"])
        };
        if request["prepareOnly"] == true {
            let prepared = context.run(async { compose(&self.account(account)?).await }).await?;
            let mut result = success(prepared);
            result["meta"]["contentTrust"] = "untrusted-mailbox".into();
            return Ok(result);
        }
        let hash = digest(&json!({ "reply": message, "id": id }));
        self.execute(Request { account, id: text(&request, "requestId"), hash }, &context, compose).await
    }

    async fn check_volume(&self, account: &Account, history: &AccountHistory, next: Volume) -> Result<()> {
        let Some(policy) = account.submission.as_ref().map(|profile| profile.policy()) else { return Ok(()) };
        if policy.limits.is_none() {
            return Ok(());
        }
        let now = date::now();
        assert_volume(policy, &history.since(now - WINDOW_MS).await?, next, now)
    }
    async fn execute(
        &self,
        request: Request<'_>,
        context: &Context,
        compose: impl AsyncFnOnce(&Account) -> Result<Value>,
    ) -> Result<Value> {
        if let Some(existing) = context.run(async { self.history(request.account)?.get(request.id).await }).await? {
            return duplicate(&existing, &request.hash);
        }
        let account = self.account(request.account)?;
        let profile = account.submission.as_ref().filter(|_| account.can(Capability::Send));
        let profile = profile.ok_or(ErrorCode::CapabilityDisabled)?;
        let history = self.history(request.account)?;
        let message = context.run(compose(&account)).await?;
        let from = text(&message, "from");
        assert_sender(&account, from, true)?;
        let recipients = strings(&message, &["to", "cc", "bcc"]);
        assert_recipients(profile.policy(), &recipients)?;
        let next = Volume { messages: 1, recipients: recipients.len() };
        context.run(self.check_volume(&account, &history, next)).await?;
        let mut gateway = self.transport.open(&account, context).await?;
        let owner = Owner::begin();

        // Signing in may take time, so the profile is read again before the claim.
        context.check()?;
        let current = self.account(request.account)?;
        assert_sender(&current, from, true)?;
        let unchanged = current.history_key() == account.history_key()
            && current.email == account.email
            && current.submission == account.submission;
        if !unchanged || history.history != account.history_key() {
            return Err(ErrorCode::InvalidConfig);
        }
        let started_at = date::to_iso(date::now());
        let claim = json!({ "schemaVersion": 1, "state": "in_flight", "account": account.id, "requestId": request.id,
            "requestHash": request.hash, "contentHash": message["contentHash"], "from": from, "messageId": message["messageId"],
            "transport": profile.backend(), "startedAt": started_at, "updatedAt": started_at, "recipients": recipients,
            "ownerId": owner.id });
        let won = history.claim(&claim).await?;
        if !won.claimed {
            return duplicate(&won.record, &request.hash);
        }

        let attempted = Cell::new(false);
        let send = async {
            // Other processes may have claimed since the first check. This claim is now visible to
            // them, so racing requests can be denied but never exceed a limit.
            context.run(self.check_volume(&account, &history, Volume::default())).await?;
            let attempt = Attempt { account: &account.id, request_id: request.id, started_at: &started_at };
            let submit = async {
                attempted.set(true);
                gateway.submit(&message, &attempt).await
            };
            checked(&context.run(submit).await?, &claim)
        };
        let (receipt, not_sent) = match send.await {
            Ok(receipt) => (receipt, None),
            Err(_) if attempted.get() => (uncertain(&claim)["receipt"].take(), None),
            Err(code) => {
                let mut receipt = uncertain(&claim)["receipt"].take();
                receipt["outcome"] = "rejected".into();
                receipt["rejected"] = receipt["unknown"].take();
                receipt["unknown"] = json!([]);
                (receipt, Some(code))
            }
        };
        let mut done = uncertain(&claim);
        done["updatedAt"] = receipt["completedAt"].clone();
        done["receipt"] = receipt.clone();
        if history.complete(&done, &owner.id).await.is_err() {
            let mut unknown = uncertain(&claim);
            // Without either record, the claim alone still prevents another attempt.
            let _ = history.complete(&unknown, &owner.id).await;
            return Ok(result(&unknown["receipt"].take(), false));
        }
        if let Some(code) = not_sent {
            return Err(code);
        }
        let cancelled = receipt["outcome"] == "unknown" && context.cancel.is_cancelled();
        Ok(result(&receipt, cancelled))
    }
}
