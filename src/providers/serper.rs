//! Serper: POST <https://google.serper.dev/search>, `X-API-KEY`. Google results.
//! Error codes are not publicly documented; the default status rules apply.

use super::*;
use serde_json::json;

const BASE: &str = "https://google.serper.dev";

pub async fn search(c: &Ctx<'_>, r: &SearchReq) -> Result<Out<Vec<Hit>>, CallErr> {
    let res = send(
        c.http
            .post(format!("{}/search", c.base(BASE)))
            .header("X-API-KEY", c.key)
            .json(&json!({ "q": r.query, "num": r.max_results })),
    )
    .await?;
    let mut h = hits(
        arr(&res.json, &["organic"]),
        "title",
        "link",
        &["snippet"],
        Some("date"),
        None,
    );
    h.truncate(r.max_results);
    Ok(Out::new(h))
}
