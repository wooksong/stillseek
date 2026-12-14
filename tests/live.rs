//! P0 release checks. The only path to a real endpoint is the ignored test.
//! Keep failures static: no child output, credentials, balances or URLs in panics.
#![cfg(feature = "cli")]

use serde_json::Value;
use std::{env, time::Duration};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

const ARTICLE: &str = "https://www.sqlite.org/wal.html";
const ARTICLE_ALIAS: &str = "https://sqlite.org/wal.html";
type Check<T = ()> = Result<T, &'static str>;

// Only these two fixture URLs served identical HTML (see ROADMAP.md).
// Never strip "www." from arbitrary provider URLs.
fn matches_article(requested: &str, returned: &str) -> bool {
    requested == returned
        || matches!(
            (requested, returned),
            (ARTICLE, ARTICLE_ALIAS) | (ARTICLE_ALIAS, ARTICLE)
        )
}

fn approved(value: &str) -> Check<&'static str> {
    ["tavily", "keenable", "firecrawl"]
        .into_iter()
        .find(|p| value == format!("{p}:1-search:1-fetch:3-lookups"))
        .ok_or("set STILLSEEK_LIVE_APPROVAL for one provider and the exact call budget")
}

#[tokio::test]
#[ignore = "requires owner approval for one account and five calls; see docs/live-checks.md"]
async fn release_check() -> Check {
    let provider = approved(&env::var("STILLSEEK_LIVE_APPROVAL").unwrap_or_default())?;
    let key = env::var(format!("{}_API_KEY", provider.to_ascii_uppercase()))
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or("missing approved provider key")?;
    let today = chrono::Utc::now().date_naive();
    eprintln!(
        "{today} UTC | stillseek {} | {provider}",
        env!("CARGO_PKG_VERSION")
    );
    verify(provider, &key, None).await
}

struct Probe<'a> {
    dir: tempfile::TempDir,
    key: &'a str,
    provider: &'a str,
    lookup_delay: Duration,
}

impl Probe<'_> {
    async fn cli(&self, args: &[&str]) -> Check<Value> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_stillseek"));
        cmd.current_dir(self.dir.path())
            .env_clear()
            .env("PROBE_KEY", self.key)
            .env("TOKIO_WORKER_THREADS", "2")
            .args(["--config", "probe.toml", "--db", "probe.db"])
            .args(args)
            .arg("--json")
            .kill_on_drop(true);
        #[cfg(windows)]
        if let Some(root) = env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        let output = timeout(Duration::from_secs(100), cmd.output())
            .await
            .map_err(|_| "CLI timed out; check provider usage before retrying")?
            .map_err(|_| "cannot start CLI")?;
        if !output.status.success() {
            return Err(match args[0] {
                "search" => "search failed",
                "fetch" => "extraction failed",
                _ => "status failed",
            });
        }
        serde_json::from_slice(&output.stdout).map_err(|_| "invalid CLI output")
    }

    // A local status read before each refresh preserves Keenable's per-call
    // observation before the organization USD snapshot replaces it.
    async fn snapshot(&self, requests: u64, used: u64) -> Check<(Option<f64>, Option<u64>)> {
        let local = self.cli(&["status"]).await?;
        let mut call_balance = None;
        if self.provider == "keenable" && requests != 0 {
            let b = &local[0]["balances"][0];
            if b["source"] == "provider_response"
                && b["unit"] == "credits"
                && b["scope"] == "organization"
            {
                call_balance = b["remaining"].as_u64();
            }
        }
        if requests != 0 {
            sleep(self.lookup_delay).await;
        }
        let refreshed = self.cli(&["status", "--refresh"]).await?;
        let (scope, unit, local_unit) = match self.provider {
            "keenable" => ("organization", "USD", "requests"),
            "firecrawl" => ("team", "credits", "credits"),
            "tavily" => ("plan", "credits", "requests"),
            _ => return Err("unsupported provider"),
        };
        for rows in [&local, &refreshed] {
            if rows.as_array().is_none_or(|a| a.len() != 1)
                || rows[0]["requests"] != requests
                || rows[0]["used"] != used
                || rows[0]["uncertain"] != 0
                || rows[0]["local_unit"] != local_unit
            {
                return Err("unexpected local usage or refresh changed counters");
            }
        }
        if refreshed[0]["refresh"] != "updated" {
            // Don't compare a cached snapshot after a failed refresh.
            return Ok((None, call_balance));
        }
        let remaining = refreshed[0]["balances"]
            .as_array()
            .and_then(|v| {
                v.iter().find(|b| {
                    b["scope"] == scope && b["unit"] == unit && b["source"] == "provider_lookup"
                })
            })
            .and_then(|b| b["remaining"].as_f64());
        Ok((remaining, call_balance))
    }

    fn route(&self, out: &Value) -> Check {
        let attempts = out["attempts"].as_array().ok_or("missing trace")?;
        if out["provider"] != self.provider
            || attempts.len() != 1
            || attempts[0]["provider"] != self.provider
            || attempts[0]["outcome"] != "success"
        {
            return Err("expected one successful call to the selected provider");
        }
        Ok(())
    }
}

async fn verify(provider: &str, key: &str, mock: Option<&wiremock::MockServer>) -> Check {
    let search_units = if provider == "firecrawl" { 2 } else { 1 };
    let dir = tempfile::tempdir().map_err(|_| "cannot isolate run")?;
    let mut cfg = format!(
        "[[account]]\nprovider='{provider}'\nkey_env='PROBE_KEY'\nquota={{kind='once',amount={}}}\n",
        search_units + 1
    );
    let (article, lookup_delay) = match mock {
        Some(server) => {
            cfg.push_str(&format!("base_url='{}'\n", server.uri()));
            ("https://93.184.216.34/wal.html", Duration::ZERO)
        }
        None => (ARTICLE, Duration::from_secs(8)),
    };
    std::fs::write(dir.path().join("probe.toml"), cfg).map_err(|_| "cannot write probe config")?;
    let probe = Probe {
        dir,
        key,
        provider,
        lookup_delay,
    };
    let (before, _) = probe.snapshot(0, 0).await?;
    // The owner must confirm the test budget independently. Stop on a
    // reported shortfall; an unavailable observation is not a zero balance.
    if before.is_some_and(|n| n <= 0.0 || (provider != "keenable" && n < (search_units + 1) as f64))
    {
        return Err("insufficient reported balance");
    }
    let search = probe
        .cli(&[
            "search",
            "SQLite write-ahead logging checkpoint",
            "-n",
            "3",
            "--provider",
            provider,
        ])
        .await?;
    probe.route(&search)?;
    let hits = search["results"].as_array().ok_or("missing results")?;
    if hits.len() != 3
        || hits.iter().any(|h| {
            let valid_url = h["url"]
                .as_str()
                .and_then(|s| url::Url::parse(s).ok())
                .is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host());
            !valid_url
                || ["title", "snippet"]
                    .iter()
                    .any(|k| h[k].as_str().is_none_or(|s| s.trim().is_empty()))
        })
    {
        return Err("expected three search results with titles, URLs and snippets");
    }
    eprintln!("search: passed");
    let (middle, search_balance) = probe.snapshot(1, search_units).await?;
    if middle.is_some_and(|n| n <= 0.0) || search_balance == Some(0) {
        return Err("no balance remaining for extraction");
    }
    let fetch = probe
        .cli(&["fetch", article, "--provider", provider])
        .await?;
    probe.route(&fetch)?;
    let page = &fetch["page"];
    let text = page["content"]
        .as_str()
        .ok_or("missing page text")?
        .to_ascii_lowercase();
    // A mismatched page can still cost credits. Finish the approved final
    // lookup before failing, without printing a potentially signed URL.
    let url_matches = page["url"]
        .as_str()
        .is_some_and(|url| matches_article(article, url));
    let text_matches = ["sqlite", "wal", "checkpoint"]
        .iter()
        .all(|term| text.contains(term));
    eprintln!("extraction: accepted URL={url_matches}, WAL text match={text_matches}");
    let (after, fetch_balance) = probe.snapshot(2, search_units + 1).await?;
    // Provider billing is diagnostic only. Report each observation separately
    // without logging account balances or treating missing data as a match.
    let report = |label: &str, matched: Option<bool>| {
        let result = match matched {
            Some(true) => "matched",
            Some(false) => "not reconciled",
            None => "unavailable",
        };
        eprintln!("billing (optional): {label}: {result}");
    };
    let debit = |start: Option<f64>, end: Option<f64>, units: u64| {
        start.zip(end).map(|(a, b)| {
            if provider == "keenable" {
                a > b
            } else {
                a - b == units as f64
            }
        })
    };
    report("search", debit(before, middle, search_units));
    report("extraction", debit(middle, after, 1));
    if provider == "keenable" {
        report(
            "one-credit page delta",
            search_balance
                .zip(fetch_balance)
                .map(|(a, b)| a.checked_sub(1) == Some(b)),
        );
    }
    if !url_matches || !text_matches {
        return Err("partial: SQLite WAL page URL or content did not match");
    }
    Ok(())
}

#[path = "live/mock.rs"]
mod mock;
