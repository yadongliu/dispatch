//! Typed views of validated accounts. Field order is the persisted key order.

use super::schemas::STORED_ACCOUNT;
use crate::retrieval::errors::{ErrorCode, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    Read,
    Send,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SecretRef {
    Env { name: String },
    Keychain { service: String, account: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Auth {
    pub kind: String,
    pub secret_ref: SecretRef,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub secure: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImapProfile {
    pub imap: Server,
    pub auth: Auth,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_moves: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_read_status: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "lowercase")]
pub enum RetrievalProfile {
    Imap(ImapProfile),
    Gmail { auth: Auth },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages_per_hour: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipients_per_day: Option<usize>,
}

/// Who may be named as sender, and the operator's optional restrictions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub allowed_from: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_recipients: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<VolumeLimits>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "lowercase")]
pub enum SubmissionProfile {
    Smtp {
        smtp: Server,
        auth: Auth,
        #[serde(flatten)]
        policy: Policy,
    },
    Gmail {
        auth: Auth,
        #[serde(flatten)]
        policy: Policy,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    pub email: String,
    pub capabilities: Vec<Capability>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrieval: Option<RetrievalProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submission: Option<SubmissionProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_id: Option<String>,
}

impl RetrievalProfile {
    pub fn auth(&self) -> &Auth {
        match self {
            RetrievalProfile::Imap(profile) => &profile.auth,
            RetrievalProfile::Gmail { auth } => auth,
        }
    }
    pub fn imap(&self) -> Option<&ImapProfile> {
        match self {
            RetrievalProfile::Imap(profile) => Some(profile),
            RetrievalProfile::Gmail { .. } => None,
        }
    }
    pub fn backend(&self) -> &'static str {
        match self {
            RetrievalProfile::Imap(_) => "imap",
            RetrievalProfile::Gmail { .. } => "gmail",
        }
    }
}
impl SubmissionProfile {
    pub fn auth(&self) -> &Auth {
        match self {
            SubmissionProfile::Smtp { auth, .. } | SubmissionProfile::Gmail { auth, .. } => auth,
        }
    }
    pub fn policy(&self) -> &Policy {
        match self {
            SubmissionProfile::Smtp { policy, .. } | SubmissionProfile::Gmail { policy, .. } => policy,
        }
    }
    pub fn policy_mut(&mut self) -> &mut Policy {
        match self {
            SubmissionProfile::Smtp { policy, .. } | SubmissionProfile::Gmail { policy, .. } => policy,
        }
    }
    pub fn backend(&self) -> &'static str {
        match self {
            SubmissionProfile::Smtp { .. } => "smtp",
            SubmissionProfile::Gmail { .. } => "gmail",
        }
    }
}
impl Account {
    pub fn parse(input: &Value) -> Result<Self> {
        let value = STORED_ACCOUNT.parse(input).map_err(|_| ErrorCode::InvalidConfig)?;
        serde_json::from_value(value).map_err(|_| ErrorCode::InvalidConfig)
    }
    /// Checks again what the types alone do not guarantee, such as capabilities matching profiles.
    pub fn validated(&self) -> Result<Self> {
        Self::parse(&self.to_value())
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("accounts serialize")
    }
    pub fn can(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
    pub fn imap(&self) -> Option<&ImapProfile> {
        self.retrieval.as_ref()?.imap()
    }
    /// Names the account's send and move records. It stays the same when the account is renamed.
    pub fn history_key(&self) -> &str {
        self.history_id.as_deref().unwrap_or(&self.id)
    }
}
