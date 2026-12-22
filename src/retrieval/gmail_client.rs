//! Gmail REST requests for one operation: one access token, one refresh, one response budget.

use crate::accounts::model::{Capability, SecretRef};
use crate::http::{encode_component, encode_form, Budget, Http, Request, Response};
use crate::operation::Context;
use crate::retrieval::errors::{ErrorCode, Result};
use crate::secrets::{Destination, SecretContext, SecretStore, GMAIL_TOKEN_HOST};
use serde::Deserialize;
use serde_json::{json, Value};
use std::cell::{OnceCell, RefCell};

const READ_SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";
const SEND_SCOPE: &str = "https://www.googleapis.com/auth/gmail.send";

#[derive(Deserialize)]
struct Grant {
    client_id: String,
    client_secret: String,
    refresh_token: String,
}
#[derive(Deserialize)]
struct Token {
    access_token: String,
    token_type: String,
    scope: String,
}

enum Failure {
    /// The access token was refused. One refresh may fix it.
    Expired,
    Code(ErrorCode),
}
impl From<ErrorCode> for Failure {
    fn from(code: ErrorCode) -> Self {
        Failure::Code(code)
    }
}
impl From<Failure> for ErrorCode {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Expired => ErrorCode::AuthFailed,
            Failure::Code(code) => code,
        }
    }
}

/// How to report the two statuses whose meaning depends on the request.
#[derive(Clone, Copy)]
pub struct Meaning {
    pub not_found: ErrorCode,
    pub bad_request: ErrorCode,
}
pub const MESSAGE: Meaning = Meaning { not_found: ErrorCode::MessageNotFound, bad_request: ErrorCode::NetworkError };

fn is_quota_error(body: &[u8]) -> bool {
    let Ok(body) = serde_json::from_slice::<Value>(body) else { return false };
    let reasons = ["rateLimitExceeded", "userRateLimitExceeded", "quotaExceeded", "dailyLimitExceeded"];
    let errors = body["error"]["errors"].as_array().into_iter().flatten();
    errors.filter_map(|error| error["reason"].as_str()).any(|reason| reasons.contains(&reason))
}
fn interpret(response: Response, post: bool, meaning: Meaning) -> Result<Value, Failure> {
    Err(match response.status {
        200..=299 => {
            return serde_json::from_slice(&response.body).map_err(|_| ErrorCode::NetworkError.into());
        }
        401 if !post => return Err(Failure::Expired),
        403 if is_quota_error(&response.body) => ErrorCode::RateLimited,
        400 => meaning.bad_request,
        404 => meaning.not_found,
        429 => ErrorCode::RateLimited,
        401 | 403 => ErrorCode::AuthFailed,
        _ => ErrorCode::NetworkError,
    }
    .into())
}

pub struct GmailClient<'a> {
    email: &'a str,
    context: &'a Context,
    http: &'a dyn Http,
    secrets: &'a dyn SecretStore,
    reference: &'a SecretRef,
    capability: Capability,
    budget: Budget,
    token: RefCell<String>,
    /// The one refresh an operation may make, shared by every request that used the expired token.
    refreshed_from: OnceCell<String>,
    refresh: tokio::sync::OnceCell<Result<()>>,
}
impl<'a> GmailClient<'a> {
    pub async fn authorize(
        email: &'a str,
        context: &'a Context,
        http: &'a dyn Http,
        secrets: &'a dyn SecretStore,
        reference: &'a SecretRef,
        capability: Capability,
        budget: usize,
    ) -> Result<Self> {
        // This setting asks Node programs to skip certificate checks. Dispatch never does, and refuses
        // to run under it, so that nobody relies on it. The grant stays unread.
        if std::env::var_os("NODE_TLS_REJECT_UNAUTHORIZED").is_some_and(|value| value == "0") {
            return Err(ErrorCode::InvalidConfig);
        }
        let client = Self {
            email,
            context,
            http,
            secrets,
            reference,
            capability,
            budget: Budget::new(budget),
            token: RefCell::default(),
            refreshed_from: OnceCell::new(),
            refresh: tokio::sync::OnceCell::new(),
        };
        client.exchange().await?;
        Ok(client)
    }

    async fn request(&self, request: Request, meaning: Meaning) -> Result<Value, Failure> {
        self.context.check()?;
        let post = request.body.is_some();
        interpret(self.http.send(request, &self.budget).await?, post, meaning)
    }

    /// Trades the saved grant for an access token that has exactly the expected scopes.
    async fn exchange(&self) -> Result<()> {
        let limits = SecretContext::from(self.context);
        let credential = self.secrets.resolve(self.reference, &Destination::gmail(), &limits).await?;
        let grant: Grant = serde_json::from_str(credential.reveal()).map_err(|_| ErrorCode::AuthRequired)?;
        if [&grant.client_id, &grant.client_secret, &grant.refresh_token].iter().any(|value| value.is_empty()) {
            return Err(ErrorCode::AuthRequired);
        }
        let body = encode_form([
            ("client_id", &*grant.client_id),
            ("client_secret", &*grant.client_secret),
            ("refresh_token", &*grant.refresh_token),
            ("grant_type", "refresh_token"),
        ]);
        let request = Request {
            url: format!("https://{GMAIL_TOKEN_HOST}/token"),
            headers: vec![("content-type", "application/x-www-form-urlencoded;charset=UTF-8".into())],
            body: Some(body),
        };
        let refused = Meaning { not_found: ErrorCode::AuthFailed, bad_request: ErrorCode::AuthFailed };
        let token: Token =
            serde_json::from_value(self.request(request, refused).await?).map_err(|_| ErrorCode::AuthFailed)?;
        let scopes: Vec<_> = token.scope.split_whitespace().collect();
        let allowed = scopes.contains(&READ_SCOPE)
            && (self.capability == Capability::Read || scopes.contains(&SEND_SCOPE))
            && scopes.iter().all(|scope| [READ_SCOPE, SEND_SCOPE].contains(scope));
        if token.access_token.is_empty() || !token.token_type.eq_ignore_ascii_case("bearer") || !allowed {
            return Err(ErrorCode::AuthFailed);
        }
        *self.token.borrow_mut() = token.access_token;
        Ok(())
    }

    fn url(&self, path: &str) -> String {
        format!("https://gmail.googleapis.com/gmail/v1/users/{}/{path}", encode_component(self.email))
    }
    pub async fn get(&self, path: &str, params: &[(&str, &str)], meaning: Meaning) -> Result<Value> {
        let query = if params.is_empty() { String::new() } else { format!("?{}", encode_form(params.iter().copied())) };
        let url = self.url(path) + &query;
        let read = |token: &str| {
            let headers = vec![("authorization", format!("Bearer {token}"))];
            self.request(Request { url: url.clone(), headers, body: None }, meaning)
        };
        let token = self.token.borrow().clone();
        match read(&token).await {
            Err(Failure::Expired) => {
                // A refreshed token that is rejected again is not refreshed a second time.
                if *self.refreshed_from.get_or_init(|| token.clone()) != token {
                    return Err(ErrorCode::AuthFailed);
                }
                (*self.refresh.get_or_init(|| self.exchange()).await)?;
                let token = self.token.borrow().clone();
                Ok(read(&token).await?)
            }
            result => Ok(result?),
        }
    }
    /// Sends once. An access token refused here is reported, not refreshed and retried.
    pub async fn send_raw(&self, raw: &str) -> Result<String> {
        if self.capability != Capability::Send {
            return Err(ErrorCode::AuthRequired);
        }
        let request = Request {
            url: self.url("messages/send?fields=id"),
            headers: vec![
                ("authorization", format!("Bearer {}", self.token.borrow())),
                ("content-type", "application/json".into()),
            ],
            body: Some(json!({ "raw": raw }).to_string()),
        };
        let refused = Meaning { not_found: ErrorCode::SubmissionRejected, bad_request: ErrorCode::SubmissionRejected };
        let response = self.request(request, refused).await?;
        let id = response["id"].as_str().filter(|id| (1..=1024).contains(&crate::schema::js_length(id)));
        id.map(Into::into).ok_or(ErrorCode::NetworkError)
    }
    pub async fn verify_mailbox(&self) -> Result<()> {
        let meaning = Meaning { not_found: ErrorCode::AuthFailed, ..MESSAGE };
        let profile = self.get("profile", &[], meaning).await?;
        let address = profile["emailAddress"].as_str().ok_or(ErrorCode::NetworkError)?;
        (address.to_lowercase() == self.email.to_lowercase()).then_some(()).ok_or(ErrorCode::AuthFailed)
    }
}
