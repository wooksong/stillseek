//! Pick an account, call it, read the failure, move on. Every try is recorded.

use crate::config::Account;
use crate::fetch_plain;
use crate::input::{FetchArgs, SearchArgs};
use crate::ledger::{Balance, Ledger, Settlement, State, Status};
use crate::providers::{Ctx, Hit, Page, ProviderId, SearchReq};
use crate::signal::{CallErr, Signal};
use crate::trace::{Attempt, Outcome, SkipReason};
use chrono::Utc;
use serde::Serialize;
use std::collections::HashSet;
use std::time::Duration;

pub struct Pool {
    pub accounts: Vec<Account>,
    pub ledger: Ledger,
    pub http: reqwest::Client,
}

#[derive(Debug, Serialize)]
pub struct SearchOut {
    pub provider: String,
    pub account: String,
    pub results: Vec<Hit>,
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Serialize)]
pub struct FetchOut {
    pub provider: String,
    pub account: String,
    pub page: Page,
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ConfigError,
    DatabaseError,
    InvalidInput,
    NoAccount,
    NoResults,
    RequestRejected,
    FetchFailed,
}

#[derive(Debug, Serialize)]
pub struct PoolError {
    pub code: ErrorCode,
    pub error: String,
    pub attempts: Vec<Attempt>,
}

impl PoolError {
    pub fn new(code: ErrorCode, error: impl Into<String>) -> Self {
        Self {
            code,
            error: error.into(),
            attempts: Vec::new(),
        }
    }

    fn with_attempts(mut self, attempts: Vec<Attempt>) -> Self {
        self.attempts = attempts;
        self
    }
}

impl std::fmt::Display for PoolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)?;
        for a in &self.attempts {
            write!(f, "\n  {} → {}", a.account, a.outcome)?;
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct AccountStatus {
    pub account: String,
    pub tier: u8,
    pub used: u64,
    pub requests: u64,
    pub uncertain: u64,
    pub local_unit: &'static str,
    pub balances: Vec<Balance>,
    pub remaining: Option<u64>,
    pub status: String,
    pub until: Option<String>,
    pub note: Option<String>,
}

enum Step<T> {
    Done(T),
    Next,
    SkipProvider,
    Stop,
}

impl Pool {
    pub fn new(accounts: Vec<Account>, ledger: Ledger) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("stillseek/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client");
        Self {
            accounts,
            ledger,
            http,
        }
    }

    /// Accounts to try, best first: lower tier, then more quota left.
    fn order(&self, want: impl Fn(&Account) -> bool) -> Vec<(&Account, Option<State>)> {
        let now = Utc::now();
        let mut list: Vec<_> = self
            .accounts
            .iter()
            .filter(|a| want(a))
            .map(|a| (a, self.ledger.state(&a.id, &a.quota, now).ok()))
            .collect();
        list.sort_by(|(a, sa), (b, sb)| {
            let left = |s: &Option<State>| s.as_ref().and_then(|s| s.remaining).unwrap_or(u64::MAX);
            a.tier
                .cmp(&b.tier)
                .then(left(sb).cmp(&left(sa)))
                .then(a.id.cmp(&b.id))
        });
        list
    }

    pub async fn search(&self, args: &SearchArgs) -> Result<SearchOut, PoolError> {
        if args.query.trim().is_empty() {
            return Err(PoolError::new(
                ErrorCode::InvalidInput,
                "query cannot be blank",
            ));
        }
        let provider = args
            .provider
            .as_deref()
            .map(str::parse::<ProviderId>)
            .transpose()
            .map_err(|_| PoolError::new(ErrorCode::InvalidInput, "unknown search provider"))?;
        let include = args.include_domains.as_deref().unwrap_or_default();
        let exclude = args.exclude_domains.as_deref().unwrap_or_default();
        let max = args.max_results.unwrap_or(5).clamp(1, 10);
        let req = SearchReq {
            query: args.query.clone(),
            // Ask for a few more when filtering, so the filter has something to keep.
            max_results: if include.is_empty() && exclude.is_empty() {
                max
            } else {
                10
            },
        };
        let mut found = None;
        let attempts = self
            .run(
                |a| provider.is_none_or(|p| p == a.provider),
                ProviderId::search_cost,
                |acc, key| {
                    let req = req.clone();
                    async move {
                        let ctx = Ctx {
                            http: &self.http,
                            key: &key,
                            base_url: acc.base_url.as_deref(),
                        };
                        acc.provider.search(&ctx, &req).await.map(|o| {
                            let mut items = filter_domains(o.items, include, exclude);
                            items.truncate(max);
                            (items, o.remaining)
                        })
                    }
                },
                |acc, items: Vec<Hit>| {
                    if items.is_empty() {
                        false
                    } else {
                        found = Some((acc.provider, acc.id.clone(), items));
                        true
                    }
                },
            )
            .await;
        match (found, attempts) {
            (Some((p, id, results)), Ok(attempts)) => Ok(SearchOut {
                provider: p.name().into(),
                account: id,
                results,
                attempts,
            }),
            (_, Err(e)) => Err(e),
            (None, Ok(attempts)) if attempts.is_empty() => Err(PoolError::new(
                ErrorCode::NoAccount,
                "no usable search account in config",
            )),
            (None, Ok(attempts)) => Err(PoolError::new(
                ErrorCode::NoResults,
                "no provider returned results",
            )
            .with_attempts(attempts)),
        }
    }

    pub async fn fetch(&self, args: &FetchArgs) -> Result<FetchOut, PoolError> {
        let url = args.url.as_str();
        let max_chars = args.max_chars.unwrap_or(40_000).clamp(500, 200_000);
        if let Err(e) = fetch_plain::check_url(url).await {
            return Err(PoolError::new(ErrorCode::InvalidInput, e));
        }
        let mut found = None;
        let attempts = self
            .run(
                |a| a.provider.can_fetch(),
                |_| 1, // One page, including Firecrawl's basic Markdown scrape.
                |acc, key| async move {
                    let ctx = Ctx {
                        http: &self.http,
                        key: &key,
                        base_url: acc.base_url.as_deref(),
                    };
                    acc.provider
                        .fetch(&ctx, url)
                        .await
                        .map(|o| (o.items, o.remaining))
                },
                |acc, page: Page| {
                    if page.content.trim().is_empty() {
                        false
                    } else {
                        found = Some((acc.provider.name().to_string(), acc.id.clone(), page));
                        true
                    }
                },
            )
            .await;
        let mut attempts = match attempts {
            Ok(a) => a,
            Err(e) => return Err(e),
        };
        let (provider, account, mut page) = match found {
            Some(f) => f,
            None => match fetch_plain::fetch(&self.http, url).await {
                Ok(p) => {
                    attempts.push(Attempt::plain_http(true));
                    ("plain-http".to_string(), "plain-http".to_string(), p)
                }
                Err(_) => {
                    attempts.push(Attempt::plain_http(false));
                    return Err(
                        PoolError::new(ErrorCode::FetchFailed, "could not fetch the page")
                            .with_attempts(attempts),
                    );
                }
            },
        };
        page.content = truncate_chars(&page.content, max_chars);
        Ok(FetchOut {
            provider,
            account,
            page,
            attempts,
        })
    }

    /// The shared loop. `call` makes one request; `accept` keeps a good answer
    /// and returns false for an empty one.
    async fn run<'s, T, F, Fut>(
        &'s self,
        want: impl Fn(&Account) -> bool,
        reservation_cost: fn(ProviderId) -> u64,
        call: F,
        mut accept: impl FnMut(&Account, T) -> bool,
    ) -> Result<Vec<Attempt>, PoolError>
    where
        F: Fn(&'s Account, String) -> Fut,
        Fut: std::future::Future<Output = Result<(T, Option<u64>), CallErr>>,
    {
        let mut attempts = Vec::new();
        let mut skip: HashSet<ProviderId> = HashSet::new();
        let order = self.order(want);
        for (acc, state) in order {
            let mut note = |outcome| {
                attempts.push(Attempt {
                    provider: acc.provider.name(),
                    account: acc.id.clone(),
                    outcome,
                })
            };
            if skip.contains(&acc.provider) {
                note(Outcome::local_skip(SkipReason::ProviderSkipped));
                continue;
            }
            let db_error = |phase: &str| {
                PoolError::new(
                    ErrorCode::DatabaseError,
                    format!("cannot {phase} ledger for {}", acc.id),
                )
            };
            if state.is_none() {
                note(Outcome::local_skip(SkipReason::LedgerUnavailable));
                return Err(db_error("read").with_attempts(attempts));
            }
            let cost = reservation_cost(acc.provider);
            let (ticket, state) = match self.ledger.reserve(&acc.id, &acc.quota, cost, Utc::now()) {
                Ok((Some(ticket), state)) => (ticket, state),
                Ok((None, state)) => {
                    note(Outcome::denied(&state, cost));
                    continue;
                }
                Err(_) => {
                    note(Outcome::local_skip(SkipReason::LedgerUnavailable));
                    return Err(db_error("reserve").with_attempts(attempts));
                }
            };
            let settle = |outcome| self.ledger.settle(ticket, &acc.quota, Utc::now(), outcome);
            // Spread calls over an account's keys.
            let key = match acc.keys.get((state.used as usize) % acc.keys.len().max(1)) {
                None => String::new(),
                Some(secret) => match secret.get().await {
                    Ok(k) => k,
                    Err(_) => {
                        // Locked vault or missing entry: not the provider's fault, so the
                        // ledger keeps no mark. The secret remembers the failure for a while.
                        note(Outcome::local_skip(SkipReason::KeyUnavailable));
                        if settle(Settlement::NotSent).is_err() {
                            return Err(db_error("settle").with_attempts(attempts));
                        }
                        continue;
                    }
                },
            };
            let (step, outcome) = match call(acc, key).await {
                Ok((items, remaining)) => {
                    let step = if accept(acc, items) {
                        note(Outcome::Success);
                        Step::Done(())
                    } else {
                        note(Outcome::Empty);
                        Step::SkipProvider
                    };
                    (step, Settlement::Success(remaining))
                }
                Err(e) => {
                    let sig = acc.provider.classify(&e);
                    let failure = Outcome::failure(sig, &e);
                    let outcome = Settlement::Failed(sig, failure.to_string());
                    note(failure);
                    let step = match sig {
                        Signal::Exhausted | Signal::RateLimited(_) | Signal::AuthFailed => {
                            Step::Next
                        }
                        Signal::Transient => Step::SkipProvider,
                        Signal::ClientError => Step::Stop,
                    };
                    (step, outcome)
                }
            };
            if settle(outcome).is_err() {
                return Err(db_error("settle").with_attempts(attempts));
            }
            match step {
                Step::Done(()) => return Ok(attempts),
                Step::Next => {}
                Step::SkipProvider => {
                    skip.insert(acc.provider);
                }
                Step::Stop => {
                    return Err(PoolError::new(
                        ErrorCode::RequestRejected,
                        format!("{} rejected the request", acc.provider.name()),
                    )
                    .with_attempts(attempts));
                }
            }
        }
        Ok(attempts)
    }

    pub fn status(&self) -> Result<Vec<AccountStatus>, PoolError> {
        self.order(|_| true)
            .into_iter()
            .map(|(a, state)| {
                let s = state.ok_or_else(|| {
                    PoolError::new(
                        ErrorCode::DatabaseError,
                        format!("cannot read ledger for {}", a.id),
                    )
                })?;
                Ok(AccountStatus {
                    account: a.id.clone(),
                    tier: a.tier,
                    used: s.used,
                    requests: s.requests,
                    uncertain: s.uncertain,
                    balances: s.balances,
                    local_unit: if a.provider == ProviderId::Firecrawl {
                        "credits"
                    } else {
                        "requests"
                    },
                    remaining: s.remaining,
                    status: status_word(&s.status).into(),
                    until: s
                        .until
                        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                        .map(|t| t.to_rfc3339()),
                    note: s.note,
                })
            })
            .collect()
    }
}

fn status_word(s: &Status) -> &'static str {
    match s {
        Status::Ok => "ok",
        Status::Exhausted => "exhausted",
        Status::Cooldown => "cooling down",
        Status::Disabled => "disabled",
    }
}

pub fn host_matches(host: &str, domain: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let d = domain.trim_start_matches('.').to_ascii_lowercase();
    h == d || h.ends_with(&format!(".{d}"))
}

fn filter_domains(hits: Vec<Hit>, include: &[String], exclude: &[String]) -> Vec<Hit> {
    if include.is_empty() && exclude.is_empty() {
        return hits;
    }
    hits.into_iter()
        .filter(|h| {
            let host = url::Url::parse(&h.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string));
            let Some(host) = host else {
                return include.is_empty();
            };
            (include.is_empty() || include.iter().any(|d| host_matches(&host, d)))
                && !exclude.iter().any(|d| host_matches(&host, d))
        })
        .collect()
}

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}\n\n[truncated at {max} characters]", &s[..i]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_match_is_suffix_on_dot() {
        assert!(host_matches("docs.rs", "docs.rs"));
        assert!(host_matches("www.example.com", "example.com"));
        assert!(!host_matches("notexample.com", "example.com"));
    }

    #[test]
    fn truncate_keeps_char_boundaries() {
        assert_eq!(
            truncate_chars("한국어", 2),
            "한국\n\n[truncated at 2 characters]"
        );
        assert_eq!(truncate_chars("ab", 5), "ab");
    }
}
