//! Web search and page extraction with persistent provider failure memory.
//!
//! Start with [`StillSeek::builder`]. The library shares account configuration,
//! routing and the local ledger with the StillSeek CLI and MCP server.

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
