//! Both transports decode into these types before the pool validates a request.

#[derive(Debug, Default, clap::Args, serde::Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// What to search for.
    pub query: String,
    /// Results to return, clamped to 1–10. Default 5.
    #[arg(short = 'n', long = "max")]
    pub max_results: Option<usize>,
    /// Keep only results from these domains (including subdomains).
    #[arg(long = "include")]
    pub include_domains: Option<Vec<String>>,
    /// Drop results from these domains (including subdomains).
    #[arg(long = "exclude")]
    pub exclude_domains: Option<Vec<String>>,
    /// Use only this provider, e.g. "exa". Omit to allow fallback.
    #[arg(long)]
    pub provider: Option<String>,
}

#[derive(Debug, clap::Args, serde::Deserialize, schemars::JsonSchema)]
pub struct FetchArgs {
    /// Public HTTP(S) URL to read.
    pub url: String,
    /// Page text length in characters, clamped to 500–200000. Default 40000.
    #[arg(long)]
    pub max_chars: Option<usize>,
    /// Restrict extraction to this provider. Never fall back to direct HTTP.
    #[arg(long)]
    pub provider: Option<String>,
}
