pub mod compose;
pub mod gateway;
pub mod journal;
pub mod policy;
pub mod schemas;
mod service;
pub mod smtp;

pub use service::{MessageSource, SubmissionService};
