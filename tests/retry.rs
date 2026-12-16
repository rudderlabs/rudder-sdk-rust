use rudderanalytics::errors::Error as AnalyticsError;
use rudderanalytics::message::{Batch, BatchMessage, Message, Track};
use rudderanalytics::retry::{RetryConfig, RetryReason};
use rudderanalytics::RudderAnalytics;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify};

#[derive(Debug, Clone)]
enum ServerStep {
    Respond {
        status: u16,
        reason: &'static str,
        headers: Vec<(String, String)>,
        delay: Duration,
    },
    HoldUntilNotify(Arc<Notify>),
    StallForever,
    /// Send the status line, headers, and a response body.
    RespondWithBody {
        status: u16,
        reason: &'static str,
        body: String,
    },
    /// Send the status line and headers, then a body shorter than Content-Length, then close.
    TruncatedBody {
        status: u16,
        reason: &'static str,
        headers: Vec<(String, String)>,
    },
    /// Send the status line and headers, then never finish the body.
    StallBody {
        status: u16,
        reason: &'static str,
    },
    /// Stream a multi-chunk response body and record how many body bytes the client read.
    StreamBody {
        status: u16,
        reason: &'static str,
        chunk_size: usize,
        chunk_count: usize,
        chunk_delay: Duration,
        bytes_written: Arc<AtomicUsize>,
    },
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| k == &lower)
            .map(|(_, v)| v.as_str())
    }
}

struct FakeDataplane {
    url: String,
    request_count: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    first_request_seen: Arc<Notify>,
    shutdown: Arc<Notify>,
    handle: tokio::task::JoinHandle<()>,
}

impl FakeDataplane {
    async fn start(steps: Vec<ServerStep>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let request_count = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let first_request_seen = Arc::new(Notify::new());
        let shutdown = Arc::new(Notify::new());

        let count_clone = Arc::clone(&request_count);
        let requests_clone = Arc::clone(&requests);
        let seen_clone = Arc::clone(&first_request_seen);
        let shutdown_clone = Arc::clone(&shutdown);
        let queue = Arc::new(Mutex::new(VecDeque::from(steps)));

        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_clone.notified() => break,
                    accept_res = listener.accept() => {
                        let Ok((mut stream, _)) = accept_res else {
                            break;
                        };
                        let step = {
                            let mut q = queue.lock().await;
                            q.pop_front().unwrap_or(ServerStep::Respond {
                                status: 200,
                                reason: "OK",
                                headers: Vec::new(),
                                delay: Duration::ZERO,
                            })
                        };
                        let count_c = Arc::clone(&count_clone);
                        let reqs_c = Arc::clone(&requests_clone);
                        let seen_c = Arc::clone(&seen_clone);
                        tokio::spawn(async move {
                            if let Some(req) = read_http_request(&mut stream).await {
                                reqs_c.lock().await.push(req);
                            }
                            count_c.fetch_add(1, Ordering::SeqCst);
                            seen_c.notify_waiters();

                            match step {
                                ServerStep::Respond { status, reason, headers, delay } => {
                                    if delay > Duration::ZERO {
                                        tokio::time::sleep(delay).await;
                                    }
                                    write_response(&mut stream, status, reason, &headers).await;
                                }
                                ServerStep::HoldUntilNotify(gate) => {
                                    gate.notified().await;
                                    write_response(&mut stream, 200, "OK", &[]).await;
                                }
                                ServerStep::StallForever => {
                                    tokio::time::sleep(Duration::from_secs(60)).await;
                                }
                                ServerStep::RespondWithBody { status, reason, body } => {
                                    let raw = format!(
                                        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        status,
                                        reason,
                                        body.len(),
                                        body
                                    );
                                    let _ = stream.write_all(raw.as_bytes()).await;
                                    let _ = stream.flush().await;
                                }
                                ServerStep::TruncatedBody { status, reason, headers } => {
                                    write_partial_body_response(&mut stream, status, reason, &headers).await;
                                }
                                ServerStep::StallBody { status, reason } => {
                                    write_partial_body_response(&mut stream, status, reason, &[]).await;
                                    tokio::time::sleep(Duration::from_secs(60)).await;
                                }
                                ServerStep::StreamBody {
                                    status,
                                    reason,
                                    chunk_size,
                                    chunk_count,
                                    chunk_delay,
                                    bytes_written,
                                } => {
                                    write_streamed_body_response(
                                        &mut stream,
                                        status,
                                        reason,
                                        chunk_size,
                                        chunk_count,
                                        chunk_delay,
                                        &bytes_written,
                                    )
                                    .await;
                                }
                            }
                        });
                    }
                }
            }
        });

        Self {
            url,
            request_count,
            requests,
            first_request_seen,
            shutdown,
            handle,
        }
    }

    async fn finish(self) -> (usize, Vec<RecordedRequest>) {
        self.shutdown.notify_waiters();
        let _ = self.handle.await;
        let count = self.request_count.load(Ordering::SeqCst);
        let reqs = self.requests.lock().await.clone();
        (count, reqs)
    }
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(String, String)],
) {
    let mut raw = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: 0\r\nConnection: close\r\n",
        status, reason
    );
    for (name, value) in headers {
        raw.push_str(&format!("{}: {}\r\n", name, value));
    }
    raw.push_str("\r\n");
    let _ = stream.write_all(raw.as_bytes()).await;
    let _ = stream.flush().await;
}

/// Write a response that announces a 100-byte body but sends only 10 bytes.
async fn write_partial_body_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(String, String)],
) {
    let mut raw = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: 100\r\nConnection: close\r\n",
        status, reason
    );
    for (name, value) in headers {
        raw.push_str(&format!("{}: {}\r\n", name, value));
    }
    raw.push_str("\r\n");
    raw.push_str("truncated.");
    let _ = stream.write_all(raw.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn write_streamed_body_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    chunk_size: usize,
    chunk_count: usize,
    chunk_delay: Duration,
    bytes_written: &AtomicUsize,
) {
    let total_len = chunk_size * chunk_count;
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status, reason, total_len
    );
    if stream.write_all(header.as_bytes()).await.is_err() {
        return;
    }
    let chunk = vec![b'x'; chunk_size];
    for _ in 0..chunk_count {
        if chunk_delay > Duration::ZERO {
            tokio::time::sleep(chunk_delay).await;
        }
        if stream.write_all(&chunk).await.is_err() {
            return;
        }
        if stream.flush().await.is_err() {
            return;
        }
        bytes_written.fetch_add(chunk.len(), Ordering::SeqCst);
    }
}

fn truncated(status: u16, reason: &'static str, headers: &[(&str, &str)]) -> ServerStep {
    ServerStep::TruncatedBody {
        status,
        reason,
        headers: headers
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect(),
    }
}

async fn read_http_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 2048];
    let mut expected_len = None;

    loop {
        match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                buffer.extend_from_slice(&chunk[..n]);
                if expected_len.is_none() {
                    if let Some(header_end) = find_header_end(&buffer) {
                        let header_str = String::from_utf8_lossy(&buffer[..header_end]);
                        let content_len = parse_content_length(&header_str).unwrap_or(0);
                        expected_len = Some(header_end + 4 + content_len);
                    }
                }
                if expected_len.map(|len| buffer.len() >= len).unwrap_or(false) {
                    break;
                }
            }
            _ => break,
        }
    }

    parse_http_request(&buffer)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_content_length(headers: &str) -> Option<usize> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            value.trim().parse().ok()
        } else {
            None
        }
    })
}

fn parse_http_request(buf: &[u8]) -> Option<RecordedRequest> {
    let header_end = find_header_end(buf)?;
    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_text.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect();
    let body = String::from_utf8_lossy(&buf[header_end + 4..]).to_string();
    Some(RecordedRequest {
        method,
        path,
        headers,
        body,
    })
}

fn respond(status: u16, reason: &'static str) -> ServerStep {
    ServerStep::Respond {
        status,
        reason,
        headers: Vec::new(),
        delay: Duration::ZERO,
    }
}

fn respond_with_header(
    status: u16,
    reason: &'static str,
    name: &str,
    value: &str,
) -> ServerStep {
    ServerStep::Respond {
        status,
        reason,
        headers: vec![(name.to_string(), value.to_string())],
        delay: Duration::ZERO,
    }
}

fn fast_retry_config(max_retries: u32) -> RetryConfig {
    RetryConfig {
        max_retries,
        max_elapsed_retry_time: Duration::from_secs(10),
        base_delay: Duration::from_millis(10),
        max_backoff_delay: Duration::from_millis(20),
        jitter_ratio: 0.0,
    }
}

fn track_message(event: &str) -> Message {
    Message::Track(Track {
        user_id: Some("user-1".to_string()),
        event: event.to_string(),
        ..Default::default()
    })
}

fn expected_authorization_header() -> String {
    let encoded_write_key = ["d3JpdGU", "ta2V5", "Og=="].concat();
    format!("Basic {}", encoded_write_key)
}

#[tokio::test]
async fn async_retries_429_and_emits_retry_headers_with_stable_message_id() {
    // Fixtures: integration_429_retry_after_then_200, retry_preserves_message_id,
    // first_attempt_has_no_retry_headers, retry_attempt_has_retry_headers
    let server = FakeDataplane::start(vec![
        respond_with_header(429, "Too Many Requests", "Retry-After", "1"),
        respond(200, "OK"),
    ])
    .await;

    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );

    let start = Instant::now();
    let result = analytics.send(&track_message("Retry Contract Event")).await;
    let elapsed = start.elapsed();
    let (count, requests) = server.finish().await;

    assert!(result.is_ok(), "expected retry to succeed: {:?}", result);
    assert_eq!(count, 2);
    assert_eq!(requests.len(), 2);
    assert!(
        elapsed >= Duration::from_millis(950),
        "expected Retry-After >= 1s to be honored, elapsed {:?}",
        elapsed
    );

    let auth = expected_authorization_header();
    for req in &requests {
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/track");
        assert_eq!(req.header("authorization"), Some(auth.as_str()));
        assert!(req
            .header("content-type")
            .map(|ct| ct.starts_with("application/json"))
            .unwrap_or(false));
    }

    // Attempt 1 omits retry metadata headers; attempt 2 includes them.
    assert!(requests[0].header("rsa-retry-attempt").is_none());
    assert!(requests[0].header("rsa-since-last-attempt").is_none());
    assert!(requests[0].header("rsa-since-first-attempt").is_none());
    assert!(requests[0].header("rsa-retry-reason").is_none());

    assert_eq!(requests[1].header("rsa-retry-attempt"), Some("1"));
    assert_eq!(requests[1].header("rsa-retry-reason"), Some("server-429"));
    assert!(requests[1].header("rsa-since-last-attempt").is_some());
    assert!(requests[1].header("rsa-since-first-attempt").is_some());

    // Payload and messageId stay identical across retries.
    assert_eq!(requests[0].body, requests[1].body);
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert!(body["messageId"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
    assert_eq!(body["event"], "Retry Contract Event");
}

#[tokio::test]
async fn async_does_not_retry_terminal_4xx_statuses() {
    // Fixture: integration_terminal_4xx_no_retry (SDK-HTTP-RETRY-002, 013, 015)
    for status in [400, 401, 403, 404, 413, 415, 422] {
        let server = FakeDataplane::start(vec![respond(status, "Terminal Client Error")]).await;
        let analytics = RudderAnalytics::load_with_retry_config(
            "write-key".to_string(),
            server.url.clone(),
            fast_retry_config(3),
        );

        let result = analytics.send(&track_message("Terminal")).await;
        let (count, _) = server.finish().await;

        assert!(
            matches!(result, Err(AnalyticsError::InvalidRequest(_))),
            "expected InvalidRequest for status {}, got {:?}",
            status,
            result
        );
        assert_eq!(count, 1, "expected status {} not to retry", status);
    }
}

#[tokio::test]
async fn async_retries_common_5xx_until_success() {
    for status in [500, 502, 503, 504] {
        let server = FakeDataplane::start(vec![
            respond(status, "Server Error"),
            respond(200, "OK"),
        ])
        .await;
        let analytics = RudderAnalytics::load_with_retry_config(
            "write-key".to_string(),
            server.url.clone(),
            fast_retry_config(3),
        );

        let result = analytics.send(&track_message("Retry 5xx")).await;
        let (count, _) = server.finish().await;

        assert!(result.is_ok(), "expected status {} to retry", status);
        assert_eq!(count, 2);
    }
}

#[tokio::test]
async fn async_returns_retry_exhausted_when_attempt_budget_expires() {
    let server = FakeDataplane::start(vec![
        respond(429, "Too Many Requests"),
        respond(429, "Too Many Requests"),
    ])
    .await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(1),
    );

    let result = analytics.send(&track_message("Exhausted")).await;
    let (count, _) = server.finish().await;

    match result {
        Err(AnalyticsError::RetryExhausted {
            reason,
            attempts,
            retry_after,
            ..
        }) => {
            assert_eq!(reason, RetryReason::ServerStatus(429));
            assert_eq!(attempts, 2);
            assert_eq!(retry_after, None);
        }
        other => panic!("expected RetryExhausted, got {:?}", other),
    }
    assert_eq!(count, 2);
}

#[tokio::test]
async fn async_stalled_request_stops_at_elapsed_deadline() {
    // Fixture: stalled_request_exhausts_elapsed_budget (SDK-RUST-ASYNC-012)
    let server = FakeDataplane::start(vec![ServerStep::StallForever]).await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        RetryConfig {
            max_retries: 3,
            max_elapsed_retry_time: Duration::from_millis(150),
            base_delay: Duration::from_millis(10),
            max_backoff_delay: Duration::from_millis(20),
            jitter_ratio: 0.0,
        },
    );

    let start = Instant::now();
    let result = analytics.send(&track_message("Stalled")).await;
    let elapsed = start.elapsed();
    let (count, _) = server.finish().await;

    match result {
        Err(AnalyticsError::RetryExhausted {
            reason, attempts, ..
        }) => {
            assert_eq!(reason, RetryReason::ClientTimeout);
            assert_eq!(attempts, 1);
        }
        other => panic!("expected RetryExhausted(ClientTimeout), got {:?}", other),
    }
    assert_eq!(count, 1);
    assert!(
        elapsed < Duration::from_secs(2),
        "stalled request should stop near 150ms deadline, elapsed {:?}",
        elapsed
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_request_yields_to_peer_task_on_single_thread_executor() {
    // Fixture: async_request_yields_executor (SDK-RUST-ASYNC-005)
    let release_response = Arc::new(Notify::new());
    let server = FakeDataplane::start(vec![ServerStep::HoldUntilNotify(Arc::clone(
        &release_response,
    ))])
    .await;

    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );
    let peer_ran = Arc::new(AtomicBool::new(false));
    let peer_ran_clone = Arc::clone(&peer_ran);
    let first_seen = Arc::clone(&server.first_request_seen);
    let release_clone = Arc::clone(&release_response);

    let send_task = tokio::spawn(async move { analytics.send(&track_message("Yield Request")).await });
    let peer_task = tokio::spawn(async move {
        first_seen.notified().await;
        peer_ran_clone.store(true, Ordering::SeqCst);
        release_clone.notify_one();
    });

    let (send_res, peer_res) = tokio::join!(send_task, peer_task);
    assert!(peer_res.is_ok());
    assert!(send_res.unwrap().is_ok());
    assert!(peer_ran.load(Ordering::SeqCst));

    let (count, _) = server.finish().await;
    assert_eq!(count, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn async_retry_wait_yields_to_peer_task_on_single_thread_executor() {
    // Fixture: async_retry_wait_yields_executor (SDK-RUST-ASYNC-005)
    let server = FakeDataplane::start(vec![
        respond_with_header(429, "Too Many Requests", "Retry-After", "1"),
        respond(200, "OK"),
    ])
    .await;

    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );

    let peer_ticks = Arc::new(AtomicUsize::new(0));
    let peer_ticks_clone = Arc::clone(&peer_ticks);
    let first_seen = Arc::clone(&server.first_request_seen);

    let send_task = tokio::spawn(async move { analytics.send(&track_message("Yield Timer")).await });
    let peer_task = tokio::spawn(async move {
        first_seen.notified().await;
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            peer_ticks_clone.fetch_add(1, Ordering::SeqCst);
        }
    });

    let (send_res, peer_res) = tokio::join!(send_task, peer_task);
    assert!(peer_res.is_ok());
    assert!(send_res.unwrap().is_ok());
    assert_eq!(peer_ticks.load(Ordering::SeqCst), 5);

    let (count, _) = server.finish().await;
    assert_eq!(count, 2);
}

#[tokio::test]
async fn dropped_async_send_future_stops_remaining_retries() {
    // Fixture: dropped_future_stops_retry (SDK-RUST-ASYNC-006)
    let server = FakeDataplane::start(vec![
        respond_with_header(429, "Too Many Requests", "Retry-After", "1"),
        respond(200, "OK"),
    ])
    .await;

    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );

    let first_seen = Arc::clone(&server.first_request_seen);
    let msg = track_message("Cancelled Send");

    {
        let send_fut = analytics.send(&msg);
        tokio::pin!(send_fut);

        tokio::select! {
            _ = &mut send_fut => panic!("send should still be waiting in retry timer"),
            _ = async {
                first_seen.notified().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            } => {}
        }
        // `send_fut` is dropped here while waiting on the 1-second retry timer.
    }

    // Wait past the scheduled 1-second retry window to confirm no detached task retries.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let (count, _) = server.finish().await;
    assert_eq!(count, 1, "dropped future must not trigger a retry request");
}

#[tokio::test]
async fn concurrent_async_sends_have_independent_retry_state() {
    // Fixture: concurrent_sends_have_independent_state (SDK-RUST-ASYNC-006)
    let server_a = FakeDataplane::start(vec![
        respond(503, "Service Unavailable"),
        respond(200, "OK"),
    ])
    .await;
    let server_b = FakeDataplane::start(vec![respond(200, "OK")]).await;

    let client_a = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server_a.url.clone(),
        fast_retry_config(3),
    );
    let client_b = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server_b.url.clone(),
        fast_retry_config(3),
    );

    let msg_a = track_message("Send A");
    let msg_b = track_message("Send B");
    let (res_a, res_b) = tokio::join!(client_a.send(&msg_a), client_b.send(&msg_b));

    assert!(res_a.is_ok());
    assert!(res_b.is_ok());

    let (count_a, _) = server_a.finish().await;
    let (count_b, _) = server_b.finish().await;
    assert_eq!(count_a, 2);
    assert_eq!(count_b, 1);
}

#[tokio::test]
async fn async_truncated_body_keeps_status_classification() {
    // Fixture: body_read_failure_keeps_status_classification (SDK-RUST-ASYNC-012)
    // A terminal 401 with a truncated body does not retry.
    let server = FakeDataplane::start(vec![truncated(401, "Unauthorized", &[])]).await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );
    let result = analytics.send(&track_message("Truncated 401")).await;
    let (count, _) = server.finish().await;
    assert!(
        matches!(result, Err(AnalyticsError::InvalidRequest(_))),
        "expected InvalidRequest, got {:?}",
        result
    );
    assert_eq!(count, 1, "a terminal status must not retry");

    // A 429 with a truncated body keeps its reason and Retry-After.
    let server = FakeDataplane::start(vec![truncated(
        429,
        "Too Many Requests",
        &[("Retry-After", "120")],
    )])
    .await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );
    let result = analytics.send(&track_message("Truncated 429")).await;
    let (count, _) = server.finish().await;
    assert_eq!(count, 1);
    match result {
        Err(AnalyticsError::RetryExhausted {
            reason,
            retry_after,
            ..
        }) => {
            assert_eq!(reason, RetryReason::ServerStatus(429));
            assert_eq!(retry_after, Some(Duration::from_secs(120)));
        }
        other => panic!("expected RetryExhausted(server-429), got {:?}", other),
    }

    // A 200 with a truncated body is a delivered event.
    let server = FakeDataplane::start(vec![truncated(200, "OK", &[])]).await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );
    let result = analytics.send(&track_message("Truncated 200")).await;
    let (count, _) = server.finish().await;
    assert!(result.is_ok(), "expected success, got {:?}", result);
    assert_eq!(count, 1);
}

#[tokio::test]
async fn async_body_stalled_until_deadline_keeps_received_success() {
    // Fixture: body_read_failure_keeps_status_classification (SDK-RUST-ASYNC-012)
    let server = FakeDataplane::start(vec![ServerStep::StallBody {
        status: 200,
        reason: "OK",
    }])
    .await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        RetryConfig {
            max_retries: 3,
            max_elapsed_retry_time: Duration::from_millis(150),
            base_delay: Duration::from_millis(10),
            max_backoff_delay: Duration::from_millis(20),
            jitter_ratio: 0.0,
        },
    );
    let start = Instant::now();
    let result = analytics.send(&track_message("Stalled Body")).await;
    let elapsed = start.elapsed();
    let (count, _) = server.finish().await;
    assert!(result.is_ok(), "a received 200 must not become a timeout: {:?}", result);
    assert_eq!(count, 1);
    assert!(elapsed < Duration::from_secs(2), "elapsed {:?}", elapsed);
}

#[tokio::test]
async fn async_drains_multi_mib_response_body_in_chunks_and_bounds_slow_body_by_deadline() {
    let bytes_written = Arc::new(AtomicUsize::new(0));
    let total_bytes = 8 * 1024 * 1024;
    let server = FakeDataplane::start(vec![ServerStep::StreamBody {
        status: 200,
        reason: "OK",
        chunk_size: 64 * 1024,
        chunk_count: 128,
        chunk_delay: Duration::ZERO,
        bytes_written: Arc::clone(&bytes_written),
    }])
    .await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );

    let result = analytics.send(&track_message("Large Async Body")).await;
    let (count, _) = server.finish().await;
    assert!(result.is_ok(), "expected success, got {:?}", result);
    assert_eq!(count, 1);
    assert_eq!(bytes_written.load(Ordering::SeqCst), total_bytes);

    // A slow multi-chunk body must stop at the single per-attempt deadline instead
    // of resetting the timeout on each chunk, while keeping the received 200 status.
    let slow_bytes = Arc::new(AtomicUsize::new(0));
    let slow_server = FakeDataplane::start(vec![ServerStep::StreamBody {
        status: 200,
        reason: "OK",
        chunk_size: 4096,
        chunk_count: 25,
        chunk_delay: Duration::from_millis(40),
        bytes_written: Arc::clone(&slow_bytes),
    }])
    .await;
    let slow_analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        slow_server.url.clone(),
        RetryConfig {
            max_retries: 3,
            max_elapsed_retry_time: Duration::from_millis(150),
            base_delay: Duration::from_millis(10),
            max_backoff_delay: Duration::from_millis(20),
            jitter_ratio: 0.0,
        },
    );

    let start = Instant::now();
    let slow_result = slow_analytics.send(&track_message("Slow Chunked Body")).await;
    let elapsed = start.elapsed();
    let (slow_count, _) = slow_server.finish().await;
    assert!(slow_result.is_ok(), "expected success, got {:?}", slow_result);
    assert_eq!(slow_count, 1);
    assert!(
        elapsed < Duration::from_millis(700),
        "chunked drain must stop near 150ms total deadline rather than 1000ms, elapsed {:?}",
        elapsed
    );
}

fn body_json(request: &RecordedRequest) -> serde_json::Value {
    serde_json::from_str(&request.body).expect("request body must be JSON")
}

#[tokio::test]
async fn async_retries_408_with_stable_message_id() {
    let server = FakeDataplane::start(vec![
        respond(408, "Request Timeout"),
        respond(200, "OK"),
    ])
    .await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );
    let result = analytics.send(&track_message("408 Async Replay")).await;
    let (count, reqs) = server.finish().await;
    assert!(result.is_ok(), "expected 408 recovery, got {:?}", result);
    assert_eq!(count, 2);
    assert_eq!(reqs[1].header("rsa-retry-attempt"), Some("1"));
    assert_eq!(reqs[1].header("rsa-retry-reason"), Some("server-408"));
    let id0 = body_json(&reqs[0])["messageId"].as_str().unwrap().to_string();
    let id1 = body_json(&reqs[1])["messageId"].as_str().unwrap().to_string();
    assert!(!id0.is_empty());
    assert_eq!(id0, id1);
}

#[tokio::test]
async fn async_terminal_error_includes_status_text_and_bounded_server_reason() {
    let oversized = "x".repeat(70_000);
    let server = FakeDataplane::start(vec![
        ServerStep::RespondWithBody {
            status: 401,
            reason: "Unauthorized",
            body: r#"{"error":"Invalid Write Key"}"#.to_string(),
        },
        ServerStep::RespondWithBody {
            status: 400,
            reason: "Bad Request",
            body: oversized,
        },
    ])
    .await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );

    let err_401 = analytics.send(&track_message("401 Diag")).await.unwrap_err();
    match err_401 {
        AnalyticsError::InvalidRequest(msg) => {
            assert!(msg.contains("status code: 401"), "got {}", msg);
            assert!(msg.contains("status text: Unauthorized"), "got {}", msg);
            assert!(msg.contains("reason: invalid-write-key"), "got {}", msg);
            assert!(msg.contains("server message: Invalid Write Key"), "got {}", msg);
        }
        other => panic!("expected InvalidRequest, got {:?}", other),
    }

    let err_400 = analytics.send(&track_message("400 Truncated Diag")).await.unwrap_err();
    match err_400 {
        AnalyticsError::InvalidRequest(msg) => {
            assert!(msg.contains("status code: 400"), "got {}", msg);
            assert!(msg.contains("status text: Bad Request"), "got {}", msg);
            assert!(msg.len() < 66_000, "diagnostic message must cap body at 65536 bytes, got {}", msg.len());
        }
        other => panic!("expected InvalidRequest, got {:?}", other),
    }

    let (count, _) = server.finish().await;
    assert_eq!(count, 2);
}

#[tokio::test]
async fn async_caller_message_id_is_kept_across_retries_and_resends() {
    // Fixture: caller_message_id_is_preserved (SDK-RUST-ASYNC-013)
    let server = FakeDataplane::start(vec![
        respond(503, "Service Unavailable"),
        respond(200, "OK"),
        respond(200, "OK"),
    ])
    .await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );
    let message = Message::Track(Track {
        message_id: Some("caller-message-1".to_string()),
        user_id: Some("user-1".to_string()),
        event: "Caller Id".to_string(),
        ..Default::default()
    });

    analytics.send(&message).await.unwrap();
    // A second send of the same message, as after RetryableLater or RetryExhausted.
    analytics.send(&message).await.unwrap();
    let (count, requests) = server.finish().await;

    assert_eq!(count, 3);
    for request in &requests {
        assert_eq!(body_json(request)["messageId"], "caller-message-1");
    }
}

#[tokio::test]
async fn async_batch_items_keep_caller_message_ids_and_generate_missing_ones() {
    // Fixture: caller_message_id_is_preserved (SDK-RUST-ASYNC-013)
    let server = FakeDataplane::start(vec![
        respond(503, "Service Unavailable"),
        respond(200, "OK"),
    ])
    .await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );
    let message = Message::Batch(Batch {
        batch: vec![
            BatchMessage::Track(Track {
                message_id: Some("caller-batch-item".to_string()),
                user_id: Some("user-1".to_string()),
                event: "With Id".to_string(),
                ..Default::default()
            }),
            BatchMessage::Track(Track {
                message_id: Some(String::new()),
                user_id: Some("user-2".to_string()),
                event: "Empty Id".to_string(),
                ..Default::default()
            }),
        ],
        ..Default::default()
    });

    analytics.send(&message).await.unwrap();
    let (count, requests) = server.finish().await;

    assert_eq!(count, 2);
    let first = body_json(&requests[0]);
    let retry = body_json(&requests[1]);
    assert_eq!(first["batch"][0]["messageId"], "caller-batch-item");
    let generated = first["batch"][1]["messageId"].as_str().unwrap();
    assert!(!generated.is_empty(), "an empty caller id must be replaced");
    assert_eq!(retry["batch"][0]["messageId"], "caller-batch-item");
    assert_eq!(retry["batch"][1]["messageId"].as_str(), Some(generated));
}

/// A reqwest retry policy that would retry 503 inside reqwest, invisible to the SDK.
fn caller_retry_policy_for_503() -> reqwest::retry::Builder {
    reqwest::retry::for_host("127.0.0.1")
        .no_budget()
        .classify_fn(|req_rep| {
            if req_rep.status() == Some(reqwest::StatusCode::SERVICE_UNAVAILABLE) {
                req_rep.retryable()
            } else {
                req_rep.success()
            }
        })
}

fn custom_transport_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-custom-transport", "yes".parse().unwrap());
    headers
}

#[tokio::test]
async fn async_http_client_builder_is_used_and_sdk_keeps_retry_control() {
    // Fixture: caller_http_client_builder_keeps_sdk_retry_control (SDK-RUST-ASYNC-015)
    let server = FakeDataplane::start(vec![
        respond(503, "Service Unavailable"),
        respond(200, "OK"),
    ])
    .await;
    let builder = reqwest::Client::builder()
        .default_headers(custom_transport_headers())
        .retry(caller_retry_policy_for_503());
    let analytics = RudderAnalytics::load_with_http_client_builder(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
        builder,
    )
    .expect("builder must produce a client");

    analytics.send(&track_message("Custom Transport")).await.unwrap();
    let (count, requests) = server.finish().await;

    assert_eq!(count, 2);
    for request in &requests {
        assert_eq!(request.header("x-custom-transport"), Some("yes"));
    }
    // The second request is an SDK retry, not a hidden reqwest retry.
    assert!(requests[0].header("rsa-retry-attempt").is_none());
    assert_eq!(requests[1].header("rsa-retry-attempt"), Some("1"));
    assert_eq!(requests[1].header("rsa-retry-reason"), Some("server-503"));
}

#[tokio::test]
async fn async_redirect_loop_returns_send_request_error_without_sdk_retries() {
    let steps = (0..50)
        .map(|_| respond_with_header(307, "Temporary Redirect", "Location", "/v1/track"))
        .collect();
    let server = FakeDataplane::start(steps).await;
    let analytics = RudderAnalytics::load_with_retry_config(
        "write-key".to_string(),
        server.url.clone(),
        fast_retry_config(3),
    );

    let result = analytics.send(&track_message("Redirect Loop")).await;
    let (count, requests) = server.finish().await;

    match result {
        Err(AnalyticsError::SendRequestError(err)) => {
            assert!(err.is_redirect(), "expected redirect error, got {:?}", err);
        }
        other => panic!("expected SendRequestError(is_redirect), got {:?}", other),
    }
    // Default reqwest redirect policy follows 10 hops (1 initial POST + 10 redirects = 11 POSTs)
    // and must not repeat the chain across the 4 SDK attempts (44 POSTs).
    assert_eq!(count, 11);
    assert!(requests
        .iter()
        .all(|req| req.header("rsa-retry-attempt").is_none()));

    let limited_steps = (0..20)
        .map(|_| respond_with_header(307, "Temporary Redirect", "Location", "/v1/track"))
        .collect();
    let limited_server = FakeDataplane::start(limited_steps).await;
    let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::limited(2));
    let limited_analytics = RudderAnalytics::load_with_http_client_builder(
        "write-key".to_string(),
        limited_server.url.clone(),
        fast_retry_config(3),
        builder,
    )
    .expect("builder must produce a client");

    let limited_result = limited_analytics
        .send(&track_message("Limited Redirect Loop"))
        .await;
    let (limited_count, _) = limited_server.finish().await;

    match limited_result {
        Err(AnalyticsError::SendRequestError(err)) => {
            assert!(err.is_redirect(), "expected redirect error, got {:?}", err);
        }
        other => panic!("expected SendRequestError(is_redirect), got {:?}", other),
    }
    assert_eq!(limited_count, 3);
}

#[cfg(feature = "sync")]
mod sync_integration_tests {
    use super::*;
    use rudderanalytics::SyncRudderAnalytics;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_client_matches_async_request_and_retry_contract() {
        // Fixtures: sync_client_is_separate_type, sync_async_request_equivalence
        let server = FakeDataplane::start(vec![
            respond(503, "Service Unavailable"),
            respond(200, "OK"),
        ])
        .await;
        let url = server.url.clone();

        let result = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
            );
            analytics.send(&track_message("Sync Retry Event"))
        })
        .await
        .unwrap();

        let (count, requests) = server.finish().await;
        assert!(result.is_ok(), "expected sync retry to succeed: {:?}", result);
        assert_eq!(count, 2);
        assert_eq!(requests.len(), 2);

        let auth = expected_authorization_header();
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/v1/track");
        assert_eq!(requests[0].header("authorization"), Some(auth.as_str()));
        assert!(requests[0].header("rsa-retry-attempt").is_none());
        assert_eq!(requests[1].header("rsa-retry-attempt"), Some("1"));
        assert_eq!(requests[1].header("rsa-retry-reason"), Some("server-503"));
        assert_eq!(requests[0].body, requests[1].body);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_client_returns_retryable_later_when_retry_after_exceeds_blocking_limit() {
        // Fixture: sync_retry_after_exceeds_blocking_limit (SDK-RUST-ASYNC-012)
        let server = FakeDataplane::start(vec![respond_with_header(
            429,
            "Too Many Requests",
            "Retry-After",
            "120",
        )])
        .await;
        let url = server.url.clone();

        let start = Instant::now();
        let result = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
            );
            analytics.send(&track_message("Sync Rate Limited"))
        })
        .await
        .unwrap();
        let elapsed = start.elapsed();

        let (count, _) = server.finish().await;
        assert_eq!(count, 1, "must not send a second request after blocking-limit refusal");
        assert!(
            elapsed < Duration::from_secs(2),
            "must return without blocking, elapsed {:?}",
            elapsed
        );

        match result {
            Err(AnalyticsError::RetryableLater {
                reason,
                retry_after,
                selected_delay,
            }) => {
                assert_eq!(reason, RetryReason::ServerStatus(429));
                assert_eq!(retry_after, Some(Duration::from_secs(120)));
                assert_eq!(selected_delay, Duration::from_secs(120));
            }
            other => panic!("expected RetryableLater, got {:?}", other),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_truncated_body_keeps_status_classification() {
        // Fixture: body_read_failure_keeps_status_classification (SDK-RUST-ASYNC-012)
        let server = FakeDataplane::start(vec![
            truncated(401, "Unauthorized", &[]),
            truncated(429, "Too Many Requests", &[("Retry-After", "120")]),
            truncated(200, "OK", &[]),
        ])
        .await;
        let url = server.url.clone();

        let results = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
            );
            (
                analytics.send(&track_message("Truncated 401")),
                analytics.send(&track_message("Truncated 429")),
                analytics.send(&track_message("Truncated 200")),
            )
        })
        .await
        .unwrap();

        let (count, _) = server.finish().await;
        assert_eq!(count, 3, "no truncated response may cause a retry");
        assert!(
            matches!(results.0, Err(AnalyticsError::InvalidRequest(_))),
            "expected InvalidRequest, got {:?}",
            results.0
        );
        match results.1 {
            Err(AnalyticsError::RetryableLater {
                reason,
                retry_after,
                ..
            }) => {
                assert_eq!(reason, RetryReason::ServerStatus(429));
                assert_eq!(retry_after, Some(Duration::from_secs(120)));
            }
            other => panic!("expected RetryableLater(server-429), got {:?}", other),
        }
        assert!(results.2.is_ok(), "expected success, got {:?}", results.2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_caller_message_id_is_kept_across_retries_and_resends() {
        // Fixture: caller_message_id_is_preserved (SDK-RUST-ASYNC-013)
        let server = FakeDataplane::start(vec![
            respond(503, "Service Unavailable"),
            respond(200, "OK"),
            respond(200, "OK"),
        ])
        .await;
        let url = server.url.clone();

        tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
            );
            let message = Message::Track(Track {
                message_id: Some("caller-message-1".to_string()),
                user_id: Some("user-1".to_string()),
                event: "Caller Id".to_string(),
                ..Default::default()
            });
            analytics.send(&message).unwrap();
            analytics.send(&message).unwrap();
        })
        .await
        .unwrap();

        let (count, requests) = server.finish().await;
        assert_eq!(count, 3);
        for request in &requests {
            assert_eq!(body_json(request)["messageId"], "caller-message-1");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_http_client_builder_is_used_and_sdk_keeps_retry_control() {
        // Fixture: caller_http_client_builder_keeps_sdk_retry_control (SDK-RUST-ASYNC-015)
        let server = FakeDataplane::start(vec![
            respond(503, "Service Unavailable"),
            respond(200, "OK"),
        ])
        .await;
        let url = server.url.clone();

        tokio::task::spawn_blocking(move || {
            let builder = reqwest::blocking::Client::builder()
                .default_headers(custom_transport_headers())
                .retry(caller_retry_policy_for_503());
            let analytics = SyncRudderAnalytics::load_with_http_client_builder(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
                builder,
            )
            .expect("builder must produce a client");
            analytics.send(&track_message("Custom Transport")).unwrap();
        })
        .await
        .unwrap();

        let (count, requests) = server.finish().await;
        assert_eq!(count, 2);
        for request in &requests {
            assert_eq!(request.header("x-custom-transport"), Some("yes"));
        }
        assert!(requests[0].header("rsa-retry-attempt").is_none());
        assert_eq!(requests[1].header("rsa-retry-attempt"), Some("1"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_redirect_loop_returns_send_request_error_without_sdk_retries() {
        let steps = (0..50)
            .map(|_| respond_with_header(307, "Temporary Redirect", "Location", "/v1/track"))
            .collect();
        let server = FakeDataplane::start(steps).await;
        let url = server.url.clone();

        let result = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
            );
            analytics.send(&track_message("Sync Redirect Loop"))
        })
        .await
        .unwrap();

        let (count, requests) = server.finish().await;
        match result {
            Err(AnalyticsError::SendRequestError(err)) => {
                assert!(err.is_redirect(), "expected redirect error, got {:?}", err);
            }
            other => panic!("expected SendRequestError(is_redirect), got {:?}", other),
        }
        assert_eq!(count, 11);
        assert!(requests
            .iter()
            .all(|req| req.header("rsa-retry-attempt").is_none()));

        let limited_steps = (0..20)
            .map(|_| respond_with_header(307, "Temporary Redirect", "Location", "/v1/track"))
            .collect();
        let limited_server = FakeDataplane::start(limited_steps).await;
        let limited_url = limited_server.url.clone();

        let limited_result = tokio::task::spawn_blocking(move || {
            let builder = reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::limited(2));
            let analytics = SyncRudderAnalytics::load_with_http_client_builder(
                "write-key".to_string(),
                limited_url,
                fast_retry_config(3),
                builder,
            )
            .expect("builder must produce a client");
            analytics.send(&track_message("Sync Limited Redirect Loop"))
        })
        .await
        .unwrap();

        let (limited_count, _) = limited_server.finish().await;
        match limited_result {
            Err(AnalyticsError::SendRequestError(err)) => {
                assert!(err.is_redirect(), "expected redirect error, got {:?}", err);
            }
            other => panic!("expected SendRequestError(is_redirect), got {:?}", other),
        }
        assert_eq!(limited_count, 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_stalled_request_stops_at_elapsed_deadline() {
        // Fixture: stalled_request_exhausts_elapsed_budget (SDK-RUST-ASYNC-012)
        let server = FakeDataplane::start(vec![ServerStep::StallForever]).await;
        let url = server.url.clone();

        let start = Instant::now();
        let result = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                RetryConfig {
                    max_retries: 3,
                    max_elapsed_retry_time: Duration::from_millis(150),
                    base_delay: Duration::from_millis(10),
                    max_backoff_delay: Duration::from_millis(20),
                    jitter_ratio: 0.0,
                },
            );
            analytics.send(&track_message("Sync Stalled"))
        })
        .await
        .unwrap();
        let elapsed = start.elapsed();

        let (count, _) = server.finish().await;
        assert_eq!(count, 1);
        assert!(elapsed < Duration::from_secs(2));
        match result {
            Err(AnalyticsError::RetryExhausted {
                reason, attempts, ..
            }) => {
                assert_eq!(reason, RetryReason::ClientTimeout);
                assert_eq!(attempts, 1);
            }
            other => panic!("expected RetryExhausted(ClientTimeout), got {:?}", other),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_body_stalled_until_deadline_keeps_received_success() {
        // Fixture: body_read_failure_keeps_status_classification (SDK-RUST-ASYNC-012)
        let server = FakeDataplane::start(vec![ServerStep::StallBody {
            status: 200,
            reason: "OK",
        }])
        .await;
        let url = server.url.clone();

        let start = Instant::now();
        let result = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                RetryConfig {
                    max_retries: 3,
                    max_elapsed_retry_time: Duration::from_millis(150),
                    base_delay: Duration::from_millis(10),
                    max_backoff_delay: Duration::from_millis(20),
                    jitter_ratio: 0.0,
                },
            );
            analytics.send(&track_message("Sync Stalled Body"))
        })
        .await
        .unwrap();
        let elapsed = start.elapsed();

        let (count, _) = server.finish().await;
        assert!(
            result.is_ok(),
            "a received 200 must not become a timeout: {:?}",
            result
        );
        assert_eq!(count, 1);
        assert!(elapsed < Duration::from_secs(2), "elapsed {:?}", elapsed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_drains_multi_mib_response_body_in_chunks_and_bounds_slow_body_by_deadline() {
        let bytes_written = Arc::new(AtomicUsize::new(0));
        let total_bytes = 8 * 1024 * 1024;
        let server = FakeDataplane::start(vec![ServerStep::StreamBody {
            status: 200,
            reason: "OK",
            chunk_size: 64 * 1024,
            chunk_count: 128,
            chunk_delay: Duration::ZERO,
            bytes_written: Arc::clone(&bytes_written),
        }])
        .await;
        let url = server.url.clone();

        let result = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
            );
            analytics.send(&track_message("Large Sync Body"))
        })
        .await
        .unwrap();

        let (count, _) = server.finish().await;
        assert!(result.is_ok(), "expected success, got {:?}", result);
        assert_eq!(count, 1);
        assert_eq!(bytes_written.load(Ordering::SeqCst), total_bytes);

        let slow_bytes = Arc::new(AtomicUsize::new(0));
        let slow_server = FakeDataplane::start(vec![ServerStep::StreamBody {
            status: 200,
            reason: "OK",
            chunk_size: 4096,
            chunk_count: 25,
            chunk_delay: Duration::from_millis(40),
            bytes_written: Arc::clone(&slow_bytes),
        }])
        .await;
        let slow_url = slow_server.url.clone();

        let start = Instant::now();
        let slow_result = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                slow_url,
                RetryConfig {
                    max_retries: 3,
                    max_elapsed_retry_time: Duration::from_millis(150),
                    base_delay: Duration::from_millis(10),
                    max_backoff_delay: Duration::from_millis(20),
                    jitter_ratio: 0.0,
                },
            );
            analytics.send(&track_message("Slow Sync Chunked Body"))
        })
        .await
        .unwrap();
        let elapsed = start.elapsed();

        let (slow_count, _) = slow_server.finish().await;
        assert!(slow_result.is_ok(), "expected success, got {:?}", slow_result);
        assert_eq!(slow_count, 1);
        assert!(
            elapsed < Duration::from_millis(700),
            "chunked drain must stop near 150ms total deadline rather than 1000ms, elapsed {:?}",
            elapsed
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_retries_408_with_stable_message_id() {
        let server = FakeDataplane::start(vec![
            respond(408, "Request Timeout"),
            respond(200, "OK"),
        ])
        .await;
        let url = server.url.clone();

        let result = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
            );
            analytics.send(&track_message("408 Sync Replay"))
        })
        .await
        .unwrap();

        let (count, reqs) = server.finish().await;
        assert!(result.is_ok(), "expected 408 recovery, got {:?}", result);
        assert_eq!(count, 2);
        assert_eq!(reqs[1].header("rsa-retry-attempt"), Some("1"));
        assert_eq!(reqs[1].header("rsa-retry-reason"), Some("server-408"));
        let id0 = body_json(&reqs[0])["messageId"].as_str().unwrap().to_string();
        let id1 = body_json(&reqs[1])["messageId"].as_str().unwrap().to_string();
        assert!(!id0.is_empty());
        assert_eq!(id0, id1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sync_terminal_error_includes_status_text_and_bounded_server_reason() {
        let oversized = "y".repeat(70_000);
        let server = FakeDataplane::start(vec![
            ServerStep::RespondWithBody {
                status: 401,
                reason: "Unauthorized",
                body: r#"{"message":"Invalid Write Key"}"#.to_string(),
            },
            ServerStep::RespondWithBody {
                status: 400,
                reason: "Bad Request",
                body: oversized,
            },
        ])
        .await;
        let url = server.url.clone();

        let (err_401, err_400) = tokio::task::spawn_blocking(move || {
            let analytics = SyncRudderAnalytics::load_with_retry_config(
                "write-key".to_string(),
                url,
                fast_retry_config(3),
            );
            (
                analytics.send(&track_message("401 Sync Diag")).unwrap_err(),
                analytics.send(&track_message("400 Sync Diag")).unwrap_err(),
            )
        })
        .await
        .unwrap();

        match err_401 {
            AnalyticsError::InvalidRequest(msg) => {
                assert!(msg.contains("status code: 401"), "got {}", msg);
                assert!(msg.contains("status text: Unauthorized"), "got {}", msg);
                assert!(msg.contains("reason: invalid-write-key"), "got {}", msg);
                assert!(msg.contains("server message: Invalid Write Key"), "got {}", msg);
            }
            other => panic!("expected InvalidRequest, got {:?}", other),
        }

        match err_400 {
            AnalyticsError::InvalidRequest(msg) => {
                assert!(msg.contains("status code: 400"), "got {}", msg);
                assert!(msg.contains("status text: Bad Request"), "got {}", msg);
                assert!(msg.len() < 66_000, "diagnostic message must cap body at 65536 bytes, got {}", msg.len());
            }
            other => panic!("expected InvalidRequest, got {:?}", other),
        }

        let (count, _) = server.finish().await;
        assert_eq!(count, 2);
    }
}
