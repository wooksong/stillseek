//! SearXNG, self-hosted: GET /search?format=json. The JSON format must be
//! enabled in the instance's settings.yml (`search.formats: [html, json]`).

use super::*;

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let base = c
        .base_url
        .unwrap_or("http://localhost:8888")
        .trim_end_matches('/');
    let res = send(
        c.http
            .get(format!("{base}/search"))
            .query(&[("q", r.query.as_str()), ("format", "json")]),
    )
    .await?;
    let mut h = hits(
        arr(&res.json, &["results"]),
        "title",
        "url",
        &["content"],
        Some("publishedDate"),
        Some("score"),
    );
    h.truncate(r.max_results);
    Ok(Out::new(h))
}
