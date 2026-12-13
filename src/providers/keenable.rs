//! Keenable: POST /v1/search and /v1/fetch, `X-API-Key`. Errors carry `type`/`code`
//! in a flat body. Search reports usage at the top level, fetch per page.

use super::*;
use crate::signal::{Signal, by_status};
use serde_json::json;

pub(super) const BASE: &str = "https://api.keenable.ai";

fn remaining(v: &Value) -> Option<u64> {
    v.get("usage")?
        .get("credits_remaining")?
        .as_f64()
        .map(|x| x.max(0.0) as u64)
}

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/v1/search", c.base(BASE)))
            .header("X-API-Key", c.key)
            .json(&json!({ "query": r.query, "max_results": r.max_results })),
    )
    .await?;
    Ok(Out {
        items: hits(
            arr(&res.json, &["results"]),
            "title",
            "url",
            &["snippet"],
            Some("published_at"),
            None,
        ),
        remaining: remaining(&res.json),
    })
}

pub async fn fetch(c: &Ctx<'_>, url: &str) -> Result<Out<Page>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/v1/fetch", c.base(BASE)))
            .header("X-API-Key", c.key)
            .json(&json!({ "urls": [url] })),
    )
    .await?;
    let first = arr(&res.json, &["results"]).first();
    if let Some(err) = first.and_then(|v| v.get("error")).filter(|e| !e.is_null()) {
        // Per-URL failure comes back as HTTP 200.
        let status = err.get("status").and_then(Value::as_u64).unwrap_or(502) as u16;
        return Err(CallErr::Http {
            status,
            retry_after: None,
            body: json!({"target_error": true}).to_string(),
        });
    }
    Ok(Out {
        items: Page {
            // A missing page identity must not look like a verified URL match.
            url: match first {
                Some(page) => opt(page, &["url"]).ok_or(CallErr::Decode)?,
                None => url.into(), // an empty result, never returned to the caller
            },
            title: first.and_then(|v| opt(v, &["title"])),
            content: first.map(|v| s(v, &["content"])).unwrap_or_default(),
        },
        remaining: first.and_then(remaining).or_else(|| remaining(&res.json)),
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
    let code = s(&v, &["code"]);
    match (*status, s(&v, &["type"]).as_str()) {
        _ if v.get("target_error") == Some(&Value::Bool(true)) || v["type"] == "target_error" => {
            Signal::Transient
        }
        _ if code == "invalid_api_key" => Signal::AuthFailed,
        (402, _) if code == "insufficient_credits" => Signal::TopUpRequired,
        (402, _) => Signal::Exhausted,
        (_, "authentication_error") => Signal::AuthFailed,
        (429, _) if code == "public_domain_requires_api_key" => Signal::ClientError,
        (429, _) => Signal::RateLimited(
            retry_after.or_else(|| v.get("retry_after_seconds").and_then(Value::as_u64)),
        ),
        (422, _) if code == "search_failed_upstream" => Signal::Transient,
        _ => by_status(*status, *retry_after),
    }
}
