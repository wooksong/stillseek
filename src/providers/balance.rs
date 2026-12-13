//! Explicit read-only lookups. Never persist arbitrary JSON or provider errors.
use super::*;
use crate::ledger::Balance;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Number;

pub fn supported(p: ProviderId) -> bool {
    matches!(
        p,
        ProviderId::Tavily
            | ProviderId::Keenable
            | ProviderId::Firecrawl
            | ProviderId::Linkup
            | ProviderId::Serpapi
    )
}

pub async fn lookup(p: ProviderId, c: &Ctx<'_>) -> Option<Vec<Balance>> {
    let get = |base, path: &str| c.http.get(format!("{}{path}", c.base(base)));
    let request = match p {
        ProviderId::Tavily => get(tavily::BASE, "/usage").bearer_auth(c.key),
        ProviderId::Keenable => get(keenable::BASE, "/v1/billing").header("X-API-Key", c.key),
        ProviderId::Firecrawl => get(firecrawl::BASE, "/v2/team/credit-usage").bearer_auth(c.key),
        ProviderId::Linkup => get(linkup::BASE, "/v1/credits/balance").bearer_auth(c.key),
        ProviderId::Serpapi => get(serpapi::BASE, "/account.json").query(&[("api_key", c.key)]),
        _ => return None,
    };
    let data = send(request).await.ok()?.json;
    parse(p, &data)
}

// Some APIs provide only a renewal date. Do not invent a timezone or a reset hour.
fn date(v: &Value) -> Option<String> {
    let date = v.as_str()?;
    if let Ok(d) = DateTime::parse_from_rfc3339(date) {
        return Some(d.to_rfc3339());
    }
    NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .map(|d| d.to_string())
}

fn parse(p: ProviderId, v: &Value) -> Option<Vec<Balance>> {
    let now = Utc::now().to_rfc3339();
    let mut out = vec![];
    let mut add = |scope: &str, unit: &str, remaining: Number, reset_at: Option<String>| {
        out.push(Balance {
            scope: scope.into(),
            unit: unit.into(),
            remaining,
            reset_at,
            source: "provider_lookup".into(),
            observed_at: now.clone(),
        });
    };
    match p {
        ProviderId::Tavily => {
            for (scope, data, prefix) in [
                ("key", &v["key"], ""),
                ("plan", &v["account"], "plan_"),
                ("paygo", &v["account"], "paygo_"),
            ] {
                if let (Some(limit), Some(used)) = (
                    data[format!("{prefix}limit")].as_u64(),
                    data[format!("{prefix}usage")].as_u64(),
                ) {
                    add(scope, "credits", limit.saturating_sub(used).into(), None);
                }
            }
        }
        ProviderId::Keenable => {
            let amount = &v["account"]["balance"]["available"];
            if !amount["currency"].as_str()?.eq_ignore_ascii_case("usd") {
                return None;
            }
            add(
                "organization",
                "USD",
                amount["amount"].as_number()?.clone(),
                None,
            );
        }
        ProviderId::Firecrawl => add(
            "team",
            "credits",
            v["data"]["remainingCredits"].as_number()?.clone(),
            date(&v["data"]["billingPeriodEnd"]),
        ),
        ProviderId::Linkup => add(
            "account",
            "credits",
            v["balance"].as_number()?.clone(),
            None,
        ),
        ProviderId::Serpapi => {
            for (scope, name) in [
                ("plan", "plan_searches_left"),
                ("account", "total_searches_left"),
            ] {
                if let Some(n) = v[name].as_u64() {
                    add(scope, "searches", n.into(), date(&v["plan_renewal_date"]));
                }
            }
        }
        _ => return None,
    }
    (!out.is_empty()).then_some(out)
}
