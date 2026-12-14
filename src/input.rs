//! Both transports decode into these types before the pool validates a request.

/// Search options. Convert a query string directly or override the defaults.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::Args, schemars::JsonSchema))]
pub struct SearchArgs {
    /// What to search for.
    pub query: String,
    /// Results to return, clamped to 1–10. Default 5.
    #[cfg_attr(feature = "cli", arg(short = 'n', long = "max"))]
    pub max_results: Option<usize>,
    /// Keep only results from these domains (including subdomains).
    #[cfg_attr(feature = "cli", arg(long = "include"))]
    pub include_domains: Option<Vec<String>>,
    /// Drop results from these domains (including subdomains).
    #[cfg_attr(feature = "cli", arg(long = "exclude"))]
    pub exclude_domains: Option<Vec<String>>,
    /// Use only this provider, e.g. "exa". Omit to allow fallback.
    #[cfg_attr(feature = "cli", arg(long))]
    pub provider: Option<String>,
}

impl<T: Into<String>> From<T> for SearchArgs {
    fn from(query: T) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }
}

/// Page extraction options. Convert a URL string directly or override the defaults.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::Args, schemars::JsonSchema))]
pub struct FetchArgs {
    /// Public HTTP(S) URL to read.
    pub url: String,
    /// Page text length in characters, clamped to 500–200000. Default 40000.
    #[cfg_attr(feature = "cli", arg(long))]
    pub max_chars: Option<usize>,
    /// Restrict extraction to this provider. Never fall back to direct HTTP.
    #[cfg_attr(feature = "cli", arg(long))]
    pub provider: Option<String>,
}

impl<T: Into<String>> From<T> for FetchArgs {
    fn from(url: T) -> Self {
        Self {
            url: url.into(),
            ..Self::default()
        }
    }
}
