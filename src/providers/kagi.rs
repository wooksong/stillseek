//! Kagi Search API v1: POST /api/v1/search, Bearer. Paid only.
//! 429 covers both rate limit and spent balance; treated as a rest.

use super::*;
use serde_json::json;

const BASE: &str = "https://kagi.com";

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/api/v1/search", c.base(BASE)))
            .bearer_auth(c.key)
            .json(&json!({ "query": r.query, "limit": r.max_results })),
    )
    .await?;
    Ok(Out::new(hits(
        arr(&res.json, &["data", "search"]),
        "title",
        "url",
        &["snippet"],
        Some("time"),
        None,
    )))
}
