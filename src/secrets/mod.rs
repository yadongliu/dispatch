//! Credentials are read at the moment of use, for one named server, and never printed.

mod destinations;
mod keychain;
mod mounted;

pub use destinations::*;
pub use keychain::*;
pub use mounted::*;

use crate::accounts::model::SecretRef;
use crate::accounts::schemas::SECRET_REF;
use crate::operation::{CancellationToken, Context, MAX_TIMEOUT_MS};
use crate::retrieval::errors::{ErrorCode, Result};
use async_trait::async_trait;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use zeroize::Zeroizing;

pub const MAX_SECRET_BYTES: usize = 16384;

/// Reading the value takes a deliberate call; formatting it never shows it.
#[derive(Clone)]
pub struct SecretValue(Rc<Zeroizing<String>>);
impl SecretValue {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = Zeroizing::new(value.into());
        if value.is_empty() || value.len() > MAX_SECRET_BYTES {
            return Err(ErrorCode::AuthRequired);
        }
        Ok(Self(Rc::new(value)))
    }
    pub fn reveal(&self) -> &str {
        &self.0
    }
    pub fn is(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone, Default)]
pub struct SecretContext {
    pub cancel: CancellationToken,
    /// Defaults to five seconds.
    pub timeout_ms: Option<u64>,
}
impl SecretContext {
    fn timeout(&self) -> Result<Duration> {
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        match self.timeout_ms.unwrap_or(5000) {
            ms @ 1..=MAX_TIMEOUT_MS => Ok(Duration::from_millis(ms)),
            _ => Err(ErrorCode::InvalidArgument),
        }
    }
}
impl From<&Context> for SecretContext {
    fn from(context: &Context) -> Self {
        let left = context.remaining().as_millis().clamp(1, MAX_TIMEOUT_MS.into()) as u64;
        Self { cancel: context.cancel.clone(), timeout_ms: Some(left) }
    }
}

/// The destination is required so that no caller can read a credential without saying where it goes.
#[async_trait(?Send)]
pub trait SecretStore {
    async fn resolve(
        &self,
        reference: &SecretRef,
        destination: &Destination,
        context: &SecretContext,
    ) -> Result<SecretValue>;
}

/// Only for changes a person is attending. Every other caller uses `SecretStore`, which checks the binding.
#[async_trait(?Send)]
pub trait SecretAdmin {
    /// Whether Dispatch can approve servers itself. If not, a credential is only sent to servers it already lists.
    fn can_bind(&self) -> bool {
        true
    }
    /// Never replaces a credential, which may belong to another account.
    async fn create(
        &self,
        reference: &SecretRef,
        value: &SecretValue,
        to: &[Destination],
        context: &SecretContext,
    ) -> Result<()>;
    /// Reads a credential whatever it is bound to, to verify a server the person just approved.
    async fn release(&self, reference: &SecretRef, context: &SecretContext) -> Result<SecretValue>;
    /// Adds servers to the ones the item may be sent to. Never removes one.
    async fn bind(&self, reference: &SecretRef, to: &[Destination], context: &SecretContext) -> Result<()>;
}

fn validate_reference(reference: &SecretRef) -> Result<()> {
    let value = serde_json::to_value(reference).map_err(|_| ErrorCode::InvalidConfig)?;
    if !SECRET_REF.accepts(&value) {
        return Err(ErrorCode::InvalidConfig);
    }
    // Other names may belong to another program, so no configuration can ask for them.
    let ours = match reference {
        SecretRef::Env { name } => name.starts_with("DISPATCH_"),
        SecretRef::Keychain { service, account } => {
            if [service, account].iter().any(|value| value.contains('\0') || value.len() > 1024) {
                return Err(ErrorCode::InvalidConfig);
            }
            service == "dispatch.v2"
        }
    };
    ours.then_some(()).ok_or(ErrorCode::AuthRequired)
}

/// Where Keychain references are looked up on this system.
#[cfg(target_os = "linux")]
pub type PlatformStore = MountedStore;
#[cfg(not(target_os = "linux"))]
pub type PlatformStore = KeychainStore;

type Lookup = Box<dyn Fn(&str) -> Option<String>>;

pub struct EnvironmentSecretStore(Lookup);
impl EnvironmentSecretStore {
    pub fn new(lookup: impl Fn(&str) -> Option<String> + 'static) -> Self {
        Self(Box::new(lookup))
    }
    pub fn of(values: &[(&str, &str)]) -> Self {
        let values: HashMap<String, String> =
            values.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect();
        Self::new(move |name| values.get(name).cloned())
    }
}
impl Default for EnvironmentSecretStore {
    fn default() -> Self {
        Self::new(|name| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned()))
    }
}
#[async_trait(?Send)]
impl SecretStore for EnvironmentSecretStore {
    /// A variable has no binding: any server the configuration names can receive it.
    async fn resolve(&self, reference: &SecretRef, _: &Destination, context: &SecretContext) -> Result<SecretValue> {
        context.timeout()?;
        validate_reference(reference)?;
        let SecretRef::Env { name } = reference else { return Err(ErrorCode::InvalidConfig) };
        SecretValue::new((self.0)(name).ok_or(ErrorCode::AuthRequired)?)
    }
}

/// Uses the source a reference names, without falling back to the other.
pub struct ReferenceSecretStore {
    environment: Box<dyn SecretStore>,
    keychain: Box<dyn SecretStore>,
}
impl ReferenceSecretStore {
    pub fn new(environment: Box<dyn SecretStore>, keychain: Box<dyn SecretStore>) -> Self {
        Self { environment, keychain }
    }
}
impl Default for ReferenceSecretStore {
    fn default() -> Self {
        Self::new(Box::<EnvironmentSecretStore>::default(), Box::<PlatformStore>::default())
    }
}
#[async_trait(?Send)]
impl SecretStore for ReferenceSecretStore {
    async fn resolve(
        &self,
        reference: &SecretRef,
        destination: &Destination,
        context: &SecretContext,
    ) -> Result<SecretValue> {
        validate_reference(reference)?;
        let store = match reference {
            SecretRef::Env { .. } => &self.environment,
            SecretRef::Keychain { .. } => &self.keychain,
        };
        store.resolve(reference, destination, context).await
    }
}
