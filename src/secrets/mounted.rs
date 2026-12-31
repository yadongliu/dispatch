//! Secrets that a service manager or container runtime mounts as files, for servers without a keychain.

use super::destinations::normalize_entry;
use super::{validate_reference, Destination, SecretAdmin, SecretContext, SecretStore, SecretValue, MAX_SECRET_BYTES};
use crate::accounts::model::SecretRef;
use crate::retrieval::errors::{ErrorCode, Result};
use async_trait::async_trait;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use zeroize::Zeroizing;

const BINDING_MARKER: &str = "dispatch.binding.v1";
const MAX_BINDING_BYTES: usize = 8192;

/// Resolves Keychain references from files named `<service>.<account>`. The first line of a file is the
/// marker and the servers the secret may be sent to; the rest is the secret. Whoever provisions the file
/// approves the servers, so Dispatch never writes one.
pub struct MountedStore {
    directory: PathBuf,
}
impl MountedStore {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// The servers and the secret, read together so that they always describe the same file.
    fn read(&self, reference: &SecretRef, context: &SecretContext) -> Result<(Vec<String>, SecretValue)> {
        context.timeout()?;
        validate_reference(reference)?;
        let SecretRef::Keychain { service, account } = reference else { return Err(ErrorCode::InvalidConfig) };
        // A configuration must not be able to name a file outside the directory.
        if !account.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')) {
            return Err(ErrorCode::AuthRequired);
        }
        let denied = |_| ErrorCode::AuthRequired;
        // Kubernetes mounts each secret as a symlink, so links are followed. A FIFO must not block.
        let path = self.directory.join(format!("{service}.{account}"));
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).map_err(denied)?;
        if !file.metadata().map_err(denied)?.is_file() {
            return Err(ErrorCode::AuthRequired);
        }
        let limit = MAX_BINDING_BYTES + MAX_SECRET_BYTES;
        // Full capacity up front: growing would leave copies of the secret behind.
        let mut bytes = Zeroizing::new(Vec::with_capacity(limit + 1));
        file.take(limit as u64 + 1).read_to_end(&mut bytes).map_err(denied)?;
        if bytes.len() > limit {
            return Err(ErrorCode::AuthRequired);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| ErrorCode::AuthRequired)?;
        let (binding, secret) = text.split_once('\n').ok_or(ErrorCode::AuthRequired)?;
        let mut words = binding.split_ascii_whitespace();
        if words.next() != Some(BINDING_MARKER) {
            return Err(ErrorCode::AuthRequired);
        }
        // Editors and `echo` end a file with a newline that is not part of the secret.
        let secret = secret.strip_suffix('\n').unwrap_or(secret);
        Ok((words.map(normalize_entry).collect(), SecretValue::new(secret)?))
    }
    fn bound(
        &self,
        reference: &SecretRef,
        destinations: &[Destination],
        context: &SecretContext,
    ) -> Result<SecretValue> {
        let wanted = destinations.iter().map(Destination::encode).collect::<Result<Vec<_>>>()?;
        let (servers, secret) = self.read(reference, context)?;
        wanted.iter().all(|server| servers.contains(server)).then_some(secret).ok_or(ErrorCode::AuthRequired)
    }
}
impl Default for MountedStore {
    /// systemd sets `CREDENTIALS_DIRECTORY`; Docker and Podman mount secrets in `/run/secrets`.
    fn default() -> Self {
        let directory = std::env::var_os("CREDENTIALS_DIRECTORY").filter(|path| !path.is_empty());
        Self::new(directory.map_or_else(|| "/run/secrets".into(), PathBuf::from))
    }
}
#[async_trait(?Send)]
impl SecretStore for MountedStore {
    async fn resolve(&self, reference: &SecretRef, to: &Destination, context: &SecretContext) -> Result<SecretValue> {
        self.bound(reference, std::slice::from_ref(to), context)
    }
}
#[async_trait(?Send)]
impl SecretAdmin for MountedStore {
    fn can_bind(&self) -> bool {
        false
    }
    async fn create(&self, _: &SecretRef, _: &SecretValue, _: &[Destination], _: &SecretContext) -> Result<()> {
        Err(ErrorCode::AuthRequired)
    }
    async fn release(&self, _: &SecretRef, _: &SecretContext) -> Result<SecretValue> {
        Err(ErrorCode::AuthRequired)
    }
    /// Succeeds only when the file already lists every server.
    async fn bind(&self, reference: &SecretRef, to: &[Destination], context: &SecretContext) -> Result<()> {
        self.bound(reference, to, context).map(drop)
    }
}
