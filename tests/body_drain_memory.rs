use rudderanalytics::message::{Message, Track};
use rudderanalytics::RudderAnalytics;
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

struct PeakTrackingAllocator;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);

impl PeakTrackingAllocator {
    #[inline]
    fn record_alloc(size: usize) {
        let prev = LIVE_BYTES.fetch_add(size, Ordering::Relaxed);
        let current = prev.saturating_add(size);
        PEAK_LIVE_BYTES.fetch_max(current, Ordering::Relaxed);
    }

    #[inline]
    fn record_dealloc(size: usize) {
        let _ = LIVE_BYTES.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
            Some(cur.saturating_sub(size))
        });
    }
}

unsafe impl GlobalAlloc for PeakTrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            Self::record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            Self::record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        Self::record_dealloc(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            if new_size >= layout.size() {
                Self::record_alloc(new_size - layout.size());
            } else {
                Self::record_dealloc(layout.size() - new_size);
            }
        }
        new_ptr
    }
}

#[global_allocator]
static ALLOCATOR: PeakTrackingAllocator = PeakTrackingAllocator;

static TEST_MUTEX: Mutex<()> = Mutex::new(());

const CHUNK_SIZE: usize = 16 * 1024;
const CHUNK_COUNT: usize = 512;
const RESPONSE_BODY_BYTES: usize = CHUNK_SIZE * CHUNK_COUNT; // 8 MiB
const MAX_ALLOWED_PEAK_GROWTH_BYTES: usize = 2 * 1024 * 1024; // 2 MiB ceiling for an 8 MiB body

static STATIC_CHUNK: [u8; CHUNK_SIZE] = [b'x'; CHUNK_SIZE];

fn reset_peak_baseline() -> usize {
    let baseline = LIVE_BYTES.load(Ordering::SeqCst);
    PEAK_LIVE_BYTES.store(baseline, Ordering::SeqCst);
    baseline
}

fn peak_growth_since(baseline: usize) -> usize {
    PEAK_LIVE_BYTES
        .load(Ordering::SeqCst)
        .saturating_sub(baseline)
}

fn drain_http_request_on_stack(stream: &mut TcpStream) {
    let mut scratch = [0u8; 4096];
    let mut header_buf = [0u8; 4096];
    let mut header_filled = 0usize;
    let mut expected_total = None;
    let mut total_read = 0usize;

    loop {
        match stream.read(&mut scratch) {
            Ok(0) => break,
            Ok(n) => {
                total_read += n;
                if expected_total.is_none() && header_filled < header_buf.len() {
                    let copy_len = n.min(header_buf.len() - header_filled);
                    header_buf[header_filled..header_filled + copy_len]
                        .copy_from_slice(&scratch[..copy_len]);
                    header_filled += copy_len;
                    if let Some(pos) = header_buf[..header_filled]
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                    {
                        let content_len = parse_content_length_ascii(&header_buf[..pos]);
                        expected_total = Some(pos + 4 + content_len);
                    }
                }
                if let Some(target) = expected_total {
                    if total_read >= target {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
}

fn parse_content_length_ascii(headers: &[u8]) -> usize {
    for line in headers.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(colon) = line.iter().position(|&b| b == b':') {
            if line[..colon].eq_ignore_ascii_case(b"content-length") {
                let mut val = &line[colon + 1..];
                while let Some((&first, rest)) = val.split_first() {
                    if first == b' ' || first == b'\t' {
                        val = rest;
                    } else {
                        break;
                    }
                }
                let mut parsed = 0usize;
                for &b in val {
                    if b.is_ascii_digit() {
                        parsed = parsed.saturating_mul(10).saturating_add((b - b'0') as usize);
                    } else {
                        break;
                    }
                }
                return parsed;
            }
        }
    }
    0
}

/// Spawn a two-request server (1 warmup empty 200, then 1 streamed 8 MiB 200)
/// that performs zero heap allocations while serving requests.
fn start_zero_alloc_two_step_server(
    bytes_streamed: Arc<AtomicUsize>,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let url = format!("http://{}", listener.local_addr().expect("local addr"));
    let large_header = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        RESPONSE_BODY_BYTES
    )
    .into_bytes();

    let handle = thread::spawn(move || {
        // Step 1: warmup request with an empty response body.
        if let Ok((mut stream, _)) = listener.accept() {
            drain_http_request_on_stack(&mut stream);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.flush();
        }

        // Step 2: measured request with an 8 MiB streamed response body.
        if let Ok((mut stream, _)) = listener.accept() {
            drain_http_request_on_stack(&mut stream);
            if stream.write_all(&large_header).is_err() {
                return;
            }
            for _ in 0..CHUNK_COUNT {
                if stream.write_all(&STATIC_CHUNK).is_err() {
                    return;
                }
                bytes_streamed.fetch_add(CHUNK_SIZE, Ordering::SeqCst);
            }
            let _ = stream.flush();
        }
    });

    (url, handle)
}

fn sample_track_message() -> Message {
    Message::Track(Track {
        user_id: Some("user-1".to_string()),
        event: "Body Memory Check".to_string(),
        ..Default::default()
    })
}

#[test]
fn async_client_drains_8_mib_response_without_buffering_whole_body() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let bytes_streamed = Arc::new(AtomicUsize::new(0));
    let (url, server_handle) = start_zero_alloc_two_step_server(Arc::clone(&bytes_streamed));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime");

    let analytics = RudderAnalytics::load("write-key".to_string(), url);
    let msg = sample_track_message();

    // Warm up lazy runtime, HTTP client, and thread-local state before sampling baseline.
    rt.block_on(analytics.send(&msg))
        .expect("warmup send must succeed");

    let baseline = reset_peak_baseline();
    rt.block_on(analytics.send(&msg))
        .expect("measured 8 MiB send must succeed");
    let peak_growth = peak_growth_since(baseline);
    println!("async 8 MiB response peak live heap growth: {} bytes", peak_growth);

    server_handle.join().expect("server thread must finish");
    assert_eq!(bytes_streamed.load(Ordering::SeqCst), RESPONSE_BODY_BYTES);
    assert!(
        peak_growth < MAX_ALLOWED_PEAK_GROWTH_BYTES,
        "expected async chunked drain peak heap growth < {} bytes for {} byte body, got {} bytes",
        MAX_ALLOWED_PEAK_GROWTH_BYTES,
        RESPONSE_BODY_BYTES,
        peak_growth
    );
}

#[cfg(feature = "sync")]
#[test]
fn sync_client_drains_8_mib_response_without_buffering_whole_body() {
    let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let bytes_streamed = Arc::new(AtomicUsize::new(0));
    let (url, server_handle) = start_zero_alloc_two_step_server(Arc::clone(&bytes_streamed));

    let analytics = rudderanalytics::SyncRudderAnalytics::load("write-key".to_string(), url);
    let msg = sample_track_message();

    // Warm up blocking reqwest runtime thread and client state before sampling baseline.
    analytics.send(&msg).expect("warmup send must succeed");

    let baseline = reset_peak_baseline();
    analytics
        .send(&msg)
        .expect("measured 8 MiB sync send must succeed");
    let peak_growth = peak_growth_since(baseline);
    println!("sync 8 MiB response peak live heap growth: {} bytes", peak_growth);

    server_handle.join().expect("server thread must finish");
    assert_eq!(bytes_streamed.load(Ordering::SeqCst), RESPONSE_BODY_BYTES);
    assert!(
        peak_growth < MAX_ALLOWED_PEAK_GROWTH_BYTES,
        "expected sync chunked drain peak heap growth < {} bytes for {} byte body, got {} bytes",
        MAX_ALLOWED_PEAK_GROWTH_BYTES,
        RESPONSE_BODY_BYTES,
        peak_growth
    );
}
