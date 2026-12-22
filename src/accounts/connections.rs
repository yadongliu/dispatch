use super::model::{Account, Capability, RetrievalProfile, SecretRef, SubmissionProfile};
use super::probes::{ImapProbe, PasswordProbe, SmtpProbe};
use crate::http::{Http, HttpsClient};
use crate::operation::Context;
use crate::retrieval::errors::{ErrorCode, Result};
use crate::retrieval::gmail_client::GmailClient;
use crate::retrieval::schemas::limits;
use crate::secrets::{Destination, ReferenceSecretStore, SecretContext, SecretStore, SecretValue};
use async_trait::async_trait;

/// Supplies a credential for one use in place of the normal store, or `None` to use the store.
#[async_trait(?Send)]
pub trait SecretOverride {
    async fn supply(
        &self,
        reference: &SecretRef,
        to: &Destination,
        context: &SecretContext,
    ) -> Result<Option<SecretValue>>;
}
#[async_trait(?Send)]
pub trait ConnectionTester {
    async fn test(&self, account: &Account, context: &Context, secrets: Option<&dyn SecretOverride>) -> Result<()>;
}

struct Credentials<'a> {
    store: &'a dyn SecretStore,
    replacement: Option<&'a dyn SecretOverride>,
}
#[async_trait(?Send)]
impl SecretStore for Credentials<'_> {
    async fn resolve(&self, reference: &SecretRef, to: &Destination, context: &SecretContext) -> Result<SecretValue> {
        if let Some(replacement) = self.replacement {
            if let Some(value) = replacement.supply(reference, to, context).await? {
                return Ok(value);
            }
        }
        self.store.resolve(reference, to, context).await
    }
}

/// Signs in to the server of every enabled capability. Secrets are resolved here and never returned.
pub struct AccountConnectionTester {
    pub secrets: Box<dyn SecretStore>,
    pub imap: Box<dyn PasswordProbe>,
    pub smtp: Box<dyn PasswordProbe>,
    pub http: Box<dyn Http>,
}
impl Default for AccountConnectionTester {
    fn default() -> Self {
        Self {
            secrets: Box::<ReferenceSecretStore>::default(),
            imap: Box::<ImapProbe>::default(),
            smtp: Box::<SmtpProbe>::default(),
            http: Box::<HttpsClient>::default(),
        }
    }
}
#[async_trait(?Send)]
impl ConnectionTester for AccountConnectionTester {
    async fn test(&self, account: &Account, context: &Context, secrets: Option<&dyn SecretOverride>) -> Result<()> {
        let account = account.validated()?;
        let credentials = Credentials { store: &*self.secrets, replacement: secrets };
        for capability in &account.capabilities {
            context.check()?;
            let (auth, destination, password) = match capability {
                Capability::Read => {
                    let profile = account.retrieval.as_ref().ok_or(ErrorCode::InvalidConfig)?;
                    let password = match profile {
                        RetrievalProfile::Imap(imap) => Some((&self.imap, &imap.imap)),
                        RetrievalProfile::Gmail { .. } => None,
                    };
                    (profile.auth(), Destination::from(profile), password)
                }
                Capability::Send => {
                    let profile = account.submission.as_ref().ok_or(ErrorCode::InvalidConfig)?;
                    let password = match profile {
                        SubmissionProfile::Smtp { smtp, .. } => Some((&self.smtp, smtp)),
                        SubmissionProfile::Gmail { .. } => None,
                    };
                    (profile.auth(), Destination::from(profile), password)
                }
            };
            let Some((probe, server)) = password else {
                let (http, reference) = (&*self.http, &auth.secret_ref);
                let budget = limits::TRANSFER_BYTES;
                GmailClient::authorize(&account.email, context, http, &credentials, reference, *capability, budget)
                    .await?
                    .verify_mailbox()
                    .await?;
                continue;
            };
            let secret = credentials.resolve(&auth.secret_ref, &destination, &context.into()).await?;
            context.check()?;
            probe.test(&account.email, server, &secret, context).await?;
        }
        context.check()
    }
}
