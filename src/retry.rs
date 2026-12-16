//! Shared retry configuration, classification, scheduling, and metadata helpers.

use crate::errors::Error as AnalyticsError;
use rand::Rng;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use reqwest::StatusCode;
use std::fmt;
use std::time::Duration;

/// SDK-owned maximum duration the synchronous client may block for a single retry wait.
pub const SYNC_MAX_BLOCKING_RETRY_DELAY: Duration = Duration::from_secs(5);

/// Minimum allowed retries after the initial request (retry is mandatory).
pub const MIN_MAX_RETRIES: u32 = 1;
/// Maximum allowed retries after the initial request.
pub const MAX_MAX_RETRIES: u32 = 10;

/// Minimum allowed elapsed retry budget.
pub const MIN_MAX_ELAPSED_RETRY_TIME: Duration = Duration::from_millis(100);
/// Maximum allowed elapsed retry budget.
pub const MAX_MAX_ELAPSED_RETRY_TIME: Duration = Duration::from_secs(300);

/// Minimum allowed base retry delay.
pub const MIN_BASE_DELAY: Duration = Duration::from_millis(10);
/// Maximum allowed base retry delay.
pub const MAX_BASE_DELAY: Duration = Duration::from_secs(30);

/// Maximum allowed client backoff cap.
pub const MAX_BACKOFF_DELAY_CAP: Duration = Duration::from_secs(300);

/// Minimum allowed positive jitter ratio.
pub const MIN_JITTER_RATIO: f64 = 0.0;
/// Maximum allowed positive jitter ratio.
pub const MAX_JITTER_RATIO: f64 = 1.0;

pub(crate) const HEADER_RETRY_ATTEMPT: &str = "rsa-retry-attempt";
pub(crate) const HEADER_SINCE_LAST_ATTEMPT: &str = "rsa-since-last-attempt";
pub(crate) const HEADER_SINCE_FIRST_ATTEMPT: &str = "rsa-since-first-attempt";
pub(crate) const HEADER_RETRY_REASON: &str = "rsa-retry-reason";

/// Configuration for retrying transient delivery failures.
///
/// Retries are mandatory for retryable failures. Any out-of-range values are
/// clamped to SDK-owned bounds when the client is constructed.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryConfig {
    /// Number of retries after the initial request. Clamped to `1..=10` (default `3`).
    pub max_retries: u32,
    /// Maximum elapsed monotonic time from the first attempt start, including
    /// requests, response-body reads, and retry waits. Clamped to `100ms..=300s` (default `30s`).
    pub max_elapsed_retry_time: Duration,
    /// Base delay for the first retry before jitter. Clamped to `10ms..=30s` (default `100ms`).
    pub base_delay: Duration,
    /// Maximum delay from the SDK's exponential backoff calculation.
    /// Clamped to `base_delay..=300s` (default `30s`).
    pub max_backoff_delay: Duration,
    /// Positive jitter ratio added to the selected delay floor (`0.2` means up to +20%).
    /// Clamped to `0.0..=1.0`; non-finite values clamp to `0.0` (default `0.2`).
    pub jitter_ratio: f64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            max_elapsed_retry_time: Duration::from_secs(30),
            base_delay: Duration::from_millis(100),
            max_backoff_delay: Duration::from_secs(30),
            jitter_ratio: 0.2,
        }
    }
}

impl RetryConfig {
    /// Validate and clamp user-provided retry options to SDK-owned bounds.
    pub fn validated(&self) -> Self {
        let max_retries = self.max_retries.clamp(MIN_MAX_RETRIES, MAX_MAX_RETRIES);
        let max_elapsed_retry_time = self
            .max_elapsed_retry_time
            .clamp(MIN_MAX_ELAPSED_RETRY_TIME, MAX_MAX_ELAPSED_RETRY_TIME);
        let base_delay = self.base_delay.clamp(MIN_BASE_DELAY, MAX_BASE_DELAY);
        let max_backoff_delay = self
            .max_backoff_delay
            .clamp(base_delay, MAX_BACKOFF_DELAY_CAP);
        let jitter_ratio = if self.jitter_ratio.is_finite() {
            self.jitter_ratio.clamp(MIN_JITTER_RATIO, MAX_JITTER_RATIO)
        } else {
            MIN_JITTER_RATIO
        };

        Self {
            max_retries,
            max_elapsed_retry_time,
            base_delay,
            max_backoff_delay,
            jitter_ratio,
        }
    }

    /// Total HTTP attempts permitted (initial attempt plus retries).
    pub fn max_total_attempts(&self) -> u32 {
        self.max_retries.saturating_add(1)
    }
}

/// Normalized retry reason matching the cross-SDK HTTP retry specification vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryReason {
    /// Transport/network failure with no response (DNS, connect, TLS, reset, I/O).
    ClientNetwork,
    /// Connect, read, or request deadline timeout.
    ClientTimeout,
    /// Unknown transport failure where retrying is safer than dropping.
    ClientUnknown,
    /// Retryable HTTP status code (e.g. `429` -> `"server-429"`, `503` -> `"server-503"`).
    ServerStatus(u16),
}

impl fmt::Display for RetryReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RetryReason::ClientNetwork => write!(f, "client-network"),
            RetryReason::ClientTimeout => write!(f, "client-timeout"),
            RetryReason::ClientUnknown => write!(f, "client-unknown"),
            RetryReason::ServerStatus(code) => write!(f, "server-{}", code),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalReason {
    BadRequest,
    InvalidWriteKey,
    Forbidden,
    NotFound,
    PayloadTooLarge,
    UnsupportedMediaType,
    UnprocessablePayload,
    ProtocolIncompatible,
}

impl TerminalReason {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            TerminalReason::BadRequest => "bad-request",
            TerminalReason::InvalidWriteKey => "invalid-write-key",
            TerminalReason::Forbidden => "forbidden",
            TerminalReason::NotFound => "not-found",
            TerminalReason::PayloadTooLarge => "payload-too-large",
            TerminalReason::UnsupportedMediaType => "unsupported-media-type",
            TerminalReason::UnprocessablePayload => "unprocessable-payload",
            TerminalReason::ProtocolIncompatible => "protocol-incompatible",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeliveryDecision {
    Success,
    Retryable {
        reason: RetryReason,
        status_code: Option<u16>,
        retry_after: Option<Duration>,
    },
    Terminal {
        reason: TerminalReason,
        status_code: Option<u16>,
        status_text: Option<&'static str>,
        server_message: Option<String>,
    },
}

pub(crate) const MAX_ERROR_BODY_BYTES: usize = 65_536;

pub(crate) fn extract_server_reason(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(trimmed) {
        for key in ["error", "message", "detail", "reason"] {
            if let Some(value) = map.get(key).and_then(|v| v.as_str()) {
                let candidate = value.trim();
                if !candidate.is_empty() {
                    return Some(candidate.to_string());
                }
            }
        }
    }
    Some(trimmed.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuntimeProfile {
    AsyncNoQueue,
    #[cfg(any(feature = "sync", test))]
    SyncNoQueue,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn classify_response(status: StatusCode, headers: &HeaderMap) -> DeliveryDecision {
    classify_response_with_body(status, headers, None)
}

pub(crate) fn classify_response_with_body(
    status: StatusCode,
    headers: &HeaderMap,
    server_message: Option<String>,
) -> DeliveryDecision {
    let code = status.as_u16();
    let status_text = status.canonical_reason();
    if status.is_success() {
        return DeliveryDecision::Success;
    }

    match code {
        400 => DeliveryDecision::Terminal {
            reason: TerminalReason::BadRequest,
            status_code: Some(code),
            status_text,
            server_message,
        },
        401 => DeliveryDecision::Terminal {
            reason: TerminalReason::InvalidWriteKey,
            status_code: Some(code),
            status_text,
            server_message,
        },
        403 => DeliveryDecision::Terminal {
            reason: TerminalReason::Forbidden,
            status_code: Some(code),
            status_text,
            server_message,
        },
        404 => DeliveryDecision::Terminal {
            reason: TerminalReason::NotFound,
            status_code: Some(code),
            status_text,
            server_message,
        },
        413 => DeliveryDecision::Terminal {
            reason: TerminalReason::PayloadTooLarge,
            status_code: Some(code),
            status_text,
            server_message,
        },
        415 => DeliveryDecision::Terminal {
            reason: TerminalReason::UnsupportedMediaType,
            status_code: Some(code),
            status_text,
            server_message,
        },
        422 => DeliveryDecision::Terminal {
            reason: TerminalReason::UnprocessablePayload,
            status_code: Some(code),
            status_text,
            server_message,
        },
        // 429, the 4xx statuses not handled above, and all 5xx statuses.
        _ if status.is_client_error() || status.is_server_error() => DeliveryDecision::Retryable {
            reason: RetryReason::ServerStatus(code),
            status_code: Some(code),
            retry_after: parse_retry_after(headers),
        },
        _ => DeliveryDecision::Terminal {
            reason: TerminalReason::ProtocolIncompatible,
            status_code: Some(code),
            status_text,
            server_message,
        },
    }
}

pub(crate) fn classify_transport_error(err: &reqwest::Error) -> DeliveryDecision {
    let reason = if err.is_timeout() {
        RetryReason::ClientTimeout
    } else if err.is_connect() || err.is_request() || err.is_body() {
        RetryReason::ClientNetwork
    } else {
        RetryReason::ClientUnknown
    };

    DeliveryDecision::Retryable {
        reason,
        status_code: None,
        retry_after: None,
    }
}

/// Parse `Retry-After` delay-seconds on retryable responses.
///
/// Per `SDK-HTTP-RETRY-003`, only non-negative integer delay-seconds are
/// supported in V1; HTTP-date and invalid values return `None` so callers
/// fall back to normal exponential backoff.
pub(crate) fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
    let delay = parse_retry_after_value(value);
    if delay.is_none() {
        log::debug!("ignoring unsupported or invalid Retry-After header: {}", value);
    }
    delay
}

pub(crate) fn parse_retry_after_value(value: &str) -> Option<Duration> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seconds = trimmed.parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds))
}

pub(crate) fn compute_retry_delay_with_jitter(
    config: &RetryConfig,
    retry_attempt_index: u32,
    retry_after: Option<Duration>,
    jitter_unit: f64,
) -> Duration {
    let backoff = exponential_backoff(config, retry_attempt_index);
    let floor = match retry_after {
        Some(server_delay) => std::cmp::max(backoff, server_delay),
        None => backoff,
    };

    apply_positive_jitter(floor, config.jitter_ratio, jitter_unit)
}

pub(crate) fn sample_jitter_unit() -> f64 {
    rand::thread_rng().gen_range(0.0..=1.0)
}

fn exponential_backoff(config: &RetryConfig, retry_attempt_index: u32) -> Duration {
    if config.base_delay == Duration::ZERO {
        return Duration::ZERO;
    }

    let multiplier = 1u32.checked_shl(retry_attempt_index).unwrap_or(u32::MAX);
    config
        .base_delay
        .checked_mul(multiplier)
        .unwrap_or(config.max_backoff_delay)
        .min(config.max_backoff_delay)
}

fn apply_positive_jitter(floor: Duration, jitter_ratio: f64, jitter_unit: f64) -> Duration {
    if floor == Duration::ZERO || jitter_ratio <= 0.0 || !jitter_ratio.is_finite() {
        return floor;
    }

    let unit = if jitter_unit.is_finite() {
        jitter_unit.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let factor = jitter_ratio.clamp(0.0, 1.0) * unit;
    let jitter = duration_mul_f64_saturating(floor, factor);
    floor.checked_add(jitter).unwrap_or_else(max_duration)
}

fn duration_mul_f64_saturating(duration: Duration, factor: f64) -> Duration {
    if factor <= 0.0 || !factor.is_finite() {
        return Duration::ZERO;
    }

    let nanos = duration.as_nanos() as f64 * factor;
    if !nanos.is_finite() || nanos >= u128::MAX as f64 {
        return max_duration();
    }

    duration_from_nanos_saturating(nanos as u128)
}

fn duration_from_nanos_saturating(nanos: u128) -> Duration {
    let secs = nanos / 1_000_000_000;
    if secs > u64::MAX as u128 {
        return max_duration();
    }

    Duration::new(secs as u64, (nanos % 1_000_000_000) as u32)
}

fn max_duration() -> Duration {
    Duration::new(u64::MAX, 999_999_999)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RetryHeaderMetadata {
    pub(crate) attempt: u32,
    pub(crate) since_last_attempt_ms: u128,
    pub(crate) since_first_attempt_ms: u128,
    pub(crate) reason: RetryReason,
}

/// Build `Rsa-Retry-*` headers for retry attempts (`attempt >= 1`).
///
/// First attempts omit all retry metadata headers per `SDK-HTTP-RETRY-009`.
pub(crate) fn build_retry_headers(metadata: Option<&RetryHeaderMetadata>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let Some(meta) = metadata else {
        return headers;
    };
    if meta.attempt == 0 {
        return headers;
    }

    headers.insert(
        HeaderName::from_static(HEADER_RETRY_ATTEMPT),
        HeaderValue::from_str(&meta.attempt.to_string()).unwrap(),
    );
    headers.insert(
        HeaderName::from_static(HEADER_SINCE_LAST_ATTEMPT),
        HeaderValue::from_str(&meta.since_last_attempt_ms.to_string()).unwrap(),
    );
    headers.insert(
        HeaderName::from_static(HEADER_SINCE_FIRST_ATTEMPT),
        HeaderValue::from_str(&meta.since_first_attempt_ms.to_string()).unwrap(),
    );
    headers.insert(
        HeaderName::from_static(HEADER_RETRY_REASON),
        HeaderValue::from_str(&meta.reason.to_string()).unwrap(),
    );

    headers
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AttemptResolution {
    Completed,
    RetryAfter {
        delay: Duration,
        reason: RetryReason,
    },
}

/// Shared monotonic-deadline retry state machine used by both async and sync clients.
#[derive(Debug)]
pub(crate) struct RetryLoopState {
    config: RetryConfig,
    #[cfg_attr(not(any(feature = "sync", test)), allow(dead_code))]
    profile: RuntimeProfile,
    started_at: Duration,
    deadline: Duration,
    attempts: u32,
    first_attempt_at: Option<Duration>,
    last_attempt_at: Option<Duration>,
    last_reason: Option<RetryReason>,
    last_retry_after: Option<Duration>,
}

impl RetryLoopState {
    pub(crate) fn new(config: RetryConfig, profile: RuntimeProfile, started_at: Duration) -> Self {
        let deadline = started_at
            .checked_add(config.max_elapsed_retry_time)
            .unwrap_or_else(max_duration);
        Self {
            config,
            profile,
            started_at,
            deadline,
            attempts: 0,
            first_attempt_at: None,
            last_attempt_at: None,
            last_reason: None,
            last_retry_after: None,
        }
    }

    pub(crate) fn attempts(&self) -> u32 {
        self.attempts
    }

    pub(crate) fn max_total_attempts(&self) -> u32 {
        self.config.max_total_attempts()
    }

    /// Check the monotonic deadline before starting an HTTP attempt.
    ///
    /// Returns the remaining request timeout budget and retry headers (empty on
    /// attempt 1), or `RetryExhausted` without incrementing `attempts` if the
    /// deadline has already been reached (including after a late timer wakeup).
    pub(crate) fn prepare_attempt(
        &mut self,
        now: Duration,
    ) -> Result<(Duration, HeaderMap), AnalyticsError> {
        if now >= self.deadline {
            let elapsed = now.saturating_sub(self.started_at);
            return Err(AnalyticsError::RetryExhausted {
                reason: self.last_reason.unwrap_or(RetryReason::ClientTimeout),
                attempts: self.attempts,
                elapsed,
                retry_after: self.last_retry_after,
            });
        }

        let remaining = self.deadline.saturating_sub(now);
        let headers = if self.attempts == 0 {
            self.first_attempt_at = Some(now);
            build_retry_headers(None)
        } else {
            let first = self.first_attempt_at.unwrap_or(self.started_at);
            let last = self.last_attempt_at.unwrap_or(first);
            let meta = RetryHeaderMetadata {
                attempt: self.attempts,
                since_last_attempt_ms: now.saturating_sub(last).as_millis(),
                since_first_attempt_ms: now.saturating_sub(first).as_millis(),
                reason: self.last_reason.unwrap_or(RetryReason::ClientUnknown),
            };
            build_retry_headers(Some(&meta))
        };

        self.last_attempt_at = Some(now);
        Ok((remaining, headers))
    }

    /// Record a completed or timed-out attempt and determine the next action.
    pub(crate) fn evaluate_attempt(
        &mut self,
        now: Duration,
        decision: DeliveryDecision,
        jitter_unit: f64,
    ) -> Result<AttemptResolution, AnalyticsError> {
        self.attempts = self.attempts.saturating_add(1);
        let elapsed = now.saturating_sub(self.started_at);

        if matches!(decision, DeliveryDecision::Success) {
            return Ok(AttemptResolution::Completed);
        }

        // A complete response is always classified, even when the clock has
        // reached the deadline by the time it is inspected. Only a request that
        // the deadline interrupted carries `ClientTimeout` as its decision
        // reason, so the elapsed-budget check below reports `client-timeout`
        // for that case and the real reason for every other retryable outcome.
        match decision {
            DeliveryDecision::Success => Ok(AttemptResolution::Completed),
            DeliveryDecision::Terminal {
                reason,
                status_code,
                status_text,
                server_message,
            } => {
                let mut details = format!(
                    "status code: {}, attempts: {}, reason: {}",
                    status_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "none".to_string()),
                    self.attempts,
                    reason.as_str()
                );
                if let Some(text) = status_text {
                    details.push_str(&format!(", status text: {}", text));
                }
                if let Some(message) = server_message {
                    details.push_str(&format!(", server message: {}", message));
                }
                Err(AnalyticsError::InvalidRequest(details))
            }
            DeliveryDecision::Retryable {
                reason,
                retry_after,
                ..
            } => {
                self.last_reason = Some(reason);
                self.last_retry_after = retry_after;

                // The elapsed budget is spent: no wait or retry can start.
                if now >= self.deadline || self.attempts >= self.config.max_total_attempts() {
                    return Err(AnalyticsError::RetryExhausted {
                        reason,
                        attempts: self.attempts,
                        elapsed,
                        retry_after,
                    });
                }

                let retry_attempt_index = self.attempts.saturating_sub(1);
                let delay = compute_retry_delay_with_jitter(
                    &self.config,
                    retry_attempt_index,
                    retry_after,
                    jitter_unit,
                );

                // Sync profile checks the 5-second blocking cap before elapsed-fit
                // while attempt and elapsed budgets remain (`SDK-RUST-ASYNC-012`).
                #[cfg(any(feature = "sync", test))]
                if self.profile == RuntimeProfile::SyncNoQueue
                    && delay > SYNC_MAX_BLOCKING_RETRY_DELAY
                {
                    return Err(AnalyticsError::RetryableLater {
                        reason,
                        retry_after,
                        selected_delay: delay,
                    });
                }

                let remaining = self.deadline.saturating_sub(now);
                if delay >= remaining {
                    return Err(AnalyticsError::RetryExhausted {
                        reason,
                        attempts: self.attempts,
                        elapsed,
                        retry_after,
                    });
                }

                Ok(AttemptResolution::RetryAfter { delay, reason })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_retry_config_matches_ratified_bounds() {
        // Fixture: default_retry_budget_is_bounded (SDK-RUST-ASYNC-012)
        let config = RetryConfig::default();
        assert_eq!(config.max_retries, 3);
        assert_eq!(config.max_total_attempts(), 4);
        assert_eq!(config.max_elapsed_retry_time, Duration::from_secs(30));
        assert_eq!(config.base_delay, Duration::from_millis(100));
        assert_eq!(config.max_backoff_delay, Duration::from_secs(30));
        assert_eq!(config.jitter_ratio, 0.2);
        assert_eq!(SYNC_MAX_BLOCKING_RETRY_DELAY, Duration::from_secs(5));
    }

    #[test]
    fn retry_configuration_values_are_bounded() {
        // Fixture: retry_configuration_values_are_bounded (SDK-HTTP-RETRY-019)
        let unsafe_low = RetryConfig {
            max_retries: 0,
            max_elapsed_retry_time: Duration::ZERO,
            base_delay: Duration::ZERO,
            max_backoff_delay: Duration::ZERO,
            jitter_ratio: -0.5,
        }
        .validated();

        assert_eq!(unsafe_low.max_retries, MIN_MAX_RETRIES);
        assert_eq!(unsafe_low.max_elapsed_retry_time, MIN_MAX_ELAPSED_RETRY_TIME);
        assert_eq!(unsafe_low.base_delay, MIN_BASE_DELAY);
        assert_eq!(unsafe_low.max_backoff_delay, MIN_BASE_DELAY);
        assert_eq!(unsafe_low.jitter_ratio, 0.0);

        let unsafe_high = RetryConfig {
            max_retries: 1_000_000,
            max_elapsed_retry_time: Duration::from_secs(86_400),
            base_delay: Duration::from_secs(600),
            max_backoff_delay: Duration::from_secs(600),
            jitter_ratio: f64::NAN,
        }
        .validated();

        assert_eq!(unsafe_high.max_retries, MAX_MAX_RETRIES);
        assert_eq!(
            unsafe_high.max_elapsed_retry_time,
            MAX_MAX_ELAPSED_RETRY_TIME
        );
        assert_eq!(unsafe_high.base_delay, MAX_BASE_DELAY);
        assert_eq!(unsafe_high.max_backoff_delay, MAX_BACKOFF_DELAY_CAP);
        assert_eq!(unsafe_high.jitter_ratio, 0.0);

        let infinite_jitter = RetryConfig {
            jitter_ratio: f64::INFINITY,
            ..Default::default()
        }
        .validated();
        assert_eq!(infinite_jitter.jitter_ratio, 0.0);
    }

    #[test]
    fn retry_config_fixture_values_are_clamped() {
        // Fixtures: retry_config_low_values_are_clamped,
        // retry_config_high_values_are_clamped (SDK-RUST-ASYNC-014)
        let low = RetryConfig {
            max_retries: 0,
            max_elapsed_retry_time: Duration::from_millis(50),
            base_delay: Duration::from_millis(1),
            max_backoff_delay: Duration::from_millis(5),
            jitter_ratio: f64::NAN,
        }
        .validated();
        assert_eq!(
            low,
            RetryConfig {
                max_retries: 1,
                max_elapsed_retry_time: Duration::from_millis(100),
                base_delay: Duration::from_millis(10),
                max_backoff_delay: Duration::from_millis(10),
                jitter_ratio: 0.0,
            }
        );

        let high = RetryConfig {
            max_retries: 50,
            max_elapsed_retry_time: Duration::from_secs(3_600),
            base_delay: Duration::from_secs(60),
            max_backoff_delay: Duration::from_secs(600),
            jitter_ratio: 1.5,
        }
        .validated();
        assert_eq!(
            high,
            RetryConfig {
                max_retries: 10,
                max_elapsed_retry_time: Duration::from_secs(300),
                base_delay: Duration::from_secs(30),
                max_backoff_delay: Duration::from_secs(300),
                jitter_ratio: 1.0,
            }
        );
    }

    #[test]
    fn classifies_core_http_status_policy() {
        // Fixtures: http_200_success, http_301_final_terminal_redirect,
        // http_400..422 terminal, http_429, http_500..504, optional_http_408/501
        let empty = HeaderMap::new();

        assert_eq!(
            classify_response(StatusCode::OK, &empty),
            DeliveryDecision::Success
        );
        assert_eq!(
            classify_response(StatusCode::MOVED_PERMANENTLY, &empty),
            DeliveryDecision::Terminal {
                reason: TerminalReason::ProtocolIncompatible,
                status_code: Some(301),
                status_text: Some("Moved Permanently"),
                server_message: None,
            }
        );

        for (code, expected_reason) in [
            (400, TerminalReason::BadRequest),
            (401, TerminalReason::InvalidWriteKey),
            (403, TerminalReason::Forbidden),
            (404, TerminalReason::NotFound),
            (413, TerminalReason::PayloadTooLarge),
            (415, TerminalReason::UnsupportedMediaType),
            (422, TerminalReason::UnprocessablePayload),
        ] {
            let status = StatusCode::from_u16(code).unwrap();
            assert_eq!(
                classify_response(status, &empty),
                DeliveryDecision::Terminal {
                    reason: expected_reason,
                    status_code: Some(code),
                    status_text: status.canonical_reason(),
                    server_message: None,
                },
                "status {} must be terminal",
                code
            );
        }

        for code in [408, 421, 425, 429, 500, 501, 502, 503, 504] {
            assert_eq!(
                classify_response(StatusCode::from_u16(code).unwrap(), &empty),
                DeliveryDecision::Retryable {
                    reason: RetryReason::ServerStatus(code),
                    status_code: Some(code),
                    retry_after: None,
                },
                "status {} must be retryable",
                code
            );
        }
    }

    #[test]
    fn extracts_server_reason_from_json_and_plain_text() {
        assert_eq!(
            extract_server_reason(br#"{"error":"Invalid write key"}"#),
            Some("Invalid write key".to_string())
        );
        assert_eq!(
            extract_server_reason(br#"{"message":"bad payload"}"#),
            Some("bad payload".to_string())
        );
        assert_eq!(
            extract_server_reason(b"  plain error text \n"),
            Some("plain error text".to_string())
        );
        assert_eq!(extract_server_reason(b"   "), None);
    }

    #[test]
    fn parses_retry_after_delay_seconds_only() {
        // Fixtures: no_queue_http_429_retry_after_seconds,
        // no_queue_http_429_retry_after_http_date_unsupported,
        // no_queue_http_429_retry_after_invalid
        assert_eq!(parse_retry_after_value("120"), Some(Duration::from_secs(120)));
        assert_eq!(parse_retry_after_value("  2  "), Some(Duration::from_secs(2)));
        assert_eq!(parse_retry_after_value("0"), Some(Duration::from_secs(0)));
        assert_eq!(
            parse_retry_after_value("Mon, 08 Jun 2026 10:02:00 GMT"),
            None
        );
        assert_eq!(parse_retry_after_value("later-ish"), None);
        assert_eq!(parse_retry_after_value("-5"), None);
        assert_eq!(parse_retry_after_value("+5"), None);
        assert_eq!(parse_retry_after_value(""), None);
    }

    #[test]
    fn retry_delay_uses_bounded_exponential_profile_and_retry_after_floor() {
        // Fixture: retry_delay_uses_bounded_exponential_profile (SDK-HTTP-RETRY-017)
        let config = RetryConfig {
            base_delay: Duration::from_secs(3),
            max_backoff_delay: Duration::from_secs(30),
            jitter_ratio: 0.2,
            ..Default::default()
        };
        assert_eq!(
            compute_retry_delay_with_jitter(&config, 0, None, 0.0),
            Duration::from_secs(3)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(&config, 1, None, 0.0),
            Duration::from_secs(6)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(&config, 2, None, 0.0),
            Duration::from_secs(12)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(&config, 5, None, 0.0),
            Duration::from_secs(30)
        );

        // Retry-After floor never shortens client backoff and applies positive jitter only
        assert_eq!(
            compute_retry_delay_with_jitter(&config, 2, Some(Duration::from_secs(5)), 0.0),
            Duration::from_secs(12)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(&config, 0, Some(Duration::from_secs(10)), 1.0),
            Duration::from_secs(12)
        );
    }

    #[test]
    fn retry_headers_omitted_on_first_attempt_and_populated_on_retries() {
        // Fixtures: first_attempt_has_no_retry_headers, retry_attempt_has_retry_headers,
        // retry_metadata_independent_from_payload_sent_at
        assert!(build_retry_headers(None).is_empty());

        let meta = RetryHeaderMetadata {
            attempt: 1,
            since_last_attempt_ms: 5000,
            since_first_attempt_ms: 5000,
            reason: RetryReason::ServerStatus(429),
        };
        let headers = build_retry_headers(Some(&meta));
        assert_eq!(headers.get(HEADER_RETRY_ATTEMPT).unwrap(), "1");
        assert_eq!(headers.get(HEADER_SINCE_LAST_ATTEMPT).unwrap(), "5000");
        assert_eq!(headers.get(HEADER_SINCE_FIRST_ATTEMPT).unwrap(), "5000");
        assert_eq!(headers.get(HEADER_RETRY_REASON).unwrap(), "server-429");
    }

    #[test]
    fn jitter_does_not_overflow_large_durations() {
        assert_eq!(
            apply_positive_jitter(max_duration(), 1.0, 1.0),
            max_duration()
        );
    }
}
