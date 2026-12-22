use super::files::*;
use crate::accounts::model::Account;
use crate::accounts::schemas::STORED_ACCOUNT;
use crate::retrieval::errors::{ErrorCode, Result};
use crate::retrieval::schemas::schemas;
use crate::schema::{array, literal, object};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

schemas! {
    ACCOUNT_CONFIG = object([("version", literal(2)), ("accounts", array(STORED_ACCOUNT.clone()).max(1000))]);
}
pub const CONFIG_BYTE_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccountConfig {
    version: u8,
    pub accounts: Vec<Account>,
}
impl AccountConfig {
    pub fn new(accounts: Vec<Account>) -> Self {
        Self { version: 2, accounts }
    }
    pub fn find(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|account| account.id == id)
    }
}
impl From<AccountConfig> for Value {
    fn from(config: AccountConfig) -> Value {
        serde_json::to_value(config).expect("configuration serializes")
    }
}

/// Lexical, like the paths users type: `..` never consults the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other),
        }
    }
    result
}

/// An explicit directory, then `DISPATCH_CONFIG_DIR`, then `~/.dispatch`.
pub fn resolve_config_root(explicit: Option<&str>, env: Option<OsString>, home: &Path, cwd: &Path) -> Result<PathBuf> {
    let selected = match (explicit, env) {
        (Some(path), _) => PathBuf::from(path),
        (None, Some(path)) => PathBuf::from(path),
        (None, None) => home.join(".dispatch"),
    };
    let bytes = selected.as_os_str().as_bytes();
    if selected.to_string_lossy().trim().is_empty() || bytes.contains(&0) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(normalize(&cwd.join(selected)))
}

pub fn validate_account_config(input: &Value) -> Result<AccountConfig> {
    if input["version"] == "1.0.0" {
        return Err(ErrorCode::ConfigMigrationRequired);
    }
    let parsed = ACCOUNT_CONFIG.parse(input).map_err(|_| ErrorCode::InvalidConfig)?;
    let config: AccountConfig = serde_json::from_value(parsed).map_err(|_| ErrorCode::InvalidConfig)?;
    // Two accounts sharing one history would share request IDs and sending limits.
    let unique = |key: fn(&Account) -> &str| {
        config.accounts.iter().map(key).collect::<HashSet<_>>().len() == config.accounts.len()
    };
    if !unique(|account| &account.id) || !unique(Account::history_key) {
        return Err(ErrorCode::InvalidConfig);
    }
    Ok(config)
}

/// V2-only persistence. No active account, secret resolution, or read-time writes.
#[derive(Clone)]
pub struct AccountConfigRepository {
    pub root: PathBuf,
    pub path: PathBuf,
    lock_path: PathBuf,
    lock_timeout: Duration,
}

/// Removes what an update leaves behind, also when the update is dropped halfway.
#[derive(Default)]
struct Cleanup {
    lock: Option<PathBuf>,
    temporary: Option<PathBuf>,
}
impl Cleanup {
    fn finish(&mut self) -> std::io::Result<()> {
        let removed = self.temporary.take().map_or(Ok(()), fs::remove_file);
        let unlocked = self.lock.take().map_or(Ok(()), fs::remove_dir);
        removed.and(unlocked)
    }
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn is_plain_dir(path: &Path) -> std::io::Result<bool> {
    fs::symlink_metadata(path).map(|stat| stat.is_dir())
}

impl AccountConfigRepository {
    pub fn new(root: &Path) -> Result<Self> {
        Self::with_lock_timeout(root, 5000)
    }
    pub fn with_lock_timeout(root: &Path, timeout_ms: u64) -> Result<Self> {
        if !root.is_absolute() || root.as_os_str().as_bytes().contains(&0) || !(1..=120_000).contains(&timeout_ms) {
            return Err(ErrorCode::InvalidArgument);
        }
        let root = normalize(root);
        Ok(Self {
            path: root.join("config.json"),
            lock_path: root.join(".config-v2.lock"),
            root,
            lock_timeout: Duration::from_millis(timeout_ms),
        })
    }

    pub fn read(&self) -> Result<AccountConfig> {
        // Reject a symlinked root or config rather than accidentally reading another store.
        match is_plain_dir(&self.root) {
            Ok(true) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(AccountConfig::new(vec![])),
            _ => return Err(ErrorCode::InvalidConfig),
        }
        match read_bounded(&self.path, CONFIG_BYTE_LIMIT)? {
            None => Ok(AccountConfig::new(vec![])),
            Some(file) => {
                validate_account_config(&serde_json::from_str(&file.text).map_err(|_| ErrorCode::InvalidConfig)?)
            }
        }
    }

    /// Re-reads under the interprocess lock. A failed transform or validation leaves the file intact.
    pub async fn update(&self, transform: impl AsyncFnOnce(AccountConfig) -> Result<Value>) -> Result<AccountConfig> {
        // Fail before creating a lock or changing permissions on legacy or corrupt stores.
        self.read()?;
        let invalid = |_| ErrorCode::InvalidConfig;
        create_private_dir(&self.root, true).map_err(invalid)?;
        if !is_plain_dir(&self.root).map_err(invalid)? {
            return Err(ErrorCode::InvalidConfig);
        }
        fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700)).map_err(invalid)?;
        let mut cleanup = Cleanup::default();
        let deadline = Instant::now() + self.lock_timeout;
        loop {
            match create_private_dir(&self.lock_path, false) {
                Ok(()) => break,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(ErrorCode::Timeout);
                    }
                    tokio::time::sleep(left.min(Duration::from_millis(25))).await;
                }
                Err(_) => return Err(ErrorCode::InvalidConfig),
            }
        }
        cleanup.lock = Some(self.lock_path.clone());
        let next = validate_account_config(&transform(self.read()?).await?)?;
        let serialized = serde_json::to_string_pretty(&next).map_err(|_| ErrorCode::InvalidConfig)? + "\n";
        if serialized.len() > CONFIG_BYTE_LIMIT {
            return Err(ErrorCode::InvalidConfig);
        }
        let temporary = self.root.join(format!(".config-{}.tmp", random_uuid()));
        cleanup.temporary = Some(temporary.clone());
        write_private_file(&temporary, serialized.as_bytes()).map_err(invalid)?;
        fs::rename(&temporary, &self.path).map_err(invalid)?;
        cleanup.temporary = None;
        // Persist the directory entry on supported POSIX filesystems.
        sync_dir(&self.root).map_err(invalid)?;
        cleanup.finish().map_err(invalid)?;
        Ok(next)
    }

    /// Replaces every account, for setup and tests.
    pub async fn replace(&self, accounts: &[Value]) -> Result<AccountConfig> {
        self.update(async |_| Ok(json!({ "version": 2, "accounts": accounts }))).await
    }
}
