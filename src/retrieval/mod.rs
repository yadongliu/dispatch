pub mod body;
pub mod discovery;
pub mod errors;
pub mod gateway;
pub mod gmail_client;
pub mod gmail_gateway;
mod gmail_message;
pub mod html;
pub mod identifiers;
pub mod imap_gateway;
pub mod imap_metadata;
pub mod imap_operation;
pub mod read_status;
pub mod schemas;
mod service;

pub use read_status::ReadStatusService;
pub use service::RetrievalService;
