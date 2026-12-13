//! Brave: GET /res/v1/web/search, `X-Subscription-Token`.
//! Quirks: a bad key is 422, monthly run-out is 429 QUOTA_LIMITED, and there is
//! reset delays follow the per-second, monthly order of the limit headers.

use super::*;
use crate::signal::{Signal, by_status};

const BASE: &str = "https://api.search.brave.com";

/// Monthly remaining from `X-RateLimit-Remaining: <per-second>, <monthly>`,
/// only when the plan has a monthly limit (second value of X-RateLimit-Limit > 0).
fn monthly_remaining(h: &HeaderMap) -> Option<u64> {
    let second = |name: &str| -> Option<u64> {
        h.get(name)?
            .to_str()
            .ok()?
            .split(',')
            .nth(1)?
            .trim()
            .parse()
            .ok()
    };
    (second("x-ratelimit-limit")? > 0)
        .then(|| second("x-ratelimit-remaining"))
        .flatten()
}

pub(super) fn reset_delay(headers: &HeaderMap, body: &str) -> Option<u64> {
    let value: Value = serde_json::from_str(body).ok()?;
    let index = match value.pointer("/error/code")?.as_str()? {
        "RATE_LIMITED" => 0,
        "QUOTA_LIMITED" if monthly_remaining(headers) == Some(0) => 1,
        _ => return None,
    };
    headers
        .get("x-ratelimit-reset")?
        .to_str()
        .ok()?
        .split(',')
        .nth(index)?
        .trim()
        .parse()
        .ok()
}

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let count = r.max_results.to_string();
    let res = send_with_reset(
        c.http
            .get(format!("{}/res/v1/web/search", c.base(BASE)))
            .header("X-Subscription-Token", c.key)
            .header("Accept", "application/json")
            .query(&[
                ("q", r.query.as_str()),
                ("count", count.as_str()),
                ("text_decorations", "false"),
            ]),
        true,
    )
    .await?;
    Ok(Out {
        items: hits(
            arr(&res.json, &["web", "results"]),
            "title",
            "url",
            &["description"],
            Some("page_age"),
            None,
        ),
        remaining: monthly_remaining(&res.headers),
    })
}

pub fn classify(e: &CallErr) -> Signal {
    let CallErr::Http {
        status,
        retry_after,
        body,
    } = e
    else {
        return crate::signal::default_classify(e);
    };
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    match s(&v, &["error", "code"]).as_str() {
        "SUBSCRIPTION_TOKEN_INVALID" | "SUBSCRIPTION_NOT_FOUND" => Signal::AuthFailed,
        "QUOTA_LIMITED" | "CREDIT_EXHAUSTED" | "USAGE_LIMIT_EXCEEDED" => {
            retry_after.map_or(Signal::Exhausted, Signal::ExhaustedFor)
        }
        _ => by_status(*status, *retry_after),
    }
}
