//! One deadline and one cancellation signal per operation, covering every step it takes.

use crate::retrieval::errors::{ErrorCode, Result};
use std::future::Future;
use std::time::{Duration, Instant};
pub use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Context {
    pub cancel: CancellationToken,
    pub deadline: Instant,
}

impl Context {
    pub fn check(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(ErrorCode::Timeout);
        }
        Ok(())
    }
    /// Time left, never zero, for a step that takes its own timeout.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))
    }
    async fn ended(&self) -> ErrorCode {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => ErrorCode::Cancelled,
            () = tokio::time::sleep_until(self.deadline.into()) => ErrorCode::Timeout,
        }
    }
    /// Drops the task, and with it every socket the task owns, when time runs out or the caller cancels.
    pub async fn run<T>(&self, task: impl Future<Output = Result<T>>) -> Result<T> {
        self.check()?;
        let value = tokio::select! {
            biased;
            error = self.ended() => return Err(error),
            result = task => result?,
        };
        self.check()?;
        Ok(value)
    }
}

pub const MAX_TIMEOUT_MS: u64 = 120_000;

/// Starts the clock. The timeout is bounded here so no caller can wait indefinitely.
pub fn begin(cancel: &CancellationToken, timeout_ms: u64, max_ms: u64) -> Result<Context> {
    if timeout_ms < 1 || timeout_ms > max_ms {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(Context { cancel: cancel.clone(), deadline: Instant::now() + Duration::from_millis(timeout_ms) })
}
