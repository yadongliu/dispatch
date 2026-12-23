//! Read-only Gmail retrieval over its REST API.

use super::body::BodyError;
use super::errors::{ErrorCode, Result};
use super::gateway::{BodyFormat, Budgets, GetRequest, RetrievalGateway};
use super::gmail_client::{GmailClient, Meaning, MESSAGE};
use super::gmail_message::{fetch, read_body};
use super::identifiers::{
    decode_retrieval_reference, encode_gmail_cursor, encode_gmail_reference, Continuation, RetrievalReference,
    SearchRequest, GMAIL_MESSAGE_ID,
};
use super::imap_metadata::matches_query;
use super::schemas::mailbox_result;
use crate::accounts::model::{Account, Capability, RetrievalProfile};
use crate::http::{Http, HttpsClient};
use crate::js::date_parser;
use crate::operation::Context;
use crate::schema::js_length;
use crate::secrets::{ReferenceSecretStore, SecretStore};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone)]
pub struct GmailOptions {
    pub secrets: Rc<dyn SecretStore>,
    pub http: Rc<dyn Http>,
}
impl Default for GmailOptions {
    fn default() -> Self {
        Self { secrets: Rc::new(ReferenceSecretStore::default()), http: Rc::new(HttpsClient::default()) }
    }
}

pub struct GmailGateway {
    account: Account,
    options: GmailOptions,
}

enum Read {
    Match(Value),
    Excluded,
    Warning(Value),
}

/// Runs a task for each index, four at a time. After a failure no new task starts, and those already
/// running finish, so a caller that reads the results in order sees what a sequential loop would.
///
/// Each message read costs 5 of the 250 quota units a second that Gmail allows a user. Four at a
/// time stay within that when a read takes 80 ms or more.
async fn four_at_a_time<T>(count: usize, task: impl AsyncFn(usize) -> Result<T>) -> Vec<Result<T>> {
    let results: Vec<RefCell<Option<Result<T>>>> = (0..count).map(|_| RefCell::new(None)).collect();
    let (next, failed) = (Cell::new(0), Cell::new(false));
    let worker = || async {
        while !failed.get() && next.get() < count {
            let index = next.replace(next.get() + 1);
            let result = task(index).await;
            failed.set(failed.get() || result.is_err());
            results[index].replace(Some(result));
        }
    };
    tokio::join!(worker(), worker(), worker(), worker());
    results.into_iter().map_while(RefCell::into_inner).collect()
}

fn time(query: &super::identifiers::Query, key: &str) -> Option<i64> {
    date_parser::parse(query.get(key)?.as_str()?)
}
/// The filters that Gmail applies. It counts in whole seconds, so these let slightly more through.
fn terms(request: &SearchRequest) -> String {
    let mut terms = vec![];
    if let Some(since) = time(&request.query, "since") {
        terms.push(format!("after:{}", since.div_euclid(1000) - 1));
    }
    if let Some(before) = time(&request.query, "before") {
        terms.push(format!("before:{}", (before + 999).div_euclid(1000)));
    }
    if let Some(unread) = request.query.get("unread").and_then(Value::as_bool) {
        terms.push(if unread { "is:unread" } else { "is:read" }.into());
    }
    terms.join(" ")
}
/// Message IDs of one page, and the token of the next.
fn listed(response: &Value, count: usize) -> Option<(Vec<String>, Option<String>)> {
    let ids = match response.get("messages") {
        Some(messages) => {
            let id = |message: &Value| Some(GMAIL_MESSAGE_ID.parse(&message["id"]).ok()?.as_str()?.to_owned());
            messages.as_array()?.iter().map(id).collect::<Option<Vec<_>>>()?
        }
        None => vec![],
    };
    let token = match response.get("nextPageToken") {
        Some(token) => Some(token.as_str().filter(|token| !token.is_empty())?.to_owned()),
        None => None,
    };
    (response.is_object() && ids.len() <= count).then_some((ids, token))
}

impl GmailGateway {
    pub fn new(account: &Account, options: GmailOptions) -> Self {
        Self { account: account.clone(), options }
    }
    async fn connect<'a>(&'a self, context: &'a Context, budgets: &Budgets) -> Result<GmailClient<'a>> {
        budgets.check()?;
        context.check()?;
        let Some(RetrievalProfile::Gmail { auth }) = &self.account.retrieval else {
            return Err(ErrorCode::CapabilityDisabled);
        };
        if !self.account.can(Capability::Read) {
            return Err(ErrorCode::CapabilityDisabled);
        }
        let GmailOptions { secrets, http } = &self.options;
        let (email, reference) = (&self.account.email, &auth.secret_ref);
        let budget = budgets.transfer_bytes;
        GmailClient::authorize(email, context, &**http, &**secrets, reference, Capability::Read, budget).await
    }

    async fn read(
        &self,
        client: &GmailClient<'_>,
        request: &SearchRequest,
        context: &Context,
        id: &str,
    ) -> Result<Read> {
        let message = (request.account.as_str(), request.folder.as_str(), id);
        // Without a filter that Gmail cannot apply, every listed message is returned, so the body can
        // come with the metadata in one request.
        let filtered = ["from", "to", "subject"].iter().any(|key| request.query.contains_key(*key));
        let with_body = request.preview_bytes.is_some() && !filtered;
        let read = async {
            let mut found = fetch(client, message, with_body).await?;
            if !matches_query(&found.metadata, &request.query) {
                return Ok(Read::Excluded);
            }
            let Some(max_bytes) = request.preview_bytes else { return Ok(Read::Match(found.metadata)) };
            let mut metadata = found.metadata.take();
            if !with_body {
                found = fetch(client, message, true).await?;
            }
            let body = read_body(client, context, id, &found, BodyFormat::Text, max_bytes).await?;
            let text = body.map(|body| body.text);
            let (content, truncated) = text.map_or((String::new(), false), |text| (text.content, text.truncated));
            metadata["preview"] = json!({ "text": content, "bytes": content.len(), "truncated": truncated });
            Ok(Read::Match(metadata))
        };
        let code = match read.await {
            Ok(read) => return Ok(read),
            Err(BodyError::Missing | BodyError::Code(ErrorCode::MessageNotFound)) => "MESSAGE_NOT_FOUND",
            Err(BodyError::Unreadable | BodyError::Code(ErrorCode::InvalidPayload)) => "MESSAGE_PARSE_FAILED",
            Err(BodyError::Code(code)) => return Err(code),
        };
        let reference = encode_gmail_reference(&request.account, &request.folder, id)?;
        Ok(Read::Warning(json!({ "id": reference, "code": code })))
    }
    async fn page(&self, request: &SearchRequest, context: &Context, budgets: &Budgets) -> Result<Value> {
        let token = match &request.continuation {
            _ if request.account != self.account.id => return Err(ErrorCode::InvalidCursor),
            Some(Continuation::Imap(_)) => return Err(ErrorCode::InvalidCursor),
            Some(Continuation::Gmail(cursor)) => Some(cursor.page_token.as_str()),
            None => None,
        };
        let client = self.connect(context, budgets).await?;
        let count = request.limit.min(budgets.scanned_candidates);
        let (max_results, terms) = (count.to_string(), terms(request));
        let mut params =
            vec![("labelIds", request.folder.as_str()), ("includeSpamTrash", "true"), ("maxResults", &max_results)];
        if !terms.is_empty() {
            params.push(("q", &terms));
        }
        params.extend(token.map(|token| ("pageToken", token)));
        let not_found = ErrorCode::MailboxNotFound;
        let bad_request = if token.is_some() { ErrorCode::InvalidCursor } else { not_found };
        let response = client.get("messages", &params, Meaning { not_found, bad_request }).await?;
        let (ids, next) = listed(&response, count).ok_or(ErrorCode::InternalError)?;

        let reads = four_at_a_time(ids.len(), async |index| self.read(&client, request, context, &ids[index]).await);
        let (mut messages, mut warnings) = (vec![], vec![]);
        for read in reads.await {
            match read? {
                Read::Match(metadata) => messages.push(metadata),
                Read::Warning(warning) => warnings.push(warning),
                Read::Excluded => {}
            }
            budgets.check_result(&mailbox_result(messages.clone(), warnings.clone()))?;
        }
        let cursor = next.map(|token| encode_gmail_cursor(&request.account, &request.folder, &request.query, &token));
        let cursor = cursor.transpose()?;
        let data = json!({ "messages": messages, "hasMore": cursor.is_some(), "nextCursor": cursor });
        let result = mailbox_result(data, warnings);
        budgets.check_result(&result)?;
        Ok(result)
    }
    async fn message(&self, request: &GetRequest, context: &Context, budgets: &Budgets) -> Result<Value> {
        let RetrievalReference::Gmail(reference) = decode_retrieval_reference(&request.id, &self.account.id)? else {
            return Err(ErrorCode::InvalidReference);
        };
        if request.account != reference.account {
            return Err(ErrorCode::InvalidReference);
        }
        let client = self.connect(context, budgets).await?;
        let id = reference.message_id.as_str();
        let message = fetch(&client, (&reference.account, &reference.folder, id), request.body.is_some()).await?;
        let mut warnings = vec![];
        let body = match request.body {
            Some(format) => match read_body(&client, context, id, &message, format, request.max_bytes).await {
                Ok(body) => body.map(|body| body.to_value(format)),
                Err(BodyError::Unreadable) => {
                    warnings.push(json!({ "id": request.id, "code": "MESSAGE_PARSE_FAILED" }));
                    None
                }
                Err(BodyError::Missing) => return Err(ErrorCode::MessageNotFound),
                Err(BodyError::Code(code)) => return Err(code),
            },
            None => None,
        };
        let result = mailbox_result(json!({ "message": message.metadata, "body": body }), warnings);
        budgets.check_result(&result)?;
        Ok(result)
    }
    async fn labels(&self, context: &Context, budgets: &Budgets) -> Result<Value> {
        let client = self.connect(context, budgets).await?;
        let response = client.get("labels", &[("fields", "labels(id,name)")], MESSAGE).await?;
        let folder = |label: &Value| {
            let (id, name) = (label["id"].as_str()?, label["name"].as_str()?);
            let valid = (1..=1024).contains(&js_length(id));
            valid.then(|| json!({ "path": id, "name": name, "delimiter": null, "attributes": [] }))
        };
        let folders = match response.get("labels") {
            Some(labels) => labels.as_array().and_then(|labels| labels.iter().map(folder).collect::<Option<Vec<_>>>()),
            None => response.is_object().then(Vec::new),
        };
        let folders = folders.ok_or(ErrorCode::InternalError)?;
        if folders.len() > budgets.scanned_candidates {
            return Err(ErrorCode::BudgetExceeded);
        }
        let result = mailbox_result(folders, vec![]);
        budgets.check_result(&result)?;
        Ok(result)
    }
}

#[async_trait(?Send)]
impl RetrievalGateway for GmailGateway {
    async fn list_folders(&self, context: &Context, budgets: &Budgets) -> Result<Value> {
        context.run(self.labels(context, budgets)).await
    }
    async fn search(&self, request: &SearchRequest, context: &Context, budgets: &Budgets) -> Result<Value> {
        context.run(self.page(request, context, budgets)).await
    }
    async fn get(&self, request: &GetRequest, context: &Context, budgets: &Budgets) -> Result<Value> {
        context.run(self.message(request, context, budgets)).await
    }
}
