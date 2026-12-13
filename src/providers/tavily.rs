//! Tavily: POST /search and /extract, `Authorization: Bearer`.
//! Quota run-out is 432 (plan limit) or 433 (pay-as-you-go limit).

use super::*;
use crate::signal::{Signal, by_status};
use serde_json::json;

pub(super) const BASE: &str = "https://api.tavily.com";

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/search", c.base(BASE)))
            .bearer_auth(c.key)
            .json(
                &json!({ "query": r.query, "max_results": r.max_results, "search_depth": "basic" }),
            ),
    )
    .await?;
    Ok(Out::new(hits(
        arr(&res.json, &["results"]),
        "title",
        "url",
        &["content"],
        Some("published_date"),
        Some("score"),
    )))
}

pub async fn fetch(c: &Ctx<'_>, url: &str) -> Result<Out<Page>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/extract", c.base(BASE)))
            .bearer_auth(c.key)
            .json(&json!({ "urls": [url] })),
    )
    .await?;
    let first = arr(&res.json, &["results"]).first();
    Ok(Out::new(Page {
        url: first
            .and_then(|v| opt(v, &["url"]))
            .unwrap_or_else(|| url.into()),
        title: first.and_then(|v| opt(v, &["title"])),
        content: first.map(|v| s(v, &["raw_content"])).unwrap_or_default(),
    }))
}

pub fn classify(e: &CallErr) -> Signal {
    match e {
        CallErr::Http { status: 432, .. } => Signal::KeyExhausted,
        CallErr::Http { status: 433, .. } => Signal::Exhausted,
        CallErr::Http {
            status,
            retry_after,
            ..
        } => by_status(*status, *retry_after),
        _ => crate::signal::default_classify(e),
    }
}
