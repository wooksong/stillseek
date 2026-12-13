//! Exa: POST /search and /contents, `x-api-key`. 402 means credits or budget gone.

use super::*;
use serde_json::json;

const BASE: &str = "https://api.exa.ai";

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let res = send(
        c.http.post(format!("{}/search", c.base(BASE))).header("x-api-key", c.key)
            .json(&json!({ "query": r.query, "type": "auto", "numResults": r.max_results, "contents": { "highlights": true } })),
    )
    .await?;
    let items = arr(&res.json, &["results"])
        .iter()
        .filter_map(|it| {
            let snippet = it
                .get("highlights")
                .and_then(Value::as_array)
                .map(|h| {
                    h.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" … ")
                })
                .filter(|x| !x.is_empty())
                .or_else(|| opt(it, &["summary"]))
                .or_else(|| opt(it, &["text"]).map(|t| t.chars().take(300).collect()))
                .unwrap_or_default();
            Some(Hit {
                title: s(it, &["title"]),
                url: opt(it, &["url"])?,
                snippet,
                published: opt(it, &["publishedDate"]),
                score: None,
            })
        })
        .collect();
    Ok(Out::new(items))
}

pub async fn fetch(c: &Ctx<'_>, url: &str) -> Result<Out<Page>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/contents", c.base(BASE)))
            .header("x-api-key", c.key)
            .json(&json!({ "urls": [url], "text": true })),
    )
    .await?;
    let first = arr(&res.json, &["results"]).first();
    Ok(Out::new(Page {
        url: url.into(),
        title: first.and_then(|v| opt(v, &["title"])),
        content: first.map(|v| s(v, &["text"])).unwrap_or_default(),
    }))
}
