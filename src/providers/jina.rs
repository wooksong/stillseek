//! Jina: search at s.jina.ai, reader at r.jina.ai, Bearer, `Accept: application/json`.
//! Low balance shows up as 402 or as 403 with a balance message.

use super::*;
use serde_json::json;

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let num = r.max_results.to_string();
    let res = send(
        c.http
            .get(format!("{}/", c.base("https://s.jina.ai")))
            .bearer_auth(c.key)
            .header("Accept", "application/json")
            .header("X-Respond-With", "no-content")
            .query(&[("q", r.query.as_str()), ("num", num.as_str())]),
    )
    .await?;
    Ok(Out::new(hits(
        arr(&res.json, &["data"]),
        "title",
        "url",
        &["description", "content"],
        Some("publishedTime"),
        None,
    )))
}

pub async fn fetch(c: &Ctx<'_>, url: &str) -> Result<Out<Page>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/", c.base("https://r.jina.ai")))
            .bearer_auth(c.key)
            .header("Accept", "application/json")
            .json(&json!({ "url": url })),
    )
    .await?;
    Ok(Out::new(Page {
        url: opt(&res.json, &["data", "url"]).unwrap_or_else(|| url.into()),
        title: opt(&res.json, &["data", "title"]),
        content: s(&res.json, &["data", "content"]),
    }))
}

pub fn classify(e: &CallErr) -> crate::signal::Signal {
    use crate::signal::Signal;
    match body_lc(e) {
        Some((402 | 403, b)) if b.contains("balance") => Signal::Exhausted,
        Some((429, b)) => {
            let v: Value = serde_json::from_str(&b).unwrap_or(Value::Null);
            let header = match e {
                CallErr::Http { retry_after, .. } => *retry_after,
                _ => None,
            };
            Signal::RateLimited(header.or_else(|| v.get("retryafter").and_then(Value::as_u64)))
        }
        _ => crate::signal::default_classify(e),
    }
}
