use super::{validate_reference, Destination, SecretAdmin, SecretContext, SecretStore, SecretValue, MAX_SECRET_BYTES};
use crate::accounts::model::SecretRef;
use crate::retrieval::errors::{ErrorCode, Result};
use async_trait::async_trait;
use serde::Serialize;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KeychainRequest {
    pub operation: &'static str,
    pub service: String,
    pub account: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Zeroizing<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destinations: Option<String>,
}

#[async_trait(?Send)]
pub trait KeychainRunner {
    async fn run(&self, request: KeychainRequest, context: &SecretContext) -> Result<Zeroizing<Vec<u8>>>;
}

/// A fixed binary, no shell, no secrets in arguments or environment, and bounded private pipes.
pub struct HelperRunner {
    executable: Option<PathBuf>,
}
impl HelperRunner {
    pub fn new(executable: PathBuf) -> Self {
        Self { executable: Some(executable) }
    }
}
impl Default for HelperRunner {
    /// The helper sits beside the real `dispatch` executable. Nothing a caller sets can move it.
    fn default() -> Self {
        let own = std::env::current_exe().and_then(|path| path.canonicalize()).ok();
        Self { executable: own.and_then(|path| Some(path.parent()?.join("dispatch-keychain"))) }
    }
}
#[async_trait(?Send)]
impl KeychainRunner for HelperRunner {
    async fn run(&self, request: KeychainRequest, context: &SecretContext) -> Result<Zeroizing<Vec<u8>>> {
        let timeout = context.timeout()?;
        let input = Zeroizing::new(serde_json::to_vec(&request).map_err(|_| ErrorCode::InvalidConfig)?);
        if input.len() > 131_072 {
            return Err(ErrorCode::InvalidConfig);
        }
        let denied = |_| ErrorCode::AuthRequired;
        let exchange = async {
            let mut command = tokio::process::Command::new(self.executable.as_ref().ok_or(ErrorCode::AuthRequired)?);
            command.env_clear().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
            let mut child = command.spawn().map_err(denied)?;
            let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
                return Err(ErrorCode::AuthRequired);
            };
            let mut output = Zeroizing::new(Vec::with_capacity(MAX_SECRET_BYTES + 1));
            let write = async {
                stdin.write_all(&input).await?;
                stdin.shutdown().await?;
                drop(stdin);
                Ok(())
            };
            let read = async {
                stdout.take(MAX_SECRET_BYTES as u64 + 1).read_to_end(&mut output).await?;
                // Fail the exchange, killing the helper, instead of waiting for it to exit.
                if output.len() > MAX_SECRET_BYTES {
                    return Err(std::io::Error::other("oversized"));
                }
                Ok(())
            };
            tokio::try_join!(write, read).map_err(denied)?;
            let status = child.wait().await.map_err(denied)?;
            status.success().then_some(output).ok_or(ErrorCode::AuthRequired)
        };
        tokio::select! {
            biased;
            () = context.cancel.cancelled() => Err(ErrorCode::Cancelled),
            () = tokio::time::sleep(timeout) => Err(ErrorCode::Timeout),
            result = exchange => result,
        }
    }
}

pub struct KeychainStore {
    runner: Box<dyn KeychainRunner>,
    supported: bool,
}
impl KeychainStore {
    pub fn new(runner: Box<dyn KeychainRunner>, supported: bool) -> Self {
        Self { runner, supported }
    }
    async fn execute(
        &self,
        reference: &SecretRef,
        context: &SecretContext,
        operation: &'static str,
        destinations: Option<&[Destination]>,
        value: Option<&SecretValue>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        context.timeout()?;
        validate_reference(reference)?;
        let SecretRef::Keychain { service, account } = reference else { return Err(ErrorCode::InvalidConfig) };
        let bound =
            destinations.map(|list| list.iter().map(Destination::encode).collect::<Result<Vec<_>>>()).transpose()?;
        if !self.supported {
            return Err(ErrorCode::AuthRequired);
        }
        let request = KeychainRequest {
            operation,
            service: service.clone(),
            account: account.clone(),
            value: value.map(|value| Zeroizing::new(value.reveal().to_owned())),
            destinations: bound.map(|list| list.join(" ")),
        };
        self.runner.run(request, context).await.map_err(|code| match code {
            ErrorCode::Cancelled | ErrorCode::Timeout => code,
            _ => ErrorCode::AuthRequired,
        })
    }
}
impl Default for KeychainStore {
    fn default() -> Self {
        Self::new(Box::<HelperRunner>::default(), cfg!(target_os = "macos"))
    }
}
fn decode(output: &[u8]) -> Result<SecretValue> {
    if output.len() > MAX_SECRET_BYTES {
        return Err(ErrorCode::AuthRequired);
    }
    SecretValue::new(std::str::from_utf8(output).map_err(|_| ErrorCode::AuthRequired)?)
}
#[async_trait(?Send)]
impl SecretStore for KeychainStore {
    async fn resolve(
        &self,
        reference: &SecretRef,
        destination: &Destination,
        context: &SecretContext,
    ) -> Result<SecretValue> {
        decode(&self.execute(reference, context, "get", Some(std::slice::from_ref(destination)), None).await?)
    }
}
#[async_trait(?Send)]
impl SecretAdmin for KeychainStore {
    async fn create(
        &self,
        reference: &SecretRef,
        value: &SecretValue,
        to: &[Destination],
        context: &SecretContext,
    ) -> Result<()> {
        self.execute(reference, context, "create", Some(to), Some(value)).await.map(drop)
    }
    async fn release(&self, reference: &SecretRef, context: &SecretContext) -> Result<SecretValue> {
        decode(&self.execute(reference, context, "release", None, None).await?)
    }
    async fn bind(&self, reference: &SecretRef, to: &[Destination], context: &SecretContext) -> Result<()> {
        self.execute(reference, context, "bind", Some(to), None).await.map(drop)
    }
}
