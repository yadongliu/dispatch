//! Bounded input from files and standard input.

use crate::operation::Context;
use crate::retrieval::errors::{ErrorCode, Result};
use crate::submission::schemas::{parse_json, parse_submission_json, submission_limits};
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

const IMPORT_BYTES: usize = 65536;

/// No stdin, FIFOs, directories, symlinks, or unbounded imports.
fn read_file(path: &str, context: &Context, most: usize, invalid: ErrorCode) -> Result<Value> {
    context.check()?;
    if path.is_empty() || path == "-" {
        return Err(ErrorCode::InvalidArgument);
    }
    let read = || {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = vec![];
        file.take(most as u64 + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() <= most).then_some(bytes)
    };
    let bytes = read().ok_or(invalid)?;
    context.check()?;
    parse_json(&bytes).ok_or(invalid)
}
pub fn read_account_file(path: &str, context: &Context) -> Result<Value> {
    read_file(path, context, IMPORT_BYTES, ErrorCode::InvalidConfig)
}
pub async fn read_message(path: &str, context: &Context) -> Result<Value> {
    if path != "-" {
        return read_file(path, context, submission_limits::INPUT_BYTES, ErrorCode::InvalidPayload);
    }
    let (done, input) = tokio::sync::oneshot::channel();
    // Cannot be interrupted, so it may outlive the deadline until the process exits.
    std::thread::spawn(move || {
        let mut bytes = vec![];
        let read = std::io::stdin().take(submission_limits::INPUT_BYTES as u64 + 1).read_to_end(&mut bytes);
        let _ = done.send(read.ok().map(|_| bytes));
    });
    context
        .run(async {
            let bytes = input.await.ok().flatten().ok_or(ErrorCode::InternalError)?;
            parse_submission_json(&bytes)
        })
        .await
}
