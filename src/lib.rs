//! RudderStack Rust SDK.
//!
//! By default, [`RudderAnalytics`] is asynchronous and expects a Tokio-compatible runtime:
//!
//! ```no_run
//! use rudderanalytics::message::{Message, Track};
//! use rudderanalytics::RudderAnalytics;
//!
//! # async fn example() -> Result<(), rudderanalytics::errors::Error> {
//! let analytics = RudderAnalytics::load(
//!     "YOUR_WRITE_KEY".to_string(),
//!     "https://YOUR_DATA_PLANE_URL".to_string(),
//! );
//! analytics
//!     .send(&Message::Track(Track {
//!         user_id: Some("user-1".to_string()),
//!         event: "Order Completed".to_string(),
//!         ..Default::default()
//!     }))
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Migration compile-fail checks
//!
//! Legacy `rudderanalytics::client::RudderAnalytics` path is removed:
//!
//! ```compile_fail
//! use rudderanalytics::client::RudderAnalytics;
//! let _ = RudderAnalytics::load("wk".to_string(), "https://dp.example.com".to_string());
//! ```
//!
//! No `AsyncRudderAnalytics` alias is exposed:
//!
//! ```compile_fail
//! use rudderanalytics::AsyncRudderAnalytics;
//! let _ = AsyncRudderAnalytics::load("wk".to_string(), "https://dp.example.com".to_string());
//! ```
//!
//! Default `RudderAnalytics::send` is async and cannot be used without `.await`:
//!
//! ```compile_fail
//! use rudderanalytics::message::{Message, Track};
//! use rudderanalytics::RudderAnalytics;
//!
//! fn sync_caller() -> Result<(), rudderanalytics::errors::Error> {
//!     let analytics = RudderAnalytics::load("wk".to_string(), "https://dp.example.com".to_string());
//!     analytics.send(&Message::Track(Track {
//!         user_id: Some("user-1".to_string()),
//!         event: "Test".to_string(),
//!         ..Default::default()
//!     }))?;
//!     Ok(())
//! }
//! ```
//!
//! `RetryConfig` cannot disable mandatory retries via an `enabled` field:
//!
//! ```compile_fail
//! use rudderanalytics::retry::RetryConfig;
//! let _ = RetryConfig { enabled: false, ..Default::default() };
//! ```

// public modules
pub mod errors;
pub mod message;
pub mod retry;

// private modules
mod client;
mod ruddermessage;
mod utils;

// crate-root client exports
pub use crate::client::RudderAnalytics;

#[cfg(feature = "sync")]
pub use crate::client::SyncRudderAnalytics;

/// Compile-fail guard proving `SyncRudderAnalytics` is gated behind the opt-in `sync` feature.
///
/// ```compile_fail
/// use rudderanalytics::SyncRudderAnalytics;
/// let _ = SyncRudderAnalytics::load("wk".to_string(), "https://dp.example.com".to_string());
/// ```
#[cfg(not(feature = "sync"))]
#[doc(hidden)]
pub mod __sync_feature_gate_check {}
