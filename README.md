<p align="center">
  <a href="https://rudderstack.com/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://cdn.rudderlabs.com/brand/logo_watermark_dark.png">
      <img alt="RudderStack" width="512" src="https://cdn.rudderlabs.com/brand/logo_watermark_light.png">
    </picture>
  </a>
</p>
<h1 align="center"></h1>
<p align="center"><b>Customer Data Platform for Developers</b></p>
<br/>

# About RudderStack

[**RudderStack**](https://rudderstack.com/) is a customer data platform for developers. Our tooling makes it easy to deploy pipelines that collect customer data from every app, website and SaaS platform, then activate it in your warehouse and business tools.

# RudderStack Rust SDK

| The RudderStack Rust SDK is an analytics client to track events from your Rust application. Once enabled, the event requests hit the RudderStack servers. RudderStack then transforms and routes these events to your specified destination platforms. |
| :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |

> Questions? Start a conversation on our [**Slack channel**][slack].

> For detailed documentation on the RudderStack Rust SDK, click [**here**](https://docs.rudderstack.com/stream-sources/rudderstack-sdk-integration-guides/rudderstack-rust-sdk).

## Requirements

- **Rust:** 1.85 or newer (`rust-version = "1.85"`). On Rust 1.85 to 1.87, applications that use `edition = "2021"` (or older) must set `resolver = "3"` in `[package]` (or in `[workspace]` for a Cargo workspace) so Cargo selects MSRV-compatible transitive dependencies (`edition = "2024"` enables resolver 3 by default). If you generate `Cargo.lock` with a newer Rust toolchain while supporting Rust 1.85, set `rust-version = "1.85"` in `[package]` on each consuming package. In a Cargo workspace, `[workspace.package]` only defines values for inheritance, so each consuming member must also set `rust-version.workspace = true` (or `rust-version = "1.85"`) in its own `[package]` section.
- **Async runtime:** The default `RudderAnalytics` client uses `reqwest::Client` and Tokio timers and runs inside a Tokio-compatible runtime.
- **TLS features:** `default-tls` (default, `native-tls`) or `rustls-tls` (`rustls`).

## Getting Started with Rust SDK

Include `rudderanalytics` as a dependency in your Rust application `Cargo.toml` file:

```toml
[dependencies]
rudderanalytics = "<latest_version>"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

### Default Async Client

```rust
use rudderanalytics::message::{Message, Track};
use rudderanalytics::RudderAnalytics;
use serde_json::json;

#[tokio::main]
async fn main() {
    let rudder_analytics = RudderAnalytics::load(
        "YOUR_WRITE_KEY".to_string(),
        "https://YOUR_DATA_PLANE_URL".to_string(),
    );

    rudder_analytics
        .send(&Message::Track(Track {
            user_id: Some("sample_user_id".to_string()),
            event: "Test Event".to_owned(),
            properties: Some(json!({
                "some property": "some value",
                "some other property": "some other value",
            })),
            ..Default::default()
        }))
        .await
        .expect("Failed to send data to RudderStack");
}
```

### Opt-In Synchronous Client

If your application requires blocking delivery, enable the `sync` Cargo feature and use `SyncRudderAnalytics`:

```toml
[dependencies]
rudderanalytics = { version = "<latest_version>", features = ["sync"] }
```

```rust
use rudderanalytics::message::{Message, Track};
use rudderanalytics::SyncRudderAnalytics;

let rudder_analytics = SyncRudderAnalytics::load(
    "YOUR_WRITE_KEY".to_string(),
    "https://YOUR_DATA_PLANE_URL".to_string(),
);

rudder_analytics
    .send(&Message::Track(Track {
        user_id: Some("sample_user_id".to_string()),
        event: "Test Event".to_owned(),
        ..Default::default()
    }))
    .expect("Failed to send data to RudderStack");
```

## Retry Behavior

Retries are mandatory for retryable delivery failures (HTTP 429, unclassified 4xx, 5xx, transport errors, and timeouts). Known terminal client errors (`400`, `401`, `403`, `404`, `413`, `415`, `422`) are never retried.

Ratified defaults for both clients:

- `max_retries`: `3` (up to 4 total attempts; clamped to `1..=10`)
- `max_elapsed_retry_time`: `30s` monotonic budget across requests, response-body reads, and waits (clamped to `100ms..=300s`)
- `base_delay`: `100ms` (clamped to `10ms..=30s`)
- `max_backoff_delay`: `30s` (clamped to `base_delay..=300s`)
- `jitter_ratio`: `0.2` positive jitter (clamped to `0.0..=1.0`)
- Sync blocking cap: `5s` maximum wait per retry (`SyncRudderAnalytics` returns `Error::RetryableLater` with the full parsed `Retry-After` duration when a single wait exceeds 5 seconds)

Every outgoing event receives a stable `messageId` before the first attempt and preserves it across retries. Retry attempts emit `Rsa-Retry-Attempt`, `Rsa-Since-Last-Attempt`, `Rsa-Since-First-Attempt`, and `Rsa-Retry-Reason` headers (omitted on the first attempt).

If you resend an event after `Error::RetryableLater` or `Error::RetryExhausted`, set `message_id` on the message first. A non-empty `message_id` is sent unchanged, so the resend carries the same `messageId` as the earlier attempts and is not a new event. Without it, each `send` generates a new `messageId`:

```rust
use rudderanalytics::message::{Message, Track};

let message = Message::Track(Track {
    message_id: Some("order-1234-completed".to_string()),
    user_id: Some("user-1".to_string()),
    event: "Order Completed".to_string(),
    ..Default::default()
});
```

Customize bounded retry options with `load_with_retry_config`:

```rust
use rudderanalytics::retry::RetryConfig;
use rudderanalytics::RudderAnalytics;
use std::time::Duration;

let retry_config = RetryConfig {
    max_retries: 2,
    max_elapsed_retry_time: Duration::from_secs(15),
    max_backoff_delay: Duration::from_secs(5),
    ..Default::default()
};

let rudder_analytics = RudderAnalytics::load_with_retry_config(
    "YOUR_WRITE_KEY".to_string(),
    "https://YOUR_DATA_PLANE_URL".to_string(),
    retry_config,
);
```

## Custom HTTP Transport

Both clients build their own reqwest client by default. If you need a private CA certificate, a proxy, or other transport settings, pass a reqwest client builder instead:

```rust
use rudderanalytics::retry::RetryConfig;
use rudderanalytics::RudderAnalytics;

let builder = reqwest::Client::builder()
    .proxy(reqwest::Proxy::https("http://proxy.internal:3128")?);

let rudder_analytics = RudderAnalytics::load_with_http_client_builder(
    "YOUR_WRITE_KEY".to_string(),
    "https://YOUR_DATA_PLANE_URL".to_string(),
    RetryConfig::default(),
    builder,
)?;
```

With the `sync` feature, `SyncRudderAnalytics::load_with_http_client_builder` takes a `reqwest::blocking::ClientBuilder`.

You own the transport settings on the builder: TLS backend and certificates, proxy, connection pool, connect timeout, redirects, and default headers. The SDK keeps sole control of retries. It disables reqwest's built-in retries before it builds the client, so `RetryConfig` controls every retry, and each request still has a timeout equal to the remaining delivery deadline.

## Migrating from v2 to v3

| v2 API | v3 API |
| --- | --- |
| `use rudderanalytics::client::RudderAnalytics;` | Removed; import `rudderanalytics::RudderAnalytics` (async) or `rudderanalytics::SyncRudderAnalytics` (`sync` feature) |
| Blocking `analytics.send(&msg)?` | Async `analytics.send(&msg).await?` (or `SyncRudderAnalytics::send(&msg)?` with `features = ["sync"]`) |
| `RetryConfig { enabled: false, .. }` / `RetryConfig::disabled()` | Removed; retries are mandatory and `RetryConfig` values are clamped to SDK-owned bounds |
| `reqwest` 0.11 | `reqwest` 0.13 (MSRV Rust 1.85+; `default-tls` uses `native-tls`, `rustls-tls` uses `rustls`; on Rust 1.85 to 1.87, `edition = "2021"` applications must set `resolver = "3"`, and when generating `Cargo.lock` with a newer toolchain, each consuming package must set `rust-version = "1.85"` or inherit `[workspace.package]` via `rust-version.workspace = true`) |
| Generic `InvalidRequest` on retry exhaustion | Matchable `Error::RetryExhausted` and (sync) `Error::RetryableLater` preserving full `Retry-After` |
| Public `client` field for a custom `reqwest` client | `load_with_http_client_builder` with a `reqwest::ClientBuilder` (or `reqwest::blocking::ClientBuilder` for `SyncRudderAnalytics`); the SDK disables reqwest's own retries |
| Message structs without a `messageId` field | `Identify`, `Track`, `Page`, `Screen`, `Group`, and `Alias` have an optional `message_id`; struct literals without `..Default::default()` must add `message_id: None` |

## Testing

Run the default async test suite:

```bash
cargo test --locked
```

Run the full feature matrix matching CI:

```bash
cargo test --locked --no-default-features --features "default-tls"
cargo test --locked --no-default-features --features "rustls-tls"
cargo test --locked --no-default-features --features "default-tls,sync"
cargo test --locked --no-default-features --features "rustls-tls,sync"
cargo test --locked --no-default-features --features "default-tls,cli"
cargo test --locked --no-default-features --features "rustls-tls,cli"
```

## Contribute

We would love to see you contribute to RudderStack. Get more information on how to contribute [**here**](CONTRIBUTING.md).

## Contact Us

For more information on any of the sections covered in this readme, you can [**contact us**](mailto:%20docs@rudderstack.com) or start a conversation on our [**Slack**](https://resources.rudderstack.com/join-rudderstack-slack) channel.

## Follow Us

- [**RudderStack blog**][rudderstack-blog]
- [**Slack**][slack]
- [**Twitter**][twitter]
- [**LinkedIn**][linkedin]
- [**dev.to**][devto]
- [**Medium**][medium]
- [**YouTube**][youtube]
- [**HackerNews**][hackernews]
- [**Product Hunt**][producthunt]

<!----variables---->

[slack]: https://rudderstack.com/join-rudderstack-slack-community
[twitter]: https://twitter.com/rudderstack
[linkedin]: https://www.linkedin.com/company/rudderlabs/
[devto]: https://dev.to/rudderstack
[medium]: https://rudderstack.medium.com/
[youtube]: https://www.youtube.com/channel/UCgV-B77bV_-LOmKYHw8jvBw
[rudderstack-blog]: https://rudderstack.com/blog/
[hackernews]: https://news.ycombinator.com/item?id=21081756
[producthunt]: https://www.producthunt.com/posts/rudderstack
