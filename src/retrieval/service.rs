//! Retrieval for the account that each request names. There is no default account, and nothing here
//! changes the configuration.

use super::errors::{failure, ErrorCode, Result};
use super::gateway::{Budgets, GatewayFactory, GetRequest, RetrievalGateway};
use super::gmail_gateway::{GmailGateway, GmailOptions};
use super::identifiers::{decode_retrieval_reference, resolve_search_request};
use super::imap_gateway::ImapGateway;
use super::imap_operation::ImapOptions;
use super::schemas::{validate, FOLDER_LIST_INPUT};
use crate::accounts::model::{Account, Capability, RetrievalProfile};
use crate::config::AccountConfigRepository;
use crate::operation::{begin, CancellationToken, Context, MAX_TIMEOUT_MS};
use serde_json::Value;

pub struct RetrievalService {
    repository: AccountConfigRepository,
    gateway: GatewayFactory,
}
fn default_gateway(account: &Account) -> Result<Box<dyn RetrievalGateway>> {
    match &account.retrieval {
        Some(RetrievalProfile::Gmail { .. }) => Ok(Box::new(GmailGateway::new(account, GmailOptions::default()))),
        _ => Ok(Box::new(ImapGateway::new(account, ImapOptions::default())?)),
    }
}
impl RetrievalService {
    pub fn new(repository: AccountConfigRepository) -> Self {
        Self::with(repository, Box::new(default_gateway))
    }
    pub fn with(repository: AccountConfigRepository, gateway: GatewayFactory) -> Self {
        Self { repository, gateway }
    }
    async fn run(
        &self,
        account: &str,
        timeout_ms: u64,
        cancel: &CancellationToken,
        task: impl AsyncFnOnce(&dyn RetrievalGateway, &Context, &Budgets) -> Result<Value>,
    ) -> Result<Value> {
        let context = begin(cancel, timeout_ms, MAX_TIMEOUT_MS)?;
        context
            .run(async {
                let config = self.repository.read()?;
                let account = config.find(account).ok_or(ErrorCode::AccountNotConfigured)?;
                if !account.can(Capability::Read) {
                    return Err(ErrorCode::CapabilityDisabled);
                }
                let gateway = (self.gateway)(account)?;
                task(gateway.as_ref(), &context, &Budgets::default()).await
            })
            .await
    }
    pub async fn list_folders(&self, input: &Value, cancel: &CancellationToken) -> Value {
        let result = async {
            let request = validate(&FOLDER_LIST_INPUT, input)?;
            let account = request["account"].as_str().unwrap_or_default();
            let timeout = request["timeoutMs"].as_u64().unwrap_or_default();
            self.run(account, timeout, cancel, async |gateway, context, budgets| {
                gateway.list_folders(context, budgets).await
            })
            .await
        };
        result.await.unwrap_or_else(failure)
    }
    pub async fn search(&self, input: &Value, cancel: &CancellationToken) -> Value {
        let result = async {
            let request = resolve_search_request(input)?;
            self.run(&request.account, request.timeout_ms, cancel, async |gateway, context, budgets| {
                gateway.search(&request, context, budgets).await
            })
            .await
        };
        result.await.unwrap_or_else(failure)
    }
    pub async fn get(&self, input: &Value, cancel: &CancellationToken) -> Value {
        let result = async {
            let request = GetRequest::parse(input)?;
            decode_retrieval_reference(&request.id, &request.account)?;
            self.run(&request.account, request.timeout_ms, cancel, async |gateway, context, budgets| {
                gateway.get(&request, context, budgets).await
            })
            .await
        };
        result.await.unwrap_or_else(failure)
    }
}
