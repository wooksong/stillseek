//! Linkup: POST /v1/search with outputType=searchResults, Bearer.
//! 429 covers both "out of credit" and "too many requests"; treated as a rest.
//! "No results" is a 400, which we turn into an empty answer.

use super::*;
use serde_json::json;

pub(super) const BASE: &str = "https://api.linkup.so";

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let sent = send(
        c.http.post(format!("{}/v1/search", c.base(BASE))).bearer_auth(c.key)
            .json(&json!({ "q": r.query, "depth": "fast", "outputType": "searchResults", "maxResults": r.max_results })),
    )
    .await;
    let res = match sent {
        Err(CallErr::Http {
            status: 400, body, ..
        }) if body.to_ascii_lowercase().contains("no result") => {
            return Ok(Out::new(vec![]));
        }
        other => other?,
    };
    let text_only: Vec<Value> = arr(&res.json, &["results"])
        .iter()
        .filter(|v| {
            v.get("type")
                .and_then(Value::as_str)
                .is_none_or(|t| t == "text")
        })
        .cloned()
        .collect();
    Ok(Out::new(hits(
        &text_only,
        "name",
        "url",
        &["content"],
        Some("publishedAt"),
        None,
    )))
}
