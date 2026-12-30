//! Shared by interactive and file-based setup. No prompts, and no global account selection.

use super::connections::{AccountConnectionTester, ConnectionTester, SecretOverride};
use super::credentials::{credential_uses, same_uses, widens_authority, without_uses, CredentialUse, Profiles};
use super::model::{Account, Capability, Policy, RetrievalProfile, SecretRef, SubmissionProfile};
use super::providers::Provider;
use super::schemas::{ACCOUNT_PROVISION, ACCOUNT_RENAME_INPUT, ACCOUNT_UPDATE_INPUT};
use crate::config::files::random_uuid;
use crate::config::{AccountConfig, AccountConfigRepository};
use crate::operation::{begin, CancellationToken, Context, MAX_TIMEOUT_MS};
use crate::retrieval::errors::{ErrorCode, Result};
use crate::retrieval::schemas::ACCOUNT_ID;
use crate::secrets::{Destination, PlatformStore, SecretAdmin, SecretContext, SecretValue};
use async_trait::async_trait;
use serde_json::{json, Value};

#[derive(Clone, Default)]
pub struct AdminOptions {
    pub cancel: CancellationToken,
    /// Defaults to 30 seconds. An `update` or `rename` request carries its own.
    pub timeout_ms: Option<u64>,
    /// Set only when a person is attending the change, such as at an interactive terminal.
    /// Never derive it from caller-supplied input. Changes that widen authority need it.
    pub operator_present: bool,
    /// A new credential to save with a provisioned account. Never serialized into config.
    pub credential: Option<SecretValue>,
}
impl AdminOptions {
    pub fn attended() -> Self {
        Self { operator_present: true, ..Self::default() }
    }
    fn begin(&self) -> Result<Context> {
        begin(&self.cancel, self.timeout_ms.unwrap_or(30000), MAX_TIMEOUT_MS)
    }
    fn require_operator(&self) -> Result<()> {
        self.operator_present.then_some(()).ok_or(ErrorCode::InteractiveRequired)
    }
}

/// Omits authentication references and transport internals.
fn summary(account: &Account) -> Value {
    let mut result = json!({ "id": account.id, "email": account.email, "capabilities": account.capabilities });
    if let Some(imap) = account.imap().filter(|_| account.can(Capability::Read)) {
        for (key, grant) in [("allowMoves", imap.allow_moves), ("allowReadStatus", imap.allow_read_status)] {
            if grant == Some(true) {
                result[key] = true.into();
            }
        }
    }
    result["retrievalBackend"] = account.retrieval.as_ref().map(RetrievalProfile::backend).into();
    result["submissionBackend"] = account.submission.as_ref().map(SubmissionProfile::backend).into();
    result
}
fn check_id(id: &str) -> Result<()> {
    ACCOUNT_ID.accepts(&id.into()).then_some(()).ok_or(ErrorCode::InvalidArgument)
}
fn enabled_profiles(account: &Account) -> Vec<Capability> {
    let read = account.retrieval.as_ref().map(|_| Capability::Read);
    read.into_iter().chain(account.submission.as_ref().map(|_| Capability::Send)).collect()
}

/// The credential being provisioned, which no store holds yet.
struct Supplied<'a>(&'a SecretRef, &'a SecretValue);
#[async_trait(?Send)]
impl SecretOverride for Supplied<'_> {
    async fn supply(&self, reference: &SecretRef, _: &Destination, _: &SecretContext) -> Result<Option<SecretValue>> {
        if reference == self.0 {
            Ok(Some(self.1.clone()))
        } else {
            Err(ErrorCode::InvalidConfig)
        }
    }
}
/// Credentials a person approved for servers they are not bound to yet.
struct Approved<'a>(&'a [CredentialUse], &'a dyn SecretAdmin);
#[async_trait(?Send)]
impl SecretOverride for Approved<'_> {
    async fn supply(
        &self,
        reference: &SecretRef,
        to: &Destination,
        context: &SecretContext,
    ) -> Result<Option<SecretValue>> {
        let wanted = CredentialUse { reference: reference.clone(), destination: to.clone() };
        if !matches!(reference, SecretRef::Keychain { .. }) || !without_uses(&[wanted], self.0).is_empty() {
            return Ok(None);
        }
        self.1.release(reference, context).await.map(Some)
    }
}

pub struct AccountService {
    repository: AccountConfigRepository,
    connections: Box<dyn ConnectionTester>,
    secrets: Box<dyn SecretAdmin>,
}
impl AccountService {
    pub fn new(repository: AccountConfigRepository) -> Self {
        Self::with(repository, Box::<AccountConnectionTester>::default(), Box::<PlatformStore>::default())
    }
    pub fn with(
        repository: AccountConfigRepository,
        connections: Box<dyn ConnectionTester>,
        secrets: Box<dyn SecretAdmin>,
    ) -> Self {
        Self { repository, connections, secrets }
    }

    fn find(&self, id: &str) -> Result<Account> {
        self.repository.read()?.find(id).cloned().ok_or(ErrorCode::AccountNotConfigured)
    }
    pub fn list(&self) -> Result<Vec<Value>> {
        Ok(self.repository.read()?.accounts.iter().map(summary).collect())
    }
    pub fn show(&self, id: &str) -> Result<Value> {
        check_id(id)?;
        self.find(id).map(|account| summary(&account))
    }
    pub async fn test(&self, id: &str, options: &AdminOptions) -> Result<Value> {
        check_id(id)?;
        let context = options.begin()?;
        context.check()?;
        let account = self.find(id)?;
        context.run(self.connections.test(&account, &context, None)).await?;
        Ok(summary(&account))
    }

    pub async fn provision(&self, input: &Value, options: &AdminOptions) -> Result<Value> {
        let parsed = ACCOUNT_PROVISION.parse(input).map_err(|_| ErrorCode::InvalidConfig)?;
        let account = Account::parse(&parsed)?;
        let supplied = match &options.credential {
            None => None,
            Some(credential) => {
                let reference = account.retrieval.as_ref().map(|profile| &profile.auth().secret_ref);
                let reference = reference.filter(|reference| matches!(reference, SecretRef::Keychain { .. }));
                let shared = account.submission.as_ref().is_none_or(|profile| {
                    account.can(Capability::Send) && Some(&profile.auth().secret_ref) == reference
                });
                Some((reference.filter(|_| shared).ok_or(ErrorCode::InvalidConfig)?, credential))
            }
        };
        if widens_authority(None, &account) {
            options.require_operator()?;
        }
        let context = options.begin()?;
        context.check()?;
        if self.repository.read()?.find(&account.id).is_some() {
            return Err(ErrorCode::InvalidConfig);
        }
        let uses = credential_uses(&account, Profiles::Enabled);
        if let Some((reference, credential)) = supplied {
            let source = Supplied(reference, credential);
            context.run(self.connections.test(&account, &context, Some(&source))).await?;
            let servers: Vec<_> = uses.into_iter().map(|found| found.destination).collect();
            context.run(self.secrets.create(reference, credential, &servers, &(&context).into())).await?;
        } else if options.operator_present {
            self.approve(&account, &uses, &context).await?;
        } else {
            context.run(self.connections.test(&account, &context, None)).await?;
        }
        self.repository
            .update(async |mut latest| {
                // Check again after acquiring the cross-process lock; never overwrite a competing add.
                context.check()?;
                if latest.find(&account.id).is_some() {
                    return Err(ErrorCode::InvalidConfig);
                }
                let mut added = account.clone();
                // A renamed account keeps the history stored under its first ID. Start a separate one.
                if latest.accounts.iter().any(|existing| existing.history_key() == account.id) {
                    added.history_id = Some(random_uuid());
                }
                latest.accounts.push(added);
                Ok(latest.into())
            })
            .await?;
        // Once the atomic commit starts, report its outcome even if cancellation arrives.
        Ok(summary(&account))
    }

    fn with_sending(original: &Account) -> Result<Account> {
        let submission = match (&original.submission, &original.retrieval) {
            (Some(saved), _) => saved.clone(),
            (None, Some(retrieval)) => {
                let auth = retrieval.auth().clone();
                let allowed_from = vec![original.email.clone()];
                let policy = Policy { allowed_from, allowed_recipients: None, limits: None };
                match retrieval {
                    RetrievalProfile::Gmail { .. } => SubmissionProfile::Gmail { auth, policy },
                    RetrievalProfile::Imap(imap) => {
                        let provider = Provider::detect(&original.email);
                        let known = matches!(provider, Provider::Gmail | Provider::Yahoo);
                        let preset = provider.preset().filter(|preset| known && preset.imap.host == imap.imap.host);
                        let smtp = preset.ok_or(ErrorCode::InvalidConfig)?.smtp;
                        SubmissionProfile::Smtp { smtp, auth, policy }
                    }
                }
            }
            (None, None) => return Err(ErrorCode::InvalidConfig),
        };
        let read = original.can(Capability::Read).then_some(Capability::Read);
        let capabilities = read.into_iter().chain([Capability::Send]).collect();
        Ok(Account { capabilities, submission: Some(submission), ..original.clone() })
    }

    pub async fn update(&self, input: &Value, options: &AdminOptions) -> Result<Value> {
        let request = ACCOUNT_UPDATE_INPUT.parse(input).map_err(|_| ErrorCode::InvalidConfig)?;
        let context = begin(&options.cancel, request["timeoutMs"].as_u64().unwrap_or_default(), MAX_TIMEOUT_MS)?;
        context.check()?;
        let original = self.find(request["account"].as_str().unwrap_or_default())?;
        let grant = ["allowMoves", "allowReadStatus"].iter().find_map(|key| Some((*key, request[*key].as_bool()?)));
        let next = if let Some((key, allowed)) = grant {
            let mut next = original.clone();
            match &mut next.retrieval {
                Some(RetrievalProfile::Imap(imap)) if original.can(Capability::Read) => match key {
                    "allowMoves" => imap.allow_moves = Some(allowed),
                    _ => imap.allow_read_status = Some(allowed),
                },
                _ => return Err(ErrorCode::CapabilityDisabled),
            }
            next
        } else if let Some(config) = request["config"].as_object() {
            let mut next = original.to_value();
            for (key, value) in config {
                next[key] = value.clone();
            }
            Account::parse(&next)?
        } else {
            Self::with_sending(&original)?
        };
        let next = next.validated()?;
        // Before any secret is resolved or connection opened. The commit below rejects a changed original.
        if widens_authority(Some(&original), &next) {
            options.require_operator()?;
        }
        if grant.is_none() {
            // A saved server keeps needing its binding: the file naming it may have been edited.
            let (wanted, saved) =
                (credential_uses(&next, Profiles::Enabled), credential_uses(&original, Profiles::Saved));
            let added = if options.operator_present { without_uses(&wanted, &saved) } else { vec![] };
            self.approve(&next, &added, &context).await?;
        }
        self.repository
            .update(async |mut latest| {
                context.check()?;
                let current = latest.accounts.iter_mut().find(|account| **account == original);
                *current.ok_or(ErrorCode::InvalidConfig)? = next.clone();
                Ok(latest.into())
            })
            .await?;
        Ok(summary(&next))
    }

    /// Changes only the ID. Send and move records stay where they are and follow the account, so
    /// request IDs and sending limits still apply, including to a request that is running now.
    pub async fn rename(&self, input: &Value, options: &AdminOptions) -> Result<Value> {
        let request = ACCOUNT_RENAME_INPUT.parse(input).map_err(|_| ErrorCode::InvalidArgument)?;
        let id = |key: &str| request[key].as_str().unwrap_or_default();
        let (from, to) = (id("account"), id("newAccount"));
        if from == to {
            return Err(ErrorCode::InvalidArgument);
        }
        // Callers select accounts by ID, so this decides which mailbox they reach.
        options.require_operator()?;
        let context = begin(&options.cancel, request["timeoutMs"].as_u64().unwrap_or_default(), MAX_TIMEOUT_MS)?;
        context.check()?;
        let saved: AccountConfig = self
            .repository
            .update(async |mut latest| {
                context.check()?;
                let taken = latest.find(to).is_some();
                let original = latest.accounts.iter_mut().find(|account| account.id == from);
                let account = original.ok_or(ErrorCode::AccountNotConfigured)?;
                if taken {
                    return Err(ErrorCode::InvalidArgument);
                }
                let history = account.history_key().to_owned();
                account.history_id = (history != to).then_some(history);
                account.id = to.to_owned();
                Ok(latest.into())
            })
            .await?;
        saved.find(to).map(summary).ok_or(ErrorCode::InternalError)
    }

    /// The Keychain credentials and servers a person reviews before `bind_secret`.
    pub fn credential_uses(&self, id: &str) -> Result<Vec<CredentialUse>> {
        check_id(id)?;
        Ok(credential_uses(&self.find(id)?, Profiles::Saved))
    }
    /// Binds saved credentials to their saved servers. `reviewed` is what the person was shown.
    pub async fn bind_secret(&self, id: &str, reviewed: &[CredentialUse], options: &AdminOptions) -> Result<Value> {
        check_id(id)?;
        options.require_operator()?;
        let context = options.begin()?;
        context.check()?;
        let account = self.find(id)?;
        let uses = credential_uses(&account, Profiles::Saved);
        if uses.is_empty() || !same_uses(&uses, reviewed) {
            return Err(ErrorCode::InvalidConfig);
        }
        // Also verify a saved profile that is turned off, so that enabling it later works.
        let saved = Account { capabilities: enabled_profiles(&account), ..account.clone() }.validated()?;
        self.approve(&saved, &uses, &context).await?;
        Ok(summary(&account))
    }

    /// Verifies every enabled profile, then binds the uses a person approved. Others must already be bound.
    async fn approve(&self, account: &Account, uses: &[CredentialUse], context: &Context) -> Result<()> {
        let approved = Approved(uses, &*self.secrets);
        let source = (!uses.is_empty() && self.secrets.can_bind()).then_some(&approved as &dyn SecretOverride);
        context.run(self.connections.test(account, context, source)).await?;
        for CredentialUse { reference, destination } in uses {
            let servers = std::slice::from_ref(destination);
            context.run(self.secrets.bind(reference, servers, &context.into())).await?;
        }
        Ok(())
    }
}
