use crate::{
    AccountStatus, CancellationToken, Error, ErrorCode, FetchRequest, FetchResponse, Recovery,
    SearchRequest, SearchResponse, config, ledger::Ledger, operation::Operation, pool::Pool,
};
use crate::{Providers, providers::ProviderId};
use std::{path::PathBuf, sync::Arc};

/// A reusable search client. Clones share the HTTP client, keys and ledger.
///
/// Call async methods on a Tokio runtime with IO and timers enabled. Building
/// a client and reading local status perform synchronous filesystem work.
#[derive(Clone)]
pub struct StillSeek {
    pool: Arc<Pool>,
    timeout_secs: u64,
    cancel: CancellationToken,
}

/// Constructs a [`StillSeek`] client from trusted account configuration.
#[must_use]
pub struct Builder {
    config: PathBuf,
    order: Option<Vec<ProviderId>>,
    ledger: Option<PathBuf>,
    timeout_secs: u64,
}

impl Builder {
    /// Read accounts from this TOML file. Only use trusted files: `key_cmd`
    /// runs a shell command and `base_url` can redirect credentials.
    pub fn config(mut self, path: impl Into<PathBuf>) -> Self {
        self.config = path.into();
        self
    }

    /// Restrict the pool to these providers, in the order written.
    ///
    /// Each selector uses all its enabled accounts from the same TOML file.
    /// Within a stage, lower tiers then higher remaining local quotas win.
    /// Providers without usable accounts are skipped. Duplicate selectors are
    /// rejected at build time. An explicit chain never falls back to direct HTTP.
    /// Without a chain, accounts compete across providers as in the CLI.
    pub fn providers(mut self, providers: impl Providers) -> Self {
        let mut order = Vec::new();
        providers.append(&mut order);
        self.order = Some(order);
        self
    }

    /// Persist usage and restrictions in this SQLite file. Use the same
    /// account labels and quotas in every client sharing a file.
    pub fn ledger(mut self, path: impl Into<PathBuf>) -> Self {
        self.ledger = Some(path.into());
        self
    }

    /// Use an isolated ledger that disappears when the last clone is dropped.
    pub fn in_memory(mut self) -> Self {
        self.ledger = None;
        self
    }

    /// Set a fresh deadline per search, fetch or refresh, including fallback.
    /// Defaults to 90 seconds. Values outside 1–600 fail at build time.
    pub fn timeout_secs(mut self, seconds: u64) -> Self {
        self.timeout_secs = seconds;
        self
    }

    /// Load configuration and open the ledger without contacting providers.
    pub fn build(self) -> Result<StillSeek, Error> {
        if !(1..=600).contains(&self.timeout_secs) {
            return Err(Error::new(
                ErrorCode::InvalidInput,
                "timeout must be 1–600 seconds",
            ));
        }
        // TOML parser source excerpts can contain keys.
        let mut accounts = config::load(&self.config)
            .map_err(|e| Error::new(ErrorCode::ConfigError, e.to_string()))?;
        if let Some(order) = &self.order {
            for (i, provider) in order.iter().enumerate() {
                if order[..i].contains(provider) {
                    return Err(Error::new(
                        ErrorCode::InvalidInput,
                        format!("duplicate provider: {}", provider.name()),
                    ));
                }
            }
            accounts.retain_mut(|account| {
                let Some(rank) = order.iter().position(|p| *p == account.provider) else {
                    return false;
                };
                account.stage = rank;
                true
            });
        }
        let ledger = match self.ledger {
            Some(path) => Ledger::open(&path).map_err(|_| {
                Error::database("open", format!("cannot open ledger {}", path.display()))
            })?,
            None => Ledger::in_memory()
                .map_err(|_| Error::database("open", "cannot create in-memory ledger"))?,
        };
        Ok(StillSeek {
            pool: Arc::new(Pool::new(accounts, ledger, self.order.is_none())?),
            timeout_secs: self.timeout_secs,
            cancel: CancellationToken::new(),
        })
    }
}

impl StillSeek {
    /// Use the CLI defaults, including `STILLSEEK_CONFIG` and `STILLSEEK_DB`.
    pub fn builder() -> Builder {
        Builder {
            config: config::default_config_path(),
            order: None,
            ledger: Some(config::default_db_path()),
            timeout_secs: 90,
        }
    }

    /// Return a clone whose network operations observe this token. The
    /// original client is unaffected. Cancel and await the request so its
    /// active reservation can be settled before inspecting status.
    #[must_use]
    pub fn with_cancellation(&self, cancel: CancellationToken) -> Self {
        Self {
            cancel,
            ..self.clone()
        }
    }

    fn operation(&self) -> Operation {
        Operation::new(self.timeout_secs, self.cancel.clone())
    }

    /// Search with a query string or a [`SearchRequest`]. Returns the first
    /// usable results and the route taken, not a merge across providers.
    pub async fn search(&self, request: impl Into<SearchRequest>) -> Result<SearchResponse, Error> {
        self.pool.search(&request.into(), &self.operation()).await
    }

    /// Extract a public HTTP(S) page. This may send the URL to several
    /// services. Direct HTTP is only tried when neither [`Builder::providers`]
    /// nor [`FetchRequest::provider`] restricts the request.
    /// Treat all returned content as untrusted.
    pub async fn fetch(&self, request: impl Into<FetchRequest>) -> Result<FetchResponse, Error> {
        self.pool.fetch(&request.into(), &self.operation()).await
    }

    /// Inspect local usage without loading credentials or contacting providers.
    pub fn status(&self) -> Result<Vec<AccountStatus>, Error> {
        self.pool.status()
    }

    /// Request balance snapshots from supported providers. The observations
    /// are optional and never replace local usage.
    pub async fn refresh_status(&self) -> Result<Vec<AccountStatus>, Error> {
        self.pool.refresh_status(&self.operation()).await
    }

    /// After a top-up, clear remembered exhaustion for a provider or
    /// `provider:label`. Does not reset local usage, rate limits or rejected keys.
    pub async fn forget_failure(&self, target: &str) -> Result<Recovery, Error> {
        self.pool.forget_failure(target).await
    }
}
