//! The two ways to send. Retrieval never loads any of this.

use super::schemas::strings;
use super::smtp::{SendError, SmtpConnection};
use crate::accounts::model::{Account, Capability, Server, SubmissionProfile};
use crate::config::files::random_uuid;
use crate::http::{Http, HttpsClient};
use crate::js::date;
use crate::mime::compose::{compose, Message};
use crate::net::Trust;
use crate::operation::Context;
use crate::retrieval::errors::{ErrorCode, Result};
use crate::retrieval::gmail_client::GmailClient;
use crate::retrieval::schemas::limits;
use crate::secrets::{Destination, ReferenceSecretStore, SecretStore};
use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

/// The claimed request that a receipt must name.
pub struct Attempt<'a> {
    pub account: &'a str,
    pub request_id: &'a str,
    pub started_at: &'a str,
}
impl Attempt<'_> {
    fn receipt(&self, message: &Value, outcome: &str, [accepted, rejected, unknown]: [&[String]; 3]) -> Value {
        json!({ "account": self.account, "requestId": self.request_id, "messageId": message["messageId"], "providerId": null,
            "startedAt": self.started_at, "completedAt": date::to_iso(date::now()), "sentCopy": "none", "outcome": outcome,
            "accepted": accepted, "rejected": rejected, "unknown": unknown })
    }
}

/// An authenticated connection that sends one prepared message, at most once.
#[async_trait(?Send)]
pub trait SubmissionGateway {
    /// Acceptance requires the final acknowledgment of the provider. An error means that the
    /// outcome is unknown.
    async fn submit(&mut self, message: &Value, attempt: &Attempt<'_>) -> Result<Value>;
}
#[async_trait(?Send)]
pub trait SubmissionTransport {
    /// Signs in, before the request is claimed.
    async fn open<'a>(&'a self, account: &'a Account, context: &'a Context) -> Result<Box<dyn SubmissionGateway + 'a>>;
}

pub struct ProviderTransport {
    pub secrets: Box<dyn SecretStore>,
    pub trust: Trust,
    pub http: Box<dyn Http>,
}
impl Default for ProviderTransport {
    fn default() -> Self {
        Self {
            secrets: Box::<ReferenceSecretStore>::default(),
            trust: Trust::default(),
            http: Box::<HttpsClient>::default(),
        }
    }
}
impl ProviderTransport {
    async fn smtp(&self, account: &Account, server: &Server, context: &Context) -> Result<SmtpConnection> {
        let profile = account.submission.as_ref().ok_or(ErrorCode::CapabilityDisabled)?;
        let (reference, destination) = (&profile.auth().secret_ref, Destination::from(profile));
        let password = self.secrets.resolve(reference, &destination, &context.into()).await?;
        let mut connection = SmtpConnection::connect(server, &self.trust).await?;
        connection.login(&account.email, &password).await?;
        Ok(connection)
    }
}
#[async_trait(?Send)]
impl SubmissionTransport for ProviderTransport {
    async fn open<'a>(&'a self, account: &'a Account, context: &'a Context) -> Result<Box<dyn SubmissionGateway + 'a>> {
        match account.submission.as_ref().ok_or(ErrorCode::CapabilityDisabled)? {
            SubmissionProfile::Smtp { smtp, .. } => {
                Ok(Box::new(SmtpGateway(context.run(self.smtp(account, smtp, context)).await?)))
            }
            SubmissionProfile::Gmail { auth, .. } => {
                let (secrets, http, budget) = (&*self.secrets, &*self.http, limits::TRANSFER_BYTES);
                let sign_in = async {
                    let (email, capability) = (&account.email, Capability::Send);
                    let client =
                        GmailClient::authorize(email, context, http, secrets, &auth.secret_ref, capability, budget)
                            .await?;
                    client.verify_mailbox().await?;
                    Ok(client)
                };
                Ok(Box::new(GmailSubmission(context.run(sign_in).await?)))
            }
        }
    }
}

fn recipients(message: &Value) -> Vec<String> {
    strings(message, &["to", "cc", "bcc"]).into_iter().map(str::to_owned).collect()
}
fn mime(message: &Value, keep_bcc: bool) -> String {
    let text = |value: &'_ Value| value.as_str().unwrap_or_default().to_owned();
    let (from, subject, message_id) = (text(&message["from"]), text(&message["subject"]), text(&message["messageId"]));
    compose(&Message {
        from: &from,
        to: strings(message, &["to"]),
        cc: strings(message, &["cc"]),
        bcc: if keep_bcc { strings(message, &["bcc"]) } else { vec![] },
        subject: &subject,
        text: message["body"]["text"].as_str(),
        html: message["body"]["html"].as_str(),
        message_id: &message_id,
        in_reply_to: message["inReplyTo"].as_str(),
        references: strings(message, &["references"]),
        date: date::now(),
        // Neither quoted-printable nor base64 can contain "=_".
        boundary: &format!("=_{}", random_uuid()),
    })
}

struct SmtpGateway(SmtpConnection);

static QUEUED_AS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u:\bqueued as ([a-z\d._-]{1,128})\b)").expect("a valid pattern"));

#[async_trait(?Send)]
impl SubmissionGateway for SmtpGateway {
    async fn submit(&mut self, message: &Value, attempt: &Attempt<'_>) -> Result<Value> {
        let recipients = recipients(message);
        let mime = mime(message, false);
        let from = message["from"].as_str().unwrap_or_default();
        let mut rejected = vec![];
        Ok(match self.0.send(from, &recipients, mime.as_bytes(), &mut rejected).await {
            Ok(delivery) => {
                let outcome = if rejected.is_empty() { "accepted" } else { "partial" };
                let mut receipt = attempt.receipt(message, outcome, [&delivery.accepted, &rejected, &[]]);
                receipt["providerId"] = QUEUED_AS.captures(&delivery.response).map(|found| found[1].to_owned()).into();
                receipt
            }
            Err(SendError::Refused(400..600)) => attempt.receipt(message, "rejected", [&[], &recipients, &[]]),
            // The answer was lost. The server may have the message for every recipient it did not refuse.
            Err(_) => {
                let unknown: Vec<_> = recipients.into_iter().filter(|address| !rejected.contains(address)).collect();
                let outcome = if unknown.is_empty() { "rejected" } else { "unknown" };
                attempt.receipt(message, outcome, [&[], &rejected, &unknown])
            }
        })
    }
}

struct GmailSubmission<'a>(GmailClient<'a>);

#[async_trait(?Send)]
impl SubmissionGateway for GmailSubmission<'_> {
    async fn submit(&mut self, message: &Value, attempt: &Attempt<'_>) -> Result<Value> {
        let recipients = recipients(message);
        // Gmail takes the recipients from the headers, and removes Bcc before delivery.
        let raw = URL_SAFE_NO_PAD.encode(mime(message, true));
        match self.0.send_raw(&raw).await {
            Ok(id) => {
                let mut receipt = attempt.receipt(message, "accepted", [&recipients, &[], &[]]);
                (receipt["providerId"], receipt["sentCopy"]) = (id.into(), "provider-managed".into());
                Ok(receipt)
            }
            Err(ErrorCode::SubmissionRejected | ErrorCode::AuthFailed | ErrorCode::RateLimited) => {
                Ok(attempt.receipt(message, "rejected", [&[], &recipients, &[]]))
            }
            Err(code) => Err(code),
        }
    }
}
