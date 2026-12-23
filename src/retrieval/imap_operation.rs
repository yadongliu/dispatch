//! The one authenticated connection that an IMAP request may use.

use super::errors::{ErrorCode, Result};
use super::gateway::Budgets;
use crate::accounts::model::{Account, Capability, RetrievalProfile};
use crate::imap::Session;
use crate::net::Trust;
use crate::operation::{Context, MAX_TIMEOUT_MS};
use crate::secrets::{Destination, ReferenceSecretStore, SecretContext, SecretStore};
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct ImapOptions {
    pub secrets: Rc<dyn SecretStore>,
    pub trust: Trust,
}
impl Default for ImapOptions {
    fn default() -> Self {
        Self { secrets: Rc::new(ReferenceSecretStore::default()), trust: Trust::default() }
    }
}

pub struct ImapOperation {
    pub account: Account,
    options: ImapOptions,
}
impl ImapOperation {
    pub fn new(account: &Account, options: ImapOptions) -> Result<Self> {
        let account = account.validated()?;
        if !account.can(Capability::Read) {
            return Err(ErrorCode::CapabilityDisabled);
        }
        Ok(Self { account, options })
    }
    /// Connects, runs the task, and disconnects. When time runs out or the caller cancels, the
    /// connection closes at once, whatever it was doing.
    pub async fn run<T>(
        &self,
        context: &Context,
        budgets: &Budgets,
        task: impl AsyncFnOnce(&mut Session) -> Result<T>,
    ) -> Result<T> {
        // Checked before a credential is read.
        if context.deadline.saturating_duration_since(Instant::now()) > Duration::from_millis(MAX_TIMEOUT_MS) {
            return Err(ErrorCode::InvalidArgument);
        }
        budgets.check()?;
        context
            .run(async {
                let Some(RetrievalProfile::Imap(profile)) = &self.account.retrieval else {
                    return Err(ErrorCode::InvalidConfig);
                };
                let destination = Destination::imap(&profile.imap);
                let secret = SecretContext::from(context);
                let password = self.options.secrets.resolve(&profile.auth.secret_ref, &destination, &secret).await?;
                context.check()?;
                let (server, trust) = (&profile.imap, &self.options.trust);
                let session =
                    Session::connect(server, trust, &self.account.email, password.reveal(), budgets.transfer_bytes);
                let mut session = session.await?;
                task(&mut session).await
            })
            .await
    }
}
