//! Firecrawl v2: POST /v2/search and /v2/scrape, Bearer. Search costs 2 credits per 10 results.

use super::*;
use serde_json::json;

pub(super) const BASE: &str = "https://api.firecrawl.dev";

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/v2/search", c.base(BASE)))
            .bearer_auth(c.key)
            .json(&json!({ "query": r.query, "limit": r.max_results })),
    )
    .await?;
    Ok(Out::new(hits(
        arr(&res.json, &["data", "web"]),
        "title",
        "url",
        &["description", "markdown"],
        None,
        None,
    )))
}

pub async fn fetch(c: &Ctx<'_>, url: &str) -> Result<Out<Page>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/v2/scrape", c.base(BASE)))
            .bearer_auth(c.key)
            .json(&json!({ "url": url, "formats": ["markdown"], "onlyMainContent": true })),
    )
    .await?;
    let title = match res.json.pointer("/data/metadata/title") {
        Some(Value::String(t)) => Some(t.clone()),
        Some(Value::Array(a)) => a.first().and_then(Value::as_str).map(str::to_string),
        _ => None,
    };
    Ok(Out::new(Page {
        url: url.into(),
        title,
        content: s(&res.json, &["data", "markdown"]),
    }))
}
