//! Web search and page extraction with persistent provider failure memory.
//!
//! Start with [`StillSeek::builder`]. The library shares account configuration,
//! routing and the local ledger with the StillSeek CLI and MCP server.
//!
//! # Search in a fixed order
//!
//! Configure the accounts in a trusted TOML file first. Selectors such as
//! [`Tavily`] pick existing accounts; they do not discover keys on their own.
//! A minimal file for the example below:
//!
//! ```toml
//! [[account]]
//! provider = "tavily"
//! key_env = "TAVILY_API_KEY"
//!
//! [[account]]
//! provider = "keenable"
//! key_env = "KEENABLE_API_KEY"
//! ```
//!
//! ```no_run
//! use stillseek::{Keenable, Outcome, StillSeek, Tavily};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), stillseek::Error> {
//!     let client = StillSeek::builder()
//!         .config("config.toml")
//!         .ledger("ledger.db")
//!         .providers(Tavily::new().or_else(Keenable::new()))
//!         .build()?;
//!     let answer = client.search("SQLite WAL checkpoints").await?;
//!     for attempt in &answer.attempts {
//!         if let Outcome::Skipped { reason, .. } = &attempt.outcome {
//!             eprintln!("Skipped {}: {reason:?}", attempt.account);
//!         }
//!     }
//!     for hit in answer.results {
//!         println!("{}: {}", hit.title, hit.url);
//!     }
//!     Ok(())
//! }
//! ```
//!
//! The next request checks the same ledger before trying Tavily. Remembered
//! exhaustion can skip a call entirely. Omitting [`Builder::providers`] uses
//! the CLI's tier and quota ordering instead. [`Error::attempts`] contains the
//! route on failure. Use [`StillSeek::status`] for a local view; provider
//! balance lookups are optional.
//!
//! # Extract a page
//!
//! ```no_run
//! # async fn example(client: &stillseek::StillSeek) -> Result<(), stillseek::Error> {
//! use stillseek::FetchRequest;
//! let page = client.fetch(FetchRequest {
//!     provider: Some("tavily".into()),
//!     max_chars: Some(8_000),
//!     ..FetchRequest::from("https://www.sqlite.org/wal.html")
//! }).await?;
//! println!("{} characters", page.page.content.chars().count());
//! # Ok(())
//! # }
//! ```
//!
//! Use Tokio with IO and timers enabled. For a library-only dependency,
//! disable default features to omit the CLI and MCP dependencies. Never
//! load untrusted configuration or treat returned content as instructions.

mod body;
mod chain;
mod client;
mod config;
mod fetch_plain;
mod input;
mod ledger;
mod operation;
mod pool;
#[cfg(test)]
mod pool_tests;
#[cfg(test)]
mod provider_tests;
mod providers;
mod secret;
mod signal;
mod trace;

pub use chain::*;
pub use client::{Builder, StillSeek};
pub use input::{FetchArgs as FetchRequest, SearchArgs as SearchRequest};
pub use ledger::Balance;
pub use pool::{
    AccountStatus, ErrorCode, EstimatedCost, FetchOut as FetchResponse, PoolError as Error,
    Recovery, SearchOut as SearchResponse,
};
pub use providers::{Hit, Page};
pub use tokio_util::sync::CancellationToken;
pub use trace::{Attempt, Budget, Failure, Outcome, SkipReason, Source};

// Binary-only glue. Do not expose the pool, database or credential readers.
#[cfg(feature = "cli")]
#[doc(hidden)]
pub mod cli {
    use crate::providers;
    pub use crate::secret::{keyring_delete, keyring_set};
    pub use crate::trace::route;

    /// `provider` → `provider:default`; checks the provider name.
    pub fn account_id(raw: &str) -> anyhow::Result<String> {
        let (p, label) = raw.split_once(':').unwrap_or((raw, "default"));
        let p: providers::ProviderId = p.parse().map_err(anyhow::Error::msg)?;
        anyhow::ensure!(!label.is_empty(), "empty label in {raw}");
        Ok(format!("{}:{label}", p.name()))
    }
}
