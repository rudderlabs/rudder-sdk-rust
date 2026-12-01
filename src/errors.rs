//! Errors which may arise from this crate.

use crate::retry::RetryReason;
use std::time::Duration;
use thiserror::Error;

/// An enum of errors this crate may produce.
#[derive(Debug, Error)]
pub enum Error {
    /// The given message is too large to be sent to RudderStack's API.
    #[error("message too large: {0}")]
    MessageTooLarge(String),

    /// The request failed client-side validation or received a terminal HTTP response.
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    /// Transport or HTTP client error returned by reqwest when delivery did not stop on a retry budget.
    #[error("error sending request: {0}")]
    SendRequestError(#[from] reqwest::Error),

    /// The synchronous client refused a retry wait that exceeded its blocking delay limit.
    #[error("retryable delivery deferred ({reason}); selected delay {selected_delay:?} exceeds blocking limit")]
    RetryableLater {
        /// Normalized retry reason from the failed delivery attempt.
        reason: RetryReason,
        /// Full parsed `Retry-After` duration from the server when present.
        retry_after: Option<Duration>,
        /// Total delay selected for the next retry before refusing to block.
        selected_delay: Duration,
    },

    /// Delivery stopped because the retry attempt limit or elapsed-time budget was exhausted.
    #[error("retries exhausted after {attempts} attempt(s) in {elapsed:?} ({reason})")]
    RetryExhausted {
        /// Normalized retry reason for the exhaustion.
        reason: RetryReason,
        /// Number of HTTP attempts actually started.
        attempts: u32,
        /// Elapsed monotonic time from the first attempt start.
        elapsed: Duration,
        /// Full parsed `Retry-After` duration from the server when present.
        retry_after: Option<Duration>,
    },
}
