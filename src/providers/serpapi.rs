//! SerpApi: GET /search?engine=google, key in the `api_key` query parameter.
//! 429 means either "out of searches" or "too fast"; only the message tells.

use super::*;
use crate::signal::{Signal, by_status};

pub(super) const BASE: &str = "https://serpapi.com";

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let res = send(c.http.get(format!("{}/search", c.base(BASE))).query(&[
        ("engine", "google"),
        ("q", r.query.as_str()),
        ("api_key", c.key),
    ]))
    .await?;
    let mut h = hits(
        arr(&res.json, &["organic_results"]),
        "title",
        "link",
        &["snippet"],
        Some("date"),
        None,
    );
    h.truncate(r.max_results);
    Ok(Out::new(h))
}

pub fn classify(e: &CallErr) -> Signal {
    match body_lc(e) {
        Some((429, b)) if b.contains("run out of searches") => Signal::Exhausted,
        Some((status, _)) => by_status(
            status,
            match e {
                CallErr::Http { retry_after, .. } => *retry_after,
                _ => None,
            },
        ),
        None => crate::signal::default_classify(e),
    }
}
