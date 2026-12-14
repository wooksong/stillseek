//! Pick an account, call it, read the failure, move on. Every try is recorded.

use crate::config::Account;
use crate::fetch_plain;
use crate::input::{FetchArgs, SearchArgs};
use crate::ledger::{Balance, Ledger, Reservation, Settlement, State, Status, fingerprint};
use crate::operation::Operation;
use crate::providers::balance;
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
    http: reqwest::Client,
    allow_direct: bool,
}

#[derive(Debug, Serialize)]
/// First usable result set, its selected account and the ordered routing trace.
pub struct SearchOut {
    pub provider: String,
    pub account: String,
    pub results: Vec<Hit>,
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Serialize)]
/// One extracted page and its route. Direct HTTP uses `plain-http` for both identifiers.
pub struct FetchOut {
    pub provider: String,
    pub account: String,
    pub page: Page,
    pub attempts: Vec<Attempt>,
}

/// Programmatic error category. Inspect the error's attempts for the route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ConfigError,
    DatabaseError,
    InvalidInput,
    NoAccount,
    NoResults,
    RequestRejected,
    FetchFailed,
    Cancelled,
    DeadlineExceeded,
}

#[derive(Debug, Serialize)]
/// A typed error. Match on `code`, not the display text. Attempts are empty for preflight errors.
pub struct PoolError {
    pub code: ErrorCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger_phase: Option<&'static str>,
    pub error: String,
    pub attempts: Vec<Attempt>,
}

impl std::error::Error for PoolError {}

impl PoolError {
    pub(crate) fn new(code: ErrorCode, error: impl Into<String>) -> Self {
        Self {
            code,
            ledger_phase: None,
            error: error.into(),
            attempts: Vec::new(),
        }
    }

    pub(crate) fn database(phase: &'static str, error: impl Into<String>) -> Self {
        let mut result = Self::new(ErrorCode::DatabaseError, error);
        result.ledger_phase = Some(phase);
        result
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
/// Estimated cost in local units, not a provider invoice.
pub struct EstimatedCost {
    pub amount: u64,
    pub unit: &'static str,
    pub source: &'static str,
}

#[derive(Debug, Serialize)]
/// Local account state and optional observations from the provider.
pub struct AccountStatus {
    pub account: String,
    pub tier: u8,
    /// Local units held or spent in the current period, including uncertain usage.
    pub used: u64,
    /// Number of settled requests, not a credit count.
    pub requests: u64,
    /// Local units still pending or possibly charged after an interrupted call.
    pub uncertain: u64,
    pub estimated_cost: Option<EstimatedCost>,
    pub local_unit: &'static str,
    pub balances: Vec<Balance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh: Option<&'static str>,
    /// Remaining configured local allowance. None means no local cap.
    pub remaining: Option<u64>,
    pub status: String,
    pub until: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
/// Account IDs whose remembered exhaustion was cleared.
pub struct Recovery {
    pub cleared: Vec<String>,
}

impl std::fmt::Display for Recovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.cleared.is_empty() {
            return write!(f, "No quota failures to clear.");
        }
        write!(f, "Cleared quota failures for {}.", self.cleared.join(", "))
    }
}

// A library caller can drop the routing future (e.g. tokio::select! or
// JoinHandle::abort) without ever signalling the operation's token. Only
// guard the network await: all normal paths settle synchronously afterwards.
struct InFlight<'a> {
    ledger: &'a Ledger,
    account: &'a Account,
    ticket: Option<Reservation>,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let Some(ticket) = self.ticket.take() else {
            return;
        };
        let interrupted = Settlement::Failed(Signal::Transient, "request dropped".into());
        if self
            .ledger
            .settle(ticket, &self.account.quota, Utc::now(), interrupted)
            .is_err()
        {
            // There is no caller left to receive a database_error. The
            // pending reservation still counts against the local limit.
            tracing::warn!("could not settle dropped request");
        }
    }
}

enum Step<T> {
    Done(T),
    Next,
    NextKey,
    SkipProvider,
    Stop,
}

impl Pool {
    pub fn new(
        accounts: Vec<Account>,
        ledger: Ledger,
        allow_direct: bool,
    ) -> Result<Self, PoolError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("stillseek/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| PoolError::new(ErrorCode::ConfigError, "cannot initialize HTTP client"))?;
        Ok(Self {
            accounts,
            ledger,
            http,
            allow_direct,
        })
    }

    /// Preserve explicit stages; tier and remaining quota break ties within a stage.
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
            a.stage
                .cmp(&b.stage)
                .then(a.tier.cmp(&b.tier))
                .then(left(sb).cmp(&left(sa)))
                .then(a.id.cmp(&b.id))
        });
        list
    }

    pub async fn search(&self, args: &SearchArgs, op: &Operation) -> Result<SearchOut, PoolError> {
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
                op,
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
                        acc.provider.search(&ctx, &req).await.and_then(|o| {
                            let mut items = filter_domains(o.items, include, exclude);
                            items.truncate(max);
                            ctx.check_echo(items.iter().flat_map(|h| {
                                [
                                    h.title.as_str(),
                                    h.url.as_str(),
                                    h.snippet.as_str(),
                                    h.published.as_deref().unwrap_or_default(),
                                ]
                            }))?;
                            Ok((items, o.remaining))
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

    pub async fn fetch(&self, args: &FetchArgs, op: &Operation) -> Result<FetchOut, PoolError> {
        let provider = args
            .provider
            .as_deref()
            .map(str::parse::<ProviderId>)
            .transpose()
            .map_err(|_| PoolError::new(ErrorCode::InvalidInput, "unknown extraction provider"))?;
        if provider.is_some_and(|p| !p.can_fetch()) {
            return Err(PoolError::new(
                ErrorCode::InvalidInput,
                "provider does not support extraction",
            ));
        }
        let url = args.url.as_str();
        let max_chars = args.max_chars.unwrap_or(40_000).clamp(500, 200_000);
        let target = op
            .wait(fetch_plain::check_url(url))
            .await?
            .map_err(|e| PoolError::new(ErrorCode::InvalidInput, e))?;
        let mut found = None;
        let attempts = self
            .run(
                op,
                |a| a.provider.can_fetch() && provider.is_none_or(|p| p == a.provider),
                |_| 1, // One page, including Firecrawl's basic Markdown scrape.
                |acc, key| async move {
                    let ctx = Ctx {
                        http: &self.http,
                        key: &key,
                        base_url: acc.base_url.as_deref(),
                    };
                    acc.provider.fetch(&ctx, url).await.and_then(|o| {
                        let p = &o.items;
                        ctx.check_echo([
                            p.title.as_deref().unwrap_or_default(),
                            p.url.as_str(),
                            p.content.as_str(),
                        ])?;
                        Ok((o.items, o.remaining))
                    })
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
            None if provider.is_some() || !self.allow_direct => {
                if attempts.is_empty() {
                    return Err(PoolError::new(
                        ErrorCode::NoAccount,
                        "no matching extraction account",
                    ));
                }
                return Err(PoolError::new(
                    ErrorCode::FetchFailed,
                    "selected provider returned no page",
                )
                .with_attempts(attempts));
            }
            None => match op.wait(fetch_plain::fetch(target)).await {
                Err(stop) => {
                    let mut attempt = Attempt::plain_http(false);
                    attempt.outcome = stop.outcome();
                    attempts.push(attempt);
                    return Err(PoolError::from(stop).with_attempts(attempts));
                }
                Ok(Ok(p)) => {
                    attempts.push(Attempt::plain_http(true));
                    ("plain-http".to_string(), "plain-http".to_string(), p)
                }
                Ok(Err(_)) => {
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
        op: &Operation,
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
        op.check()?;
        let order = self.order(want);
        'account: for (acc, state) in order {
            if let Err(stop) = op.check() {
                return Err(PoolError::from(stop).with_attempts(attempts));
            }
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
            let db_error = |phase: &'static str| {
                PoolError::database(phase, format!("cannot {phase} ledger for {}", acc.id))
            };
            let Some(state) = state else {
                note(Outcome::local_skip(SkipReason::LedgerUnavailable));
                return Err(db_error("read").with_attempts(attempts));
            };
            let cost = reservation_cost(acc.provider);
            if state.status != Status::Ok || state.remaining.is_some_and(|n| n < cost) {
                note(Outcome::denied(&state, cost));
                continue;
            }
            // Try another key only when the rejection is specific to that key.
            let len = acc.keys.len().max(1);
            let start = state.requests as usize % len;
            for offset in 0..len {
                let key = match acc.keys.get((start + offset) % len) {
                    None => String::new(),
                    Some(secret) => match op.wait(secret.get()).await {
                        Err(stop) => return Err(PoolError::from(stop).with_attempts(attempts)),
                        Ok(Ok(k)) => k,
                        Ok(Err(_)) => {
                            note(Outcome::local_skip(SkipReason::KeyUnavailable));
                            continue;
                        }
                    },
                };
                let hash = fingerprint(&acc.id, &key);
                let ticket =
                    match self
                        .ledger
                        .reserve_for(&acc.id, &acc.quota, cost, Utc::now(), hash)
                    {
                        Ok((Some(ticket), _)) => ticket,
                        Ok((None, denied)) => {
                            note(Outcome::denied(&denied, cost));
                            if matches!(denied.status, Status::Disabled | Status::Exhausted) {
                                continue;
                            }
                            continue 'account;
                        }
                        Err(_) => {
                            note(Outcome::local_skip(SkipReason::LedgerUnavailable));
                            return Err(db_error("reserve").with_attempts(attempts));
                        }
                    };
                // Do not drop the whole routing future on interruption: settle
                // the active reservation before returning the trace.
                let mut dispatched = false;
                let pending = async {
                    dispatched = true;
                    call(acc, key).await
                };
                let mut in_flight = InFlight {
                    ledger: &self.ledger,
                    account: acc,
                    ticket: Some(ticket),
                };
                let result = op.wait(pending).await;
                let ticket = in_flight.ticket.take().expect("active reservation");
                let result = match result {
                    Ok(result) => result,
                    Err(stop) => {
                        let outcome = if dispatched {
                            let failure = stop.outcome();
                            let settlement =
                                Settlement::Failed(Signal::Transient, failure.to_string());
                            note(failure);
                            settlement
                        } else {
                            Settlement::NotSent
                        };
                        let error =
                            match self.ledger.settle(ticket, &acc.quota, Utc::now(), outcome) {
                                Ok(()) => PoolError::from(stop),
                                Err(_) => db_error("settle"),
                            };
                        return Err(error.with_attempts(attempts));
                    }
                };
                let (step, outcome) = match result {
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
                            Signal::AuthFailed | Signal::KeyExhausted => Step::NextKey,
                            Signal::Exhausted
                            | Signal::ExhaustedFor(_)
                            | Signal::TopUpRequired
                            | Signal::RateLimited(_)
                            | Signal::Limited(_)
                            | Signal::AccessDenied => Step::Next,
                            Signal::Transient => Step::SkipProvider,
                            Signal::ClientError => Step::Stop,
                        };
                        (step, outcome)
                    }
                };
                if self
                    .ledger
                    .settle(ticket, &acc.quota, Utc::now(), outcome)
                    .is_err()
                {
                    return Err(db_error("settle").with_attempts(attempts));
                }
                match step {
                    Step::Done(()) => return Ok(attempts),
                    Step::Next => continue 'account,
                    Step::NextKey => continue,
                    Step::SkipProvider => {
                        skip.insert(acc.provider);
                        continue 'account;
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
        }
        Ok(attempts)
    }

    pub async fn forget_failure(&self, target: &str) -> Result<Recovery, PoolError> {
        let (provider, label) = target
            .split_once(':')
            .map_or((target, None), |(p, l)| (p, Some(l)));
        let provider = provider.parse::<ProviderId>().map_err(|_| {
            PoolError::new(
                ErrorCode::InvalidInput,
                "expected provider or provider:label",
            )
        })?;
        if label.is_some_and(|s| s.trim().is_empty()) {
            return Err(PoolError::new(
                ErrorCode::InvalidInput,
                "account label cannot be blank",
            ));
        }
        let ids: Vec<_> = self
            .accounts
            .iter()
            .filter(|a| {
                a.provider == provider
                    && label.is_none_or(|l| a.id.split_once(':').is_some_and(|(_, name)| name == l))
            })
            .map(|a| a.id.as_str())
            .collect();
        if ids.is_empty() {
            return Err(PoolError::new(
                ErrorCode::NoAccount,
                "no matching account in config",
            ));
        }
        let cleared = self
            .ledger
            .forget_failure(&ids)
            .map_err(|_| PoolError::database("forget", "cannot clear quota failures"))?;
        Ok(Recovery { cleared })
    }

    pub async fn refresh_status(&self, op: &Operation) -> Result<Vec<AccountStatus>, PoolError> {
        // Never forward billing credentials or URL keys on a redirect.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| {
                PoolError::new(ErrorCode::ConfigError, "cannot initialize lookup client")
            })?;
        let mut refreshed = std::collections::HashMap::new();
        for a in &self.accounts {
            let outcome = if balance::supported(a.provider) {
                op.wait(self.refresh_account(a, &http)).await??
            } else {
                "unsupported"
            };
            refreshed.insert(&a.id, outcome);
        }
        let mut rows = self.status()?;
        for row in &mut rows {
            row.refresh = refreshed.get(&row.account).copied();
        }
        Ok(rows)
    }

    async fn refresh_account(
        &self,
        a: &Account,
        http: &reqwest::Client,
    ) -> Result<&'static str, PoolError> {
        let db_error =
            |_| PoolError::database("refresh", format!("cannot update balance for {}", a.id));
        let state = self
            .ledger
            .state(&a.id, &a.quota, Utc::now())
            .map_err(db_error)?;
        if matches!(state.status, Status::Cooldown | Status::Disabled) {
            return Ok("skipped");
        }
        for secret in &a.keys {
            let Ok(key) = secret.get().await else {
                continue;
            };
            if state.is_disabled(&fingerprint(&a.id, &key)) {
                continue;
            }
            let serial = self.ledger.begin_lookup(&a.id).map_err(db_error)?;
            let ctx = Ctx {
                http,
                key: &key,
                base_url: a.base_url.as_deref(),
            };
            let Some(balances) = balance::lookup(a.provider, &ctx).await else {
                return Ok("failed");
            };
            self.ledger
                .record_lookup(&a.id, serial, &balances)
                .map_err(db_error)?;
            return Ok("updated");
        }
        Ok("skipped")
    }

    pub fn status(&self) -> Result<Vec<AccountStatus>, PoolError> {
        self.order(|_| true)
            .into_iter()
            .map(|(a, state)| {
                let mut s = state.ok_or_else(|| {
                    PoolError::database("read", format!("cannot read ledger for {}", a.id))
                })?;
                if s.status == Status::Ok && !a.keys.is_empty() {
                    // Report an account as blocked only if every known key is blocked.
                    let mut blocked = vec![];
                    for secret in &a.keys {
                        let Some(key) = secret.known() else { break };
                        let mut keyed = s.clone();
                        keyed.apply_key(&fingerprint(&a.id, &key));
                        if keyed.status == Status::Ok {
                            break;
                        }
                        blocked.push(keyed);
                    }
                    if blocked.len() == a.keys.len() {
                        s = blocked
                            .into_iter()
                            .min_by_key(|k| k.until.unwrap_or(i64::MAX))
                            .unwrap();
                    }
                }
                Ok(AccountStatus {
                    account: a.id.clone(),
                    tier: a.tier,
                    used: s.used,
                    requests: s.requests,
                    uncertain: s.uncertain,
                    balances: s.balances,
                    refresh: None,
                    estimated_cost: (a.provider == ProviderId::Firecrawl).then_some(
                        EstimatedCost {
                            amount: s.used,
                            unit: "credits",
                            source: "local_estimate",
                        },
                    ),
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
