//! What a mail provider must offer for retrieval, and the limits that every request carries.

use super::errors::{ErrorCode, Result};
use super::identifiers::SearchRequest;
use super::schemas::limits;
use crate::accounts::model::Account;
use crate::operation::Context;
use async_trait::async_trait;
use serde_json::Value;

#[derive(Clone, Copy, Debug)]
pub struct Budgets {
    pub transfer_bytes: usize,
    pub result_bytes: usize,
    pub scanned_candidates: usize,
}
impl Default for Budgets {
    fn default() -> Self {
        Self {
            transfer_bytes: limits::TRANSFER_BYTES,
            result_bytes: limits::RESULT_BYTES,
            scanned_candidates: limits::SCANNED_CANDIDATES,
        }
    }
}
impl Budgets {
    pub fn check(&self) -> Result<()> {
        let most = Budgets::default();
        let valid = |value: usize, most: usize| (1..=most).contains(&value);
        let all = valid(self.transfer_bytes, most.transfer_bytes)
            && valid(self.result_bytes, most.result_bytes)
            && valid(self.scanned_candidates, most.scanned_candidates);
        all.then_some(()).ok_or(ErrorCode::InvalidArgument)
    }
    pub fn check_result(&self, result: &Value) -> Result<()> {
        if result.to_string().len() > self.result_bytes {
            Err(ErrorCode::BudgetExceeded)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BodyFormat {
    Text,
    Html,
}
impl BodyFormat {
    pub fn name(self) -> &'static str {
        match self {
            BodyFormat::Text => "text",
            BodyFormat::Html => "html",
        }
    }
}
#[derive(Clone, Debug)]
pub struct GetRequest {
    pub account: String,
    pub id: String,
    /// `None` returns the metadata alone.
    pub body: Option<BodyFormat>,
    pub max_bytes: usize,
    pub timeout_ms: u64,
}
impl GetRequest {
    pub fn parse(input: &Value) -> Result<Self> {
        let parsed = super::schemas::validate(&super::schemas::GET_INPUT, input)?;
        let text = |key: &str| parsed[key].as_str().unwrap_or_default().to_owned();
        Ok(Self {
            account: text("account"),
            id: text("id"),
            body: match parsed["body"].as_str() {
                Some("text") => Some(BodyFormat::Text),
                Some("html") => Some(BodyFormat::Html),
                _ => None,
            },
            max_bytes: parsed["maxBytes"].as_u64().unwrap_or_default() as usize,
            timeout_ms: parsed["timeoutMs"].as_u64().unwrap_or_default(),
        })
    }
}

/// Bound to one account. Each call returns a success envelope.
#[async_trait(?Send)]
pub trait RetrievalGateway {
    async fn list_folders(&self, context: &Context, budgets: &Budgets) -> Result<Value>;
    async fn search(&self, request: &SearchRequest, context: &Context, budgets: &Budgets) -> Result<Value>;
    async fn get(&self, request: &GetRequest, context: &Context, budgets: &Budgets) -> Result<Value>;
}
pub type GatewayFactory = Box<dyn Fn(&Account) -> Result<Box<dyn RetrievalGateway>>>;
