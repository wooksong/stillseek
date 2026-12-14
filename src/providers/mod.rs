//! One module per provider. Each exposes `search`, optionally `fetch`, and may
//! override `classify` when the provider signals quota in its own way.

use crate::signal::{CallErr, Signal, default_classify};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde::Serialize;
use serde_json::Value;

pub mod balance;
mod brave;
mod exa;
mod firecrawl;
mod jina;
mod kagi;
mod keenable;
mod linkup;
mod parallel;
mod searxng;
mod serpapi;
mod serper;
mod tavily;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Keenable,
    Tavily,
    Exa,
    Brave,
    Serper,
    Serpapi,
    Linkup,
    Jina,
    Firecrawl,
    Parallel,
    Searxng,
    Kagi,
}

pub const ALL: [ProviderId; 12] = [
    ProviderId::Keenable,
    ProviderId::Tavily,
    ProviderId::Exa,
    ProviderId::Brave,
    ProviderId::Serper,
    ProviderId::Serpapi,
    ProviderId::Linkup,
    ProviderId::Jina,
    ProviderId::Firecrawl,
    ProviderId::Parallel,
    ProviderId::Searxng,
    ProviderId::Kagi,
];

impl std::str::FromStr for ProviderId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        ALL.into_iter()
            .find(|p| p.name() == s.to_ascii_lowercase())
            .ok_or_else(|| format!("unknown provider {s}"))
    }
}

impl ProviderId {
    pub fn name(self) -> &'static str {
        match self {
            Self::Keenable => "keenable",
            Self::Tavily => "tavily",
            Self::Exa => "exa",
            Self::Brave => "brave",
            Self::Serper => "serper",
            Self::Serpapi => "serpapi",
            Self::Linkup => "linkup",
            Self::Jina => "jina",
            Self::Firecrawl => "firecrawl",
            Self::Parallel => "parallel",
            Self::Searxng => "searxng",
            Self::Kagi => "kagi",
        }
    }

    pub fn needs_key(self) -> bool {
        self != Self::Searxng
    }

    pub fn default_tier(self) -> u8 {
        match self {
            Self::Keenable => 1,
            Self::Tavily | Self::Exa | Self::Firecrawl | Self::Serpapi => 2,
            Self::Brave | Self::Parallel => 3,
            Self::Serper | Self::Linkup | Self::Jina => 4,
            Self::Kagi => 5,
            Self::Searxng => 9,
        }
    }

    pub fn can_fetch(self) -> bool {
        matches!(
            self,
            Self::Keenable | Self::Tavily | Self::Exa | Self::Jina | Self::Firecrawl
        )
    }

    /// Quota units one search spends. Most providers count one request as one;
    /// Firecrawl bills 2 credits per 10 results.
    pub fn search_cost(self) -> u64 {
        if self == Self::Firecrawl { 2 } else { 1 }
    }

    pub async fn search(self, c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
        match self {
            Self::Keenable => keenable::search(c, r).await,
            Self::Tavily => tavily::search(c, r).await,
            Self::Exa => exa::search(c, r).await,
            Self::Brave => brave::search(c, r).await,
            Self::Serper => serper::search(c, r).await,
            Self::Serpapi => serpapi::search(c, r).await,
            Self::Linkup => linkup::search(c, r).await,
            Self::Jina => jina::search(c, r).await,
            Self::Firecrawl => firecrawl::search(c, r).await,
            Self::Parallel => parallel::search(c, r).await,
            Self::Searxng => searxng::search(c, r).await,
            Self::Kagi => kagi::search(c, r).await,
        }
    }

    pub async fn fetch(self, c: &Ctx<'_>, url: &str) -> Result<Out<Page>, CallErr> {
        match self {
            Self::Keenable => keenable::fetch(c, url).await,
            Self::Tavily => tavily::fetch(c, url).await,
            Self::Exa => exa::fetch(c, url).await,
            Self::Jina => jina::fetch(c, url).await,
            Self::Firecrawl => firecrawl::fetch(c, url).await,
            _ => Err(CallErr::Unsupported),
        }
    }

    pub fn classify(self, e: &CallErr) -> Signal {
        if matches!(self, Self::Linkup | Self::Kagi)
            && let CallErr::Http {
                status: 429,
                retry_after,
                ..
            } = e
        {
            return Signal::Limited(*retry_after);
        }
        match self {
            // Exa 402 can be a key budget rather than the team's balance.
            Self::Exa if matches!(e, CallErr::Http { status: 402, .. }) => Signal::KeyExhausted,
            Self::Tavily => tavily::classify(e),
            Self::Keenable => keenable::classify(e),
            Self::Serpapi => serpapi::classify(e),
            Self::Brave => brave::classify(e),
            Self::Jina => jina::classify(e),
            _ => default_classify(e),
        }
    }
}

/// Everything a provider call needs.
pub struct Ctx<'a> {
    pub http: &'a reqwest::Client,
    pub key: &'a str,
    pub base_url: Option<&'a str>,
}

impl Ctx<'_> {
    /// Some upstreams echo their request URL or authentication details.
    /// Do not deliver those fields, even on a nominal success.
    pub fn check_echo<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> Result<(), CallErr> {
        if self.key.is_empty() {
            return Ok(());
        }
        let encoded: String = url::form_urlencoded::byte_serialize(self.key.as_bytes()).collect();
        if fields
            .into_iter()
            .any(|v| v.contains(self.key) || (encoded != self.key && v.contains(&encoded)))
        {
            return Err(CallErr::Decode);
        }
        Ok(())
    }

    /// The account's base_url override (tests, proxies), else the default.
    pub fn base(&self, default: &str) -> String {
        self.base_url
            .unwrap_or(default)
            .trim_end_matches('/')
            .to_string()
    }
}

#[derive(Debug, Clone)]
pub struct SearchReq {
    pub query: String,
    pub max_results: usize,
}

#[derive(Debug, Clone, Serialize)]
/// A search result. Treat provider-supplied fields as untrusted text.
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
/// Text extracted from a page. The URL is not proof of a final redirect destination.
pub struct Page {
    pub url: String,
    pub title: Option<String>,
    pub content: String,
}

/// A provider's answer, plus the remaining quota if the provider reported it.
pub struct Out<T> {
    pub items: T,
    pub remaining: Option<u64>,
}

impl<T> Out<T> {
    pub fn new(items: T) -> Self {
        Self {
            items,
            remaining: None,
        }
    }
}

pub struct Resp {
    pub json: Value,
    pub headers: HeaderMap,
}

fn retry_seconds(value: &str) -> Option<u64> {
    value.parse().ok().or_else(|| {
        let at = httpdate::parse_http_date(value).ok()?;
        let delay = at
            .duration_since(std::time::SystemTime::now())
            .unwrap_or_default();
        Some(delay.as_secs() + u64::from(delay.subsec_nanos() > 0))
    })
}

fn transport_error(e: reqwest::Error) -> CallErr {
    if e.is_timeout() {
        CallErr::Timeout
    } else {
        CallErr::Transport
    }
}

/// Send a request; non-2xx becomes `CallErr::Http` with the body kept for classify.
pub async fn send(rb: reqwest::RequestBuilder) -> Result<Resp, CallErr> {
    send_with_reset(rb, false).await
}

// Only Brave uses relative, comma-separated seconds. Other providers may use
// epoch seconds or ISO dates in the same header.
async fn send_with_reset(rb: reqwest::RequestBuilder, brave: bool) -> Result<Resp, CallErr> {
    let r = rb.send().await.map_err(transport_error)?;
    let status = r.status().as_u16();
    let headers = r.headers().clone();
    let retry_after = headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| retry_seconds(v.trim()));
    if !(200..300).contains(&status) {
        // A truncated or missing error body must not hide the HTTP status.
        let prefix = crate::body::read(r, Some(8000)).await.unwrap_or_default();
        let body: String = String::from_utf8_lossy(&prefix)
            .chars()
            .take(2000)
            .collect();
        let retry_after =
            retry_after.or_else(|| brave.then(|| brave::reset_delay(&headers, &body)).flatten());
        return Err(CallErr::Http {
            status,
            retry_after,
            body,
        });
    }
    let body = crate::body::read(r, None).await.map_err(|e| match e {
        crate::body::ReadError::TooLarge => CallErr::Decode,
        crate::body::ReadError::Network(e) => transport_error(e),
    })?;
    let json = serde_json::from_slice(&body).map_err(|_| CallErr::Decode)?;
    Ok(Resp { json, headers })
}

/// String at a JSON path like `["a", "b"]`; empty when missing.
pub fn s(v: &Value, path: &[&str]) -> String {
    opt(v, path).unwrap_or_default()
}

pub fn opt(v: &Value, path: &[&str]) -> Option<String> {
    let mut cur = v;
    for k in path {
        cur = cur.get(*k)?;
    }
    match cur {
        Value::String(x) if !x.is_empty() => Some(x.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Array at a JSON path; empty when missing.
pub fn arr<'a>(v: &'a Value, path: &[&str]) -> &'a [Value] {
    let mut cur = v;
    for k in path {
        match cur.get(*k) {
            Some(x) => cur = x,
            None => return &[],
        }
    }
    cur.as_array().map(|a| a.as_slice()).unwrap_or(&[])
}

/// Build hits from an array, dropping entries without a URL.
pub fn hits(
    items: &[Value],
    title: &str,
    url: &str,
    snippet: &[&str],
    date: Option<&str>,
    score: Option<&str>,
) -> Vec<Hit> {
    items
        .iter()
        .filter_map(|it| {
            let url = opt(it, &[url])?;
            Some(Hit {
                title: s(it, &[title]),
                url,
                snippet: snippet
                    .iter()
                    .find_map(|k| opt(it, &[k]))
                    .unwrap_or_default(),
                published: date.and_then(|d| opt(it, &[d])),
                score: score.and_then(|k| it.get(k)).and_then(Value::as_f64),
            })
        })
        .collect()
}

/// Lower-cased body, for providers that signal quota in text.
pub fn body_lc(e: &CallErr) -> Option<(u16, String)> {
    match e {
        CallErr::Http { status, body, .. } => Some((*status, body.to_ascii_lowercase())),
        _ => None,
    }
}
