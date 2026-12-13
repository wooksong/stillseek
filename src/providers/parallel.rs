//! Parallel: POST /v1/search, `x-api-key`. Takes a list of short queries plus an
//! objective; results carry excerpts instead of a snippet.

use super::*;
use serde_json::json;

const BASE: &str = "https://api.parallel.ai";

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/v1/search", c.base(BASE)))
            .header("x-api-key", c.key)
            .json(&json!({
                "objective": r.query,
                "search_queries": [r.query],
                "mode": "fast",
                "advanced_settings": { "max_results": r.max_results },
            })),
    )
    .await?;
    let items = arr(&res.json, &["results"])
        .iter()
        .filter_map(|it| {
            let snippet = it
                .get("excerpts")
                .and_then(Value::as_array)
                .map(|x| {
                    x.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" … ")
                })
                .unwrap_or_default();
            Some(Hit {
                title: s(it, &["title"]),
                url: opt(it, &["url"])?,
                snippet,
                published: opt(it, &["publish_date"]),
                score: None,
            })
        })
        .collect();
    Ok(Out::new(items))
}
