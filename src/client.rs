use crate::errors::Error as AnalyticsError;
use crate::message::Message;
use crate::retry::{
    classify_response_with_body, classify_transport_error, extract_server_reason,
    sample_jitter_unit, AttemptResolution, DeliveryDecision, RetryConfig, RetryLoopState,
    RetryReason, RuntimeProfile, MAX_ERROR_BODY_BYTES,
};
use crate::ruddermessage::Ruddermessage;
use crate::utils;
use log::debug;
use reqwest::header::HeaderMap;
use serde_json::Value;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// TLS backend the clients select explicitly for the enabled Cargo features.
///
/// `rustls-tls` is the explicit opt-in, so it wins when `default-tls` is also
/// enabled. The builders never rely on reqwest's internal backend precedence,
/// which prefers native TLS when both backends are compiled in.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TlsBackend {
    Rustls,
    NativeTls,
    None,
}

#[cfg(test)]
pub(crate) const fn selected_tls_backend() -> TlsBackend {
    if cfg!(feature = "rustls-tls") {
        TlsBackend::Rustls
    } else if cfg!(feature = "default-tls") {
        TlsBackend::NativeTls
    } else {
        TlsBackend::None
    }
}

fn select_async_tls_backend(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    #[cfg(feature = "rustls-tls")]
    let builder = builder.tls_backend_rustls();
    #[cfg(all(feature = "default-tls", not(feature = "rustls-tls")))]
    let builder = builder.tls_backend_native();
    builder
}

#[cfg(feature = "sync")]
fn select_blocking_tls_backend(
    builder: reqwest::blocking::ClientBuilder,
) -> reqwest::blocking::ClientBuilder {
    #[cfg(feature = "rustls-tls")]
    let builder = builder.tls_backend_rustls();
    #[cfg(all(feature = "default-tls", not(feature = "rustls-tls")))]
    let builder = builder.tls_backend_native();
    builder
}

/// Return the builder that the default async constructors use: the SDK TLS
/// backend, the SDK connect timeout, and no reqwest retries, so the SDK retry
/// loop controls every retry.
fn default_async_client_builder() -> reqwest::ClientBuilder {
    select_async_tls_backend(
        reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .retry(reqwest::retry::never()),
    )
}

/// Return the builder that the default blocking constructors use: the SDK TLS
/// backend, the SDK connect timeout, and no reqwest retries, so the SDK retry
/// loop controls every retry.
#[cfg(feature = "sync")]
fn default_blocking_client_builder() -> reqwest::blocking::ClientBuilder {
    select_blocking_tls_backend(
        reqwest::blocking::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .retry(reqwest::retry::never()),
    )
}

/// Placeholder that `Debug` output shows in place of the write key.
const REDACTED_WRITE_KEY: &str = "[REDACTED]";

#[derive(Debug, Clone)]
pub(crate) struct PreparedDelivery {
    pub(crate) path: &'static str,
    pub(crate) rudder_message: Ruddermessage,
}

pub(crate) fn prepare_delivery(msg: &Message) -> Result<PreparedDelivery, AnalyticsError> {
    let path = validate_and_path(msg)?;
    let rudder_message = parse_rudder_message(msg);
    Ok(PreparedDelivery {
        path,
        rudder_message,
    })
}

/// Default asynchronous RudderStack analytics client.
///
/// Uses `reqwest::Client` and Tokio timers so HTTP requests and retry waits
/// yield to the caller's Tokio-compatible async runtime.
#[derive(Clone)]
pub struct RudderAnalytics {
    write_key: String,
    data_plane_url: String,
    client: reqwest::Client,
    retry_config: RetryConfig,
}

/// Debug output redacts the write key so diagnostic logs do not expose it.
impl std::fmt::Debug for RudderAnalytics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RudderAnalytics")
            .field("write_key", &REDACTED_WRITE_KEY)
            .field("data_plane_url", &self.data_plane_url)
            .field("client", &self.client)
            .field("retry_config", &self.retry_config)
            .finish()
    }
}

impl RudderAnalytics {
    /// Initialize the async RudderStack client with default retry settings.
    pub fn load(write_key: String, data_plane_url: String) -> Self {
        Self::load_with_retry_config(write_key, data_plane_url, RetryConfig::default())
    }

    /// Initialize the async RudderStack client with validated custom retry settings.
    ///
    /// Out-of-range values are clamped to SDK-owned bounds; retry behavior
    /// remains mandatory for retryable failures. The SDK disables reqwest's
    /// built-in retries, including HTTP/2 refused-stream retries, so
    /// `retry_config` controls every retry and every retry carries the SDK
    /// retry headers.
    pub fn load_with_retry_config(
        write_key: String,
        data_plane_url: String,
        retry_config: RetryConfig,
    ) -> Self {
        Self {
            write_key,
            data_plane_url,
            client: default_async_client_builder()
                .build()
                .expect("failed to build async reqwest client"),
            retry_config: retry_config.validated(),
        }
    }

    /// Initialize the async RudderStack client from a caller-configured reqwest
    /// client builder.
    ///
    /// Use this constructor only when the default transport does not fit, for
    /// example to trust a private CA certificate or to send through a proxy.
    /// The caller owns the transport settings on the builder: TLS backend and
    /// certificates, proxy, connection pool, connect timeout, redirects, and
    /// default headers. The SDK does not apply its own TLS backend selection or
    /// default connect timeout to this builder.
    ///
    /// The SDK keeps sole control of delivery retries. It disables reqwest's
    /// built-in retries (`reqwest::retry::never()`) before it builds the client,
    /// so `retry_config` controls every retry. Each request still has a timeout
    /// equal to the remaining delivery deadline, which overrides any timeout on
    /// the builder.
    ///
    /// Returns `Error::SendRequestError` if reqwest cannot build the client.
    pub fn load_with_http_client_builder(
        write_key: String,
        data_plane_url: String,
        retry_config: RetryConfig,
        http_client_builder: reqwest::ClientBuilder,
    ) -> Result<Self, AnalyticsError> {
        Ok(Self {
            write_key,
            data_plane_url,
            client: http_client_builder
                .retry(reqwest::retry::never())
                .build()?,
            retry_config: retry_config.validated(),
        })
    }

    /// Return the validated retry configuration used by this client.
    pub fn retry_config(&self) -> &RetryConfig {
        &self.retry_config
    }

    /// Validate, prepare, and asynchronously deliver an event to the data plane.
    ///
    /// Dropping the returned future cancels remaining caller-owned request or
    /// retry-timer work without detaching any background task.
    pub async fn send(&self, msg: &Message) -> Result<(), AnalyticsError> {
        let prepared = prepare_delivery(msg)?;
        debug!("async rudder_message: {:#?}", prepared.rudder_message);

        let origin = tokio::time::Instant::now();
        let mut state = RetryLoopState::new(
            self.retry_config.clone(),
            RuntimeProfile::AsyncNoQueue,
            Duration::ZERO,
        );

        loop {
            let now = origin.elapsed();
            let (remaining, retry_headers) = state.prepare_attempt(now)?;

            let attempt_result = self
                .post_within_budget(
                    prepared.path,
                    &prepared.rudder_message,
                    retry_headers,
                    remaining,
                )
                .await;

            let decision = match attempt_result {
                Ok((status, headers, server_message)) => {
                    classify_response_with_body(status, &headers, server_message)
                }
                Err(PostError::DeadlineTimeout) => DeliveryDecision::Retryable {
                    reason: RetryReason::ClientTimeout,
                    status_code: None,
                    retry_after: None,
                },
                Err(PostError::Reqwest(err)) => classify_reqwest_error(err)?,
            };

            let after_now = origin.elapsed();
            match state.evaluate_attempt(after_now, decision, sample_jitter_unit())? {
                AttemptResolution::Completed => return Ok(()),
                AttemptResolution::RetryAfter { delay, reason } => {
                    debug!(
                        "async retrying request after {} in {:?} (attempt {} of {})",
                        reason,
                        delay,
                        state.attempts(),
                        state.max_total_attempts()
                    );
                    if delay > Duration::ZERO {
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        }
    }

    async fn post_within_budget(
        &self,
        path: &str,
        rudder_message: &Ruddermessage,
        retry_headers: HeaderMap,
        remaining: Duration,
    ) -> Result<(reqwest::StatusCode, HeaderMap, Option<String>), PostError> {
        let url = format!("{}{}", self.data_plane_url, path);
        let request = self
            .client
            .post(&url)
            .basic_auth(&self.write_key, Some(""))
            .headers(retry_headers)
            .timeout(remaining)
            .json(rudder_message);

        let deadline = tokio::time::Instant::now() + remaining;
        let mut response = tokio::time::timeout_at(deadline, request.send())
            .await
            .map_err(|_| PostError::DeadlineTimeout)?
            .map_err(PostError::Reqwest)?;
        let status = response.status();
        let headers = response.headers().clone();

        // The status line and headers decide the outcome. Capture at most
        // MAX_ERROR_BODY_BYTES of non-2xx error bodies for diagnostics while
        // draining the rest in chunks under the same deadline, so large
        // responses are never buffered in memory and a body-read failure or
        // deadline does not replace the received status.
        let capture_error_body = !status.is_success();
        let mut error_body = Vec::new();
        let drain_body = async {
            while let Some(chunk) = response.chunk().await? {
                if capture_error_body && error_body.len() < MAX_ERROR_BODY_BYTES {
                    let take = chunk.len().min(MAX_ERROR_BODY_BYTES - error_body.len());
                    error_body.extend_from_slice(&chunk[..take]);
                }
            }
            Ok::<(), reqwest::Error>(())
        };
        match tokio::time::timeout_at(deadline, drain_body).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => debug!(
                "ignoring response body read failure after status {}: {}",
                status, err
            ),
            Err(_) => debug!(
                "response body read reached the delivery deadline after status {}",
                status
            ),
        }
        let server_message = if capture_error_body {
            extract_server_reason(&error_body)
        } else {
            None
        };
        Ok((status, headers, server_message))
    }
}

enum PostError {
    DeadlineTimeout,
    Reqwest(reqwest::Error),
}

fn classify_reqwest_error(err: reqwest::Error) -> Result<DeliveryDecision, AnalyticsError> {
    if err.is_builder() || err.is_redirect() {
        return Err(AnalyticsError::SendRequestError(err));
    }
    Ok(classify_transport_error(&err))
}

/// Opt-in synchronous (blocking) RudderStack analytics client.
///
/// Available when the `sync` Cargo feature is enabled. Uses `reqwest::blocking::Client`,
/// `std::thread::sleep`, and the shared retry core plus the SDK-owned 5-second
/// maximum blocking retry delay limit.
#[cfg(feature = "sync")]
#[derive(Clone)]
pub struct SyncRudderAnalytics {
    write_key: String,
    data_plane_url: String,
    client: reqwest::blocking::Client,
    retry_config: RetryConfig,
}

#[cfg(feature = "sync")]
/// Debug output redacts the write key so diagnostic logs do not expose it.
impl std::fmt::Debug for SyncRudderAnalytics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncRudderAnalytics")
            .field("write_key", &REDACTED_WRITE_KEY)
            .field("data_plane_url", &self.data_plane_url)
            .field("client", &self.client)
            .field("retry_config", &self.retry_config)
            .finish()
    }
}

#[cfg(feature = "sync")]
impl SyncRudderAnalytics {
    /// Initialize the blocking RudderStack client with default retry settings.
    pub fn load(write_key: String, data_plane_url: String) -> Self {
        Self::load_with_retry_config(write_key, data_plane_url, RetryConfig::default())
    }

    /// Initialize the blocking RudderStack client with validated custom retry settings.
    ///
    /// Out-of-range values are clamped to SDK-owned bounds; retry behavior
    /// remains mandatory for retryable failures. The SDK disables reqwest's
    /// built-in retries, including HTTP/2 refused-stream retries, so
    /// `retry_config` controls every retry and every retry carries the SDK
    /// retry headers.
    pub fn load_with_retry_config(
        write_key: String,
        data_plane_url: String,
        retry_config: RetryConfig,
    ) -> Self {
        Self {
            write_key,
            data_plane_url,
            client: default_blocking_client_builder()
                .build()
                .expect("failed to build blocking reqwest client"),
            retry_config: retry_config.validated(),
        }
    }

    /// Initialize the blocking RudderStack client from a caller-configured
    /// reqwest blocking client builder.
    ///
    /// Use this constructor only when the default transport does not fit, for
    /// example to trust a private CA certificate or to send through a proxy.
    /// The caller owns the transport settings on the builder: TLS backend and
    /// certificates, proxy, connection pool, connect timeout, redirects, and
    /// default headers. The SDK does not apply its own TLS backend selection or
    /// default connect timeout to this builder.
    ///
    /// The SDK keeps sole control of delivery retries. It disables reqwest's
    /// built-in retries (`reqwest::retry::never()`) before it builds the client,
    /// so `retry_config` controls every retry. Each request still has a timeout
    /// equal to the remaining delivery deadline, which overrides any timeout on
    /// the builder.
    ///
    /// Returns `Error::SendRequestError` if reqwest cannot build the client.
    pub fn load_with_http_client_builder(
        write_key: String,
        data_plane_url: String,
        retry_config: RetryConfig,
        http_client_builder: reqwest::blocking::ClientBuilder,
    ) -> Result<Self, AnalyticsError> {
        Ok(Self {
            write_key,
            data_plane_url,
            client: http_client_builder
                .retry(reqwest::retry::never())
                .build()?,
            retry_config: retry_config.validated(),
        })
    }

    /// Return the validated retry configuration used by this client.
    pub fn retry_config(&self) -> &RetryConfig {
        &self.retry_config
    }

    /// Validate, prepare, and synchronously deliver an event to the data plane.
    pub fn send(&self, msg: &Message) -> Result<(), AnalyticsError> {
        let prepared = prepare_delivery(msg)?;
        debug!("sync rudder_message: {:#?}", prepared.rudder_message);

        let origin = std::time::Instant::now();
        let mut state = RetryLoopState::new(
            self.retry_config.clone(),
            RuntimeProfile::SyncNoQueue,
            Duration::ZERO,
        );

        loop {
            let now = origin.elapsed();
            let (remaining, retry_headers) = state.prepare_attempt(now)?;

            let attempt_result = self.post_within_budget(
                prepared.path,
                &prepared.rudder_message,
                retry_headers,
                remaining,
            );

            let decision = match attempt_result {
                Ok((status, headers, server_message)) => {
                    classify_response_with_body(status, &headers, server_message)
                }
                Err(err) => classify_reqwest_error(err)?,
            };

            let after_now = origin.elapsed();
            match state.evaluate_attempt(after_now, decision, sample_jitter_unit())? {
                AttemptResolution::Completed => return Ok(()),
                AttemptResolution::RetryAfter { delay, reason } => {
                    debug!(
                        "sync retrying request after {} in {:?} (attempt {} of {})",
                        reason,
                        delay,
                        state.attempts(),
                        state.max_total_attempts()
                    );
                    if delay > Duration::ZERO {
                        std::thread::sleep(delay);
                    }
                }
            }
        }
    }

    fn post_within_budget(
        &self,
        path: &str,
        rudder_message: &Ruddermessage,
        retry_headers: HeaderMap,
        remaining: Duration,
    ) -> Result<(reqwest::StatusCode, HeaderMap, Option<String>), reqwest::Error> {
        let url = format!("{}{}", self.data_plane_url, path);
        let mut response = self
            .client
            .post(&url)
            .basic_auth(&self.write_key, Some(""))
            .headers(retry_headers)
            .timeout(remaining)
            .json(rudder_message)
            .send()?;
        let status = response.status();
        let headers = response.headers().clone();

        // The status line and headers decide the outcome. Capture at most
        // MAX_ERROR_BODY_BYTES of non-2xx error bodies for diagnostics while
        // draining the rest in chunks under the request timeout so large
        // responses are never buffered in memory and a body-read failure does
        // not replace the received status.
        let capture_error_body = !status.is_success();
        let mut error_body = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match std::io::Read::read(&mut response, &mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if capture_error_body && error_body.len() < MAX_ERROR_BODY_BYTES {
                        let take = n.min(MAX_ERROR_BODY_BYTES - error_body.len());
                        error_body.extend_from_slice(&buf[..take]);
                    }
                }
                Err(err) => {
                    debug!(
                        "ignoring response body read failure after status {}: {}",
                        status, err
                    );
                    break;
                }
            }
        }
        let server_message = if capture_error_body {
            extract_server_reason(&error_body)
        } else {
            None
        };
        Ok((status, headers, server_message))
    }
}

pub(crate) fn validate_and_path(msg: &Message) -> Result<&'static str, AnalyticsError> {
    match msg {
        Message::Identify(b_) => {
            validate_user_or_anonymous_id(&b_.user_id, &b_.anonymous_id)?;
            validate_context(&b_.context)?;
            Ok("/v1/identify")
        }
        Message::Track(b_) => {
            validate_user_or_anonymous_id(&b_.user_id, &b_.anonymous_id)?;
            validate_context(&b_.context)?;
            Ok("/v1/track")
        }
        Message::Page(b_) => {
            validate_user_or_anonymous_id(&b_.user_id, &b_.anonymous_id)?;
            validate_context(&b_.context)?;
            Ok("/v1/page")
        }
        Message::Screen(b_) => {
            validate_user_or_anonymous_id(&b_.user_id, &b_.anonymous_id)?;
            validate_context(&b_.context)?;
            Ok("/v1/screen")
        }
        Message::Group(b_) => {
            validate_user_or_anonymous_id(&b_.user_id, &b_.anonymous_id)?;
            validate_context(&b_.context)?;
            Ok("/v1/group")
        }
        Message::Alias(b_) => {
            validate_context(&b_.context)?;
            Ok("/v1/alias")
        }
        Message::Batch(b_) => {
            validate_context(&b_.context)?;
            Ok("/v1/batch")
        }
    }
}

fn validate_user_or_anonymous_id(
    user_id: &Option<String>,
    anonymous_id: &Option<String>,
) -> Result<(), AnalyticsError> {
    if user_id.is_none() && anonymous_id.is_none() {
        Err(AnalyticsError::InvalidRequest(String::from(
            "Either of user_id or anonymous_id is required",
        )))
    } else {
        Ok(())
    }
}

fn validate_context(context: &Option<Value>) -> Result<(), AnalyticsError> {
    if context
        .as_ref()
        .map(|context| utils::check_reserved_keywords_conflict(context.clone()))
        .unwrap_or(false)
    {
        Err(AnalyticsError::InvalidRequest(String::from(
            "Reserve keyword present in context",
        )))
    } else {
        Ok(())
    }
}

fn parse_rudder_message(msg: &Message) -> Ruddermessage {
    match msg {
        Message::Identify(b_) => utils::parse_identify(b_),
        Message::Track(b_) => utils::parse_track(b_),
        Message::Page(b_) => utils::parse_page(b_),
        Message::Screen(b_) => utils::parse_screen(b_),
        Message::Group(b_) => utils::parse_group(b_),
        Message::Alias(b_) => utils::parse_alias(b_),
        Message::Batch(b_) => utils::parse_batch(b_),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Batch, BatchMessage, Track};
    use crate::retry::{
        classify_response, HEADER_RETRY_ATTEMPT, HEADER_RETRY_REASON, HEADER_SINCE_FIRST_ATTEMPT,
        HEADER_SINCE_LAST_ATTEMPT,
    };
    use reqwest::header::{HeaderName, HeaderValue};
    use reqwest::StatusCode;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    #[test]
    fn async_client_debug_output_redacts_write_key() {
        let client = RudderAnalytics::load(
            "secret-write-key-123".to_string(),
            "https://example.invalid".to_string(),
        );
        let rendered = format!("{client:?}");
        assert!(!rendered.contains("secret-write-key-123"), "{rendered}");
        assert!(rendered.contains(REDACTED_WRITE_KEY), "{rendered}");
        assert!(rendered.contains("https://example.invalid"), "{rendered}");

        let custom = RudderAnalytics::load_with_http_client_builder(
            "secret-write-key-123".to_string(),
            "https://example.invalid".to_string(),
            RetryConfig::default(),
            reqwest::Client::builder(),
        )
        .expect("client builds");
        let rendered = format!("{custom:#?}");
        assert!(!rendered.contains("secret-write-key-123"), "{rendered}");
    }

    #[cfg(feature = "sync")]
    #[test]
    fn sync_client_debug_output_redacts_write_key() {
        let client = SyncRudderAnalytics::load(
            "secret-write-key-123".to_string(),
            "https://example.invalid".to_string(),
        );
        let rendered = format!("{client:?}");
        assert!(!rendered.contains("secret-write-key-123"), "{rendered}");
        assert!(rendered.contains(REDACTED_WRITE_KEY), "{rendered}");

        let custom = SyncRudderAnalytics::load_with_http_client_builder(
            "secret-write-key-123".to_string(),
            "https://example.invalid".to_string(),
            RetryConfig::default(),
            reqwest::blocking::Client::builder(),
        )
        .expect("client builds");
        let rendered = format!("{custom:#?}");
        assert!(!rendered.contains("secret-write-key-123"), "{rendered}");
    }

    #[derive(Debug, Clone)]
    struct RecordedAttempt {
        path: &'static str,
        payload_json: String,
        timeout_budget: Duration,
        headers: HeaderMap,
    }

    #[derive(Debug, Clone)]
    enum MockOutcome {
        Response {
            status: u16,
            headers: Vec<(&'static str, &'static str)>,
            duration: Duration,
        },
        TransportTimeout {
            duration: Duration,
        },
        TransportNetwork {
            duration: Duration,
        },
        StallUntilDeadline,
    }

    #[derive(Debug, Default)]
    struct SeamObservation {
        attempts: Vec<RecordedAttempt>,
        sleeps: Vec<Duration>,
    }

    struct DeterministicSeam {
        clock_ms: RefCell<u64>,
        outcomes: RefCell<VecDeque<MockOutcome>>,
        wakeup_overshoot_ms: u64,
        jitter_unit: f64,
        observation: RefCell<SeamObservation>,
    }

    impl DeterministicSeam {
        fn new(outcomes: Vec<MockOutcome>) -> Self {
            Self {
                clock_ms: RefCell::new(0),
                outcomes: RefCell::new(outcomes.into()),
                wakeup_overshoot_ms: 0,
                jitter_unit: 0.0,
                observation: RefCell::new(SeamObservation::default()),
            }
        }

        fn with_initial_elapsed_ms(self, ms: u64) -> Self {
            *self.clock_ms.borrow_mut() = ms;
            self
        }

        fn with_wakeup_overshoot_ms(mut self, ms: u64) -> Self {
            self.wakeup_overshoot_ms = ms;
            self
        }

        fn now(&self) -> Duration {
            Duration::from_millis(*self.clock_ms.borrow())
        }

        fn advance(&self, delta: Duration) {
            let mut clock = self.clock_ms.borrow_mut();
            *clock = clock.saturating_add(delta.as_millis() as u64);
        }

        fn run(
            &self,
            profile: RuntimeProfile,
            config: RetryConfig,
            msg: &Message,
        ) -> Result<(), AnalyticsError> {
            let prepared = prepare_delivery(msg)?;
            let payload_json = serde_json::to_string(&prepared.rudder_message).unwrap();
            let mut state = RetryLoopState::new(config.validated(), profile, Duration::ZERO);

            loop {
                let (remaining, retry_headers) = state.prepare_attempt(self.now())?;
                self.observation.borrow_mut().attempts.push(RecordedAttempt {
                    path: prepared.path,
                    payload_json: payload_json.clone(),
                    timeout_budget: remaining,
                    headers: retry_headers,
                });

                let outcome = self
                    .outcomes
                    .borrow_mut()
                    .pop_front()
                    .expect("test seam ran out of scripted outcomes");

                let decision = match outcome {
                    MockOutcome::Response {
                        status,
                        headers,
                        duration,
                    } => {
                        self.advance(duration);
                        let mut map = HeaderMap::new();
                        for (k, v) in headers {
                            map.insert(
                                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                                HeaderValue::from_str(v).unwrap(),
                            );
                        }
                        classify_response(StatusCode::from_u16(status).unwrap(), &map)
                    }
                    MockOutcome::TransportTimeout { duration } => {
                        self.advance(duration);
                        DeliveryDecision::Retryable {
                            reason: RetryReason::ClientTimeout,
                            status_code: None,
                            retry_after: None,
                        }
                    }
                    MockOutcome::TransportNetwork { duration } => {
                        self.advance(duration);
                        DeliveryDecision::Retryable {
                            reason: RetryReason::ClientNetwork,
                            status_code: None,
                            retry_after: None,
                        }
                    }
                    MockOutcome::StallUntilDeadline => {
                        self.advance(remaining);
                        DeliveryDecision::Retryable {
                            reason: RetryReason::ClientTimeout,
                            status_code: None,
                            retry_after: None,
                        }
                    }
                };

                match state.evaluate_attempt(self.now(), decision, self.jitter_unit)? {
                    AttemptResolution::Completed => return Ok(()),
                    AttemptResolution::RetryAfter { delay, .. } => {
                        self.observation.borrow_mut().sleeps.push(delay);
                        self.advance(delay);
                        if self.wakeup_overshoot_ms > 0 {
                            self.advance(Duration::from_millis(self.wakeup_overshoot_ms));
                        }
                    }
                }
            }
        }
    }

    fn valid_track() -> Message {
        Message::Track(Track {
            user_id: Some("user-1".to_string()),
            event: "Order Completed".to_string(),
            ..Default::default()
        })
    }

    /// Start a cleartext HTTP/2 server that refuses the first stream with
    /// `REFUSED_STREAM` and accepts every later stream with `200 OK`.
    ///
    /// Returns the server URL and the `Rsa-Retry-Attempt` value of each
    /// request, in arrival order.
    fn start_refused_stream_h2_server() -> (String, Arc<Mutex<Vec<Option<String>>>>) {
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&attempts);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind h2 server");
        listener.set_nonblocking(true).expect("nonblocking listener");
        let url = format!("http://{}", listener.local_addr().expect("server address"));

        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("h2 server runtime");
            runtime.block_on(async move {
                let listener =
                    tokio::net::TcpListener::from_std(listener).expect("tokio listener");
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    let recorded = Arc::clone(&recorded);
                    tokio::spawn(async move {
                        let Ok(mut connection) = h2::server::handshake(socket).await else {
                            return;
                        };
                        while let Some(Ok((request, mut respond))) = connection.accept().await {
                            let attempt = request
                                .headers()
                                .get(HEADER_RETRY_ATTEMPT)
                                .and_then(|value| value.to_str().ok())
                                .map(str::to_owned);
                            let is_first = {
                                let mut attempts = recorded.lock().expect("attempts lock");
                                attempts.push(attempt);
                                attempts.len() == 1
                            };
                            if is_first {
                                respond.send_reset(h2::Reason::REFUSED_STREAM);
                                continue;
                            }
                            tokio::spawn(async move {
                                let mut body = request.into_body();
                                while let Some(Ok(chunk)) = body.data().await {
                                    let _ = body.flow_control().release_capacity(chunk.len());
                                }
                                let response = http::Response::builder()
                                    .status(200)
                                    .body(())
                                    .expect("h2 response");
                                if let Ok(mut stream) = respond.send_response(response, false) {
                                    let _ =
                                        stream.send_data(bytes::Bytes::from_static(b"OK"), true);
                                }
                            });
                        }
                    });
                }
            });
        });

        (url, attempts)
    }

    fn fast_retry_config() -> RetryConfig {
        RetryConfig {
            base_delay: Duration::from_millis(10),
            jitter_ratio: 0.0,
            ..RetryConfig::default()
        }
        .validated()
    }

    fn assert_refused_stream_retried_by_sdk(attempts: &Arc<Mutex<Vec<Option<String>>>>) {
        let attempts = attempts.lock().expect("attempts lock").clone();
        assert_eq!(
            attempts,
            vec![None, Some("1".to_string())],
            "only the SDK retry loop may resend a refused stream, with retry headers"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn async_default_client_leaves_http2_refused_stream_retries_to_sdk() {
        let (url, attempts) = start_refused_stream_h2_server();
        let client = RudderAnalytics {
            write_key: "write-key".to_string(),
            data_plane_url: url,
            client: default_async_client_builder()
                .http2_prior_knowledge()
                .build()
                .expect("h2 client"),
            retry_config: fast_retry_config(),
        };

        client.send(&valid_track()).await.expect("retry delivers");

        assert_refused_stream_retried_by_sdk(&attempts);
    }

    #[cfg(feature = "sync")]
    #[test]
    fn sync_default_client_leaves_http2_refused_stream_retries_to_sdk() {
        let (url, attempts) = start_refused_stream_h2_server();
        let client = SyncRudderAnalytics {
            write_key: "write-key".to_string(),
            data_plane_url: url,
            client: default_blocking_client_builder()
                .http2_prior_knowledge()
                .build()
                .expect("h2 client"),
            retry_config: fast_retry_config(),
        };

        client.send(&valid_track()).expect("retry delivers");

        assert_refused_stream_retried_by_sdk(&attempts);
    }

    #[test]
    fn sync_async_validation_equivalence_rejects_before_io() {
        // Fixture: sync_async_validation_equivalence (SDK-RUST-ASYNC-004)
        let invalid = Message::Track(Track {
            user_id: None,
            anonymous_id: None,
            event: "Missing IDs".to_string(),
            ..Default::default()
        });

        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            let seam = DeterministicSeam::new(vec![]);
            let err = seam
                .run(profile, RetryConfig::default(), &invalid)
                .unwrap_err();
            assert!(matches!(err, AnalyticsError::InvalidRequest(_)));
            assert_eq!(seam.observation.borrow().attempts.len(), 0);
        }
    }

    #[test]
    fn sync_async_retry_outcome_and_header_equivalence() {
        // Fixtures: sync_async_retry_outcome_equivalence,
        // deterministic_async_retry_test_seam, retry_preserves_message_id,
        // first_attempt_has_no_retry_headers, retry_attempt_has_retry_headers
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            let seam = DeterministicSeam::new(vec![
                MockOutcome::Response {
                    status: 503,
                    headers: vec![],
                    duration: Duration::ZERO,
                },
                MockOutcome::Response {
                    status: 503,
                    headers: vec![],
                    duration: Duration::ZERO,
                },
                MockOutcome::Response {
                    status: 200,
                    headers: vec![],
                    duration: Duration::ZERO,
                },
            ]);

            seam.run(profile, RetryConfig::default(), &valid_track())
                .unwrap();

            let obs = seam.observation.borrow();
            assert_eq!(obs.attempts.len(), 3);
            assert_eq!(
                obs.sleeps,
                vec![Duration::from_millis(100), Duration::from_millis(200)]
            );
            assert_eq!(obs.attempts[0].path, "/v1/track");
            assert!(obs.attempts[0].headers.is_empty());
            assert_eq!(obs.attempts[1].headers.get(HEADER_RETRY_ATTEMPT).unwrap(), "1");
            assert_eq!(
                obs.attempts[1].headers.get(HEADER_SINCE_LAST_ATTEMPT).unwrap(),
                "100"
            );
            assert_eq!(
                obs.attempts[1].headers.get(HEADER_SINCE_FIRST_ATTEMPT).unwrap(),
                "100"
            );
            assert_eq!(
                obs.attempts[1].headers.get(HEADER_RETRY_REASON).unwrap(),
                "server-503"
            );
            assert_eq!(obs.attempts[2].headers.get(HEADER_RETRY_ATTEMPT).unwrap(), "2");
            assert_eq!(
                obs.attempts[2].headers.get(HEADER_SINCE_LAST_ATTEMPT).unwrap(),
                "200"
            );
            assert_eq!(
                obs.attempts[2].headers.get(HEADER_SINCE_FIRST_ATTEMPT).unwrap(),
                "300"
            );

            // Stable messageId across all attempts
            let body0: Value = serde_json::from_str(&obs.attempts[0].payload_json).unwrap();
            let body1: Value = serde_json::from_str(&obs.attempts[1].payload_json).unwrap();
            let body2: Value = serde_json::from_str(&obs.attempts[2].payload_json).unwrap();
            let message_id = body0["messageId"].as_str().unwrap();
            assert!(!message_id.is_empty());
            assert_eq!(body1["messageId"].as_str(), Some(message_id));
            assert_eq!(body2["messageId"].as_str(), Some(message_id));
            assert_eq!(obs.attempts[0].payload_json, obs.attempts[1].payload_json);
        }
    }

    #[test]
    fn batch_preserves_each_event_message_id_across_retries() {
        // Fixture: retry_preserves_message_id (SDK-HTTP-RETRY-006)
        let batch = Message::Batch(Batch {
            batch: vec![
                BatchMessage::Track(Track {
                    user_id: Some("u1".to_string()),
                    event: "E1".to_string(),
                    ..Default::default()
                }),
                BatchMessage::Track(Track {
                    user_id: Some("u2".to_string()),
                    event: "E2".to_string(),
                    ..Default::default()
                }),
            ],
            ..Default::default()
        });

        let seam = DeterministicSeam::new(vec![
            MockOutcome::TransportNetwork {
                duration: Duration::from_millis(5),
            },
            MockOutcome::Response {
                status: 200,
                headers: vec![],
                duration: Duration::from_millis(5),
            },
        ]);

        seam.run(RuntimeProfile::AsyncNoQueue, RetryConfig::default(), &batch)
            .unwrap();

        let obs = seam.observation.borrow();
        assert_eq!(obs.attempts.len(), 2);
        let b0: Value = serde_json::from_str(&obs.attempts[0].payload_json).unwrap();
        let b1: Value = serde_json::from_str(&obs.attempts[1].payload_json).unwrap();
        let id0 = b0["batch"][0]["messageId"].as_str().unwrap();
        let id1 = b0["batch"][1]["messageId"].as_str().unwrap();
        assert_ne!(id0, id1);
        assert_eq!(b1["batch"][0]["messageId"].as_str(), Some(id0));
        assert_eq!(b1["batch"][1]["messageId"].as_str(), Some(id1));
    }

    #[test]
    fn async_retry_budget_stops_after_max_retries() {
        // Fixture: async_retry_budget_is_bounded (SDK-RUST-ASYNC-005)
        let seam = DeterministicSeam::new(vec![
            MockOutcome::Response {
                status: 503,
                headers: vec![],
                duration: Duration::ZERO,
            },
            MockOutcome::Response {
                status: 503,
                headers: vec![],
                duration: Duration::ZERO,
            },
            MockOutcome::Response {
                status: 503,
                headers: vec![],
                duration: Duration::ZERO,
            },
            MockOutcome::Response {
                status: 503,
                headers: vec![],
                duration: Duration::ZERO,
            },
        ]);

        let err = seam
            .run(RuntimeProfile::AsyncNoQueue, RetryConfig::default(), &valid_track())
            .unwrap_err();

        match err {
            AnalyticsError::RetryExhausted {
                reason,
                attempts,
                retry_after,
                ..
            } => {
                assert_eq!(reason, RetryReason::ServerStatus(503));
                assert_eq!(attempts, 4);
                assert_eq!(retry_after, None);
            }
            other => panic!("expected RetryExhausted, got {:?}", other),
        }
        assert_eq!(seam.observation.borrow().attempts.len(), 4);
    }

    #[test]
    fn async_elapsed_budget_stops_wait_and_preserves_retry_after() {
        // Fixtures: async_elapsed_budget_stops_wait, async_retry_delay_exceeds_elapsed_budget
        let seam = DeterministicSeam::new(vec![MockOutcome::Response {
            status: 429,
            headers: vec![("Retry-After", "10")],
            duration: Duration::from_millis(25_000),
        }]);

        let err = seam
            .run(RuntimeProfile::AsyncNoQueue, RetryConfig::default(), &valid_track())
            .unwrap_err();

        match err {
            AnalyticsError::RetryExhausted {
                reason,
                attempts,
                elapsed,
                retry_after,
            } => {
                assert_eq!(reason, RetryReason::ServerStatus(429));
                assert_eq!(attempts, 1);
                assert_eq!(elapsed, Duration::from_millis(25_000));
                assert_eq!(retry_after, Some(Duration::from_secs(10)));
            }
            other => panic!("expected RetryExhausted, got {:?}", other),
        }
        assert!(seam.observation.borrow().sleeps.is_empty());
        assert_eq!(seam.observation.borrow().attempts.len(), 1);
    }

    #[test]
    fn sync_blocking_limit_precedes_elapsed_fit_check() {
        // Fixtures: sync_retry_after_exceeds_blocking_limit, sync_retry_after_exceeds_blocking_cap
        let seam = DeterministicSeam::new(vec![MockOutcome::Response {
            status: 429,
            headers: vec![("Retry-After", "120")],
            duration: Duration::ZERO,
        }]);

        let err = seam
            .run(RuntimeProfile::SyncNoQueue, RetryConfig::default(), &valid_track())
            .unwrap_err();

        match err {
            AnalyticsError::RetryableLater {
                reason,
                retry_after,
                selected_delay,
            } => {
                assert_eq!(reason, RetryReason::ServerStatus(429));
                assert_eq!(retry_after, Some(Duration::from_secs(120)));
                assert_eq!(selected_delay, Duration::from_secs(120));
            }
            other => panic!("expected RetryableLater, got {:?}", other),
        }
        assert!(seam.observation.borrow().sleeps.is_empty());
        assert_eq!(seam.observation.borrow().attempts.len(), 1);
    }

    #[test]
    fn stalled_request_exhausts_elapsed_budget_in_both_profiles() {
        // Fixtures: stalled_request_exhausts_elapsed_budget,
        // no_queue_stalled_request_exhausts_elapsed_budget
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            let seam = DeterministicSeam::new(vec![MockOutcome::StallUntilDeadline]);
            let err = seam
                .run(profile, RetryConfig::default(), &valid_track())
                .unwrap_err();

            match err {
                AnalyticsError::RetryExhausted {
                    reason,
                    attempts,
                    elapsed,
                    retry_after,
                } => {
                    assert_eq!(reason, RetryReason::ClientTimeout);
                    assert_eq!(attempts, 1);
                    assert_eq!(elapsed, Duration::from_secs(30));
                    assert_eq!(retry_after, None);
                }
                other => panic!("expected RetryExhausted(ClientTimeout), got {:?}", other),
            }
            let obs = seam.observation.borrow();
            assert_eq!(obs.attempts.len(), 1);
            assert_eq!(obs.attempts[0].timeout_budget, Duration::from_secs(30));
        }
    }

    #[test]
    fn complete_response_at_deadline_is_classified_not_timed_out() {
        // Fixtures: response_at_deadline_is_classified,
        // no_queue_response_at_deadline_is_classified (SDK-RUST-ASYNC-012)
        let at_deadline = Duration::from_millis(30_001);
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            // Delivered event: success, never a timeout.
            let seam = DeterministicSeam::new(vec![MockOutcome::Response {
                status: 200,
                headers: vec![],
                duration: at_deadline,
            }]);
            seam.run(profile, RetryConfig::default(), &valid_track())
                .unwrap();
            assert_eq!(seam.observation.borrow().attempts.len(), 1);

            // Terminal response keeps its terminal category.
            let seam = DeterministicSeam::new(vec![MockOutcome::Response {
                status: 400,
                headers: vec![],
                duration: at_deadline,
            }]);
            let err = seam
                .run(profile, RetryConfig::default(), &valid_track())
                .unwrap_err();
            assert!(
                matches!(err, AnalyticsError::InvalidRequest(_)),
                "expected InvalidRequest, got {:?}",
                err
            );

            // Retryable response keeps its real reason and Retry-After, and the
            // sync blocking limit does not apply once the elapsed budget is spent.
            let seam = DeterministicSeam::new(vec![MockOutcome::Response {
                status: 429,
                headers: vec![("retry-after", "120")],
                duration: at_deadline,
            }]);
            let err = seam
                .run(profile, RetryConfig::default(), &valid_track())
                .unwrap_err();
            match err {
                AnalyticsError::RetryExhausted {
                    reason,
                    attempts,
                    retry_after,
                    ..
                } => {
                    assert_eq!(reason, RetryReason::ServerStatus(429));
                    assert_eq!(attempts, 1);
                    assert_eq!(retry_after, Some(Duration::from_secs(120)));
                }
                other => panic!("expected RetryExhausted(server-429), got {:?}", other),
            }
            let obs = seam.observation.borrow();
            assert_eq!(obs.attempts.len(), 1);
            assert!(obs.sleeps.is_empty());
        }
    }

    #[test]
    fn retry_keeps_message_id_and_sends_retry_headers_with_fixture_timing() {
        // Fixture: retry_keeps_message_id_and_sends_retry_headers (SDK-RUST-ASYNC-013)
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            let seam = DeterministicSeam::new(vec![
                MockOutcome::Response {
                    status: 503,
                    headers: vec![],
                    duration: Duration::from_millis(50),
                },
                MockOutcome::Response {
                    status: 200,
                    headers: vec![],
                    duration: Duration::ZERO,
                },
            ]);
            seam.run(profile, RetryConfig::default(), &valid_track())
                .unwrap();

            let obs = seam.observation.borrow();
            assert_eq!(obs.attempts.len(), 2);
            assert!(obs.attempts[0].headers.is_empty());
            let retry = &obs.attempts[1].headers;
            assert_eq!(retry.get(HEADER_RETRY_ATTEMPT).unwrap(), "1");
            assert_eq!(retry.get(HEADER_SINCE_LAST_ATTEMPT).unwrap(), "150");
            assert_eq!(retry.get(HEADER_SINCE_FIRST_ATTEMPT).unwrap(), "150");
            assert_eq!(retry.get(HEADER_RETRY_REASON).unwrap(), "server-503");

            let body0: Value = serde_json::from_str(&obs.attempts[0].payload_json).unwrap();
            let body1: Value = serde_json::from_str(&obs.attempts[1].payload_json).unwrap();
            let message_id = body0["messageId"].as_str().unwrap();
            assert!(!message_id.is_empty());
            assert_eq!(body1["messageId"].as_str(), Some(message_id));
        }
    }

    #[test]
    fn tls_backend_selection_follows_explicit_features() {
        // Fixtures: clients_respect_tls_feature, default_build_uses_native_tls_only,
        // explicit_rustls_wins_over_default_tls (SDK-RUST-ASYNC-003)
        let expected = if cfg!(feature = "rustls-tls") {
            TlsBackend::Rustls
        } else if cfg!(feature = "default-tls") {
            TlsBackend::NativeTls
        } else {
            TlsBackend::None
        };
        assert_eq!(selected_tls_backend(), expected);

        // Both client types build with the explicitly selected backend.
        let _ = RudderAnalytics::load("wk".to_string(), "https://dp.example.com".to_string());
        #[cfg(feature = "sync")]
        let _ = SyncRudderAnalytics::load("wk".to_string(), "https://dp.example.com".to_string());
    }

    #[test]
    fn retry_request_uses_only_remaining_elapsed_budget() {
        // Fixture: retry_request_uses_remaining_elapsed_budget (SDK-RUST-ASYNC-012)
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            let seam = DeterministicSeam::new(vec![
                MockOutcome::Response {
                    status: 503,
                    headers: vec![],
                    duration: Duration::from_millis(24_000),
                },
                MockOutcome::StallUntilDeadline,
            ]);

            let err = seam
                .run(profile, RetryConfig::default(), &valid_track())
                .unwrap_err();

            match err {
                AnalyticsError::RetryExhausted {
                    reason,
                    attempts,
                    elapsed,
                    ..
                } => {
                    assert_eq!(reason, RetryReason::ClientTimeout);
                    assert_eq!(attempts, 2);
                    assert_eq!(elapsed, Duration::from_secs(30));
                }
                other => panic!("expected RetryExhausted(ClientTimeout), got {:?}", other),
            }

            let obs = seam.observation.borrow();
            assert_eq!(obs.attempts.len(), 2);
            assert_eq!(obs.sleeps, vec![Duration::from_millis(100)]);
            assert_eq!(obs.attempts[1].timeout_budget, Duration::from_millis(5_900));
        }
    }

    #[test]
    fn retry_wait_reaching_elapsed_deadline_is_rejected_before_sleeping() {
        // Fixture: retry_wait_reaches_elapsed_deadline (SDK-RUST-ASYNC-012)
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            let seam = DeterministicSeam::new(vec![MockOutcome::Response {
                status: 429,
                headers: vec![("Retry-After", "1")],
                duration: Duration::from_millis(29_000),
            }]);

            let err = seam
                .run(profile, RetryConfig::default(), &valid_track())
                .unwrap_err();

            match err {
                AnalyticsError::RetryExhausted {
                    reason,
                    attempts,
                    retry_after,
                    ..
                } => {
                    assert_eq!(reason, RetryReason::ServerStatus(429));
                    assert_eq!(attempts, 1);
                    assert_eq!(retry_after, Some(Duration::from_secs(1)));
                }
                other => panic!("expected RetryExhausted, got {:?}", other),
            }

            let obs = seam.observation.borrow();
            assert_eq!(obs.attempts.len(), 1);
            assert!(obs.sleeps.is_empty());
        }
    }

    #[test]
    fn late_wakeup_after_elapsed_deadline_starts_no_new_attempt() {
        // Fixtures: retry_wakeup_after_elapsed_deadline, no_queue_retry_wakeup_after_deadline
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            // Attempt 1 ends at 29_000ms, scheduled delay 100ms, wakes up 901ms late -> 30_001ms.
            let seam = DeterministicSeam::new(vec![MockOutcome::Response {
                status: 503,
                headers: vec![],
                duration: Duration::from_millis(29_000),
            }])
            .with_wakeup_overshoot_ms(901);

            let err = seam
                .run(profile, RetryConfig::default(), &valid_track())
                .unwrap_err();

            match err {
                AnalyticsError::RetryExhausted {
                    reason,
                    attempts,
                    elapsed,
                    ..
                } => {
                    assert_eq!(reason, RetryReason::ServerStatus(503));
                    assert_eq!(attempts, 1);
                    assert_eq!(elapsed, Duration::from_millis(30_001));
                }
                other => panic!("expected RetryExhausted(server-503), got {:?}", other),
            }
            assert_eq!(seam.observation.borrow().attempts.len(), 1);
        }
    }

    #[test]
    fn shorter_request_timeout_remains_retryable_while_budget_remains() {
        // Fixtures: timeout_retryable, transport_no_response_retryable
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            let seam = DeterministicSeam::new(vec![
                MockOutcome::TransportTimeout {
                    duration: Duration::from_secs(2),
                },
                MockOutcome::TransportNetwork {
                    duration: Duration::from_secs(1),
                },
                MockOutcome::Response {
                    status: 200,
                    headers: vec![],
                    duration: Duration::from_millis(50),
                },
            ]);

            seam.run(profile, RetryConfig::default(), &valid_track())
                .unwrap();

            let obs = seam.observation.borrow();
            assert_eq!(obs.attempts.len(), 3);
            assert_eq!(
                obs.attempts[1].headers.get(HEADER_RETRY_REASON).unwrap(),
                "client-timeout"
            );
            assert_eq!(
                obs.attempts[2].headers.get(HEADER_RETRY_REASON).unwrap(),
                "client-network"
            );
        }
    }

    #[test]
    fn no_queue_http_429_retry_after_cases_match_shared_fixtures() {
        // Fixtures: no_queue_http_429_no_retry_after, no_queue_http_429_retry_after_seconds,
        // no_queue_http_429_retry_after_http_date_unsupported, no_queue_http_429_retry_after_invalid
        let config = RetryConfig {
            base_delay: Duration::from_secs(1),
            jitter_ratio: 0.0,
            ..Default::default()
        };

        for (header, expected_delay) in [
            (None, Duration::from_secs(1)),
            (Some(("Retry-After", "2")), Duration::from_secs(2)),
            (
                Some(("Retry-After", "Mon, 08 Jun 2026 10:02:00 GMT")),
                Duration::from_secs(1),
            ),
            (Some(("Retry-After", "later-ish")), Duration::from_secs(1)),
        ] {
            for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
                let headers = header.into_iter().collect();
                let seam = DeterministicSeam::new(vec![
                    MockOutcome::Response {
                        status: 429,
                        headers,
                        duration: Duration::ZERO,
                    },
                    MockOutcome::Response {
                        status: 200,
                        headers: vec![],
                        duration: Duration::ZERO,
                    },
                ]);

                seam.run(profile, config.clone(), &valid_track()).unwrap();
                assert_eq!(seam.observation.borrow().sleeps, vec![expected_delay]);
            }
        }
    }

    #[test]
    fn sync_async_terminal_error_category_equivalence() {
        // Fixture: sync_async_error_category_equivalence (SDK-RUST-ASYNC-007)
        for profile in [RuntimeProfile::AsyncNoQueue, RuntimeProfile::SyncNoQueue] {
            let seam = DeterministicSeam::new(vec![MockOutcome::Response {
                status: 400,
                headers: vec![],
                duration: Duration::ZERO,
            }]);
            let err = seam
                .run(profile, RetryConfig::default(), &valid_track())
                .unwrap_err();
            assert!(matches!(err, AnalyticsError::InvalidRequest(_)));
            assert_eq!(seam.observation.borrow().attempts.len(), 1);
        }
    }

    #[test]
    fn validated_retry_options_apply_equally_to_clients() {
        // Fixture: validated_retry_options_apply_to_both_clients (SDK-RUST-ASYNC-010)
        let custom = RetryConfig {
            max_retries: 5,
            max_elapsed_retry_time: Duration::from_secs(30),
            base_delay: Duration::from_millis(200),
            max_backoff_delay: Duration::from_secs(30),
            jitter_ratio: 0.1,
        };

        let async_client = RudderAnalytics::load_with_retry_config(
            "wk".to_string(),
            "http://dataplane.test".to_string(),
            custom.clone(),
        );
        assert_eq!(async_client.retry_config(), &custom);

        #[cfg(feature = "sync")]
        {
            let sync_client = SyncRudderAnalytics::load_with_retry_config(
                "wk".to_string(),
                "http://dataplane.test".to_string(),
                custom.clone(),
            );
            assert_eq!(sync_client.retry_config(), async_client.retry_config());
        }
    }

    #[test]
    fn pre_expired_clock_makes_zero_attempts() {
        let seam = DeterministicSeam::new(vec![]).with_initial_elapsed_ms(30_000);
        let err = seam
            .run(RuntimeProfile::AsyncNoQueue, RetryConfig::default(), &valid_track())
            .unwrap_err();
        assert!(matches!(
            err,
            AnalyticsError::RetryExhausted { attempts: 0, .. }
        ));
        assert_eq!(seam.observation.borrow().attempts.len(), 0);
    }
}
