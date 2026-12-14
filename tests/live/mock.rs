use super::*;
use serde_json::json;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

#[test]
fn only_an_explicit_budget_selects_one_provider() {
    for value in [
        "",
        "all",
        "tavily",
        "exa:1-search:1-fetch:3-lookups",
        "tavily:1-search:1-fetch:4-lookups",
    ] {
        assert!(approved(value).is_err());
    }
    assert_eq!(
        approved("keenable:1-search:1-fetch:3-lookups"),
        Ok("keenable")
    );
}

const PAGE: &str = "https://93.184.216.34/wal.html";

async fn rehearse(provider: &str, stale: bool, returned_url: &str) -> Check {
    let server = MockServer::start().await;
    let (usage, search, fetch) = match provider {
        "tavily" => ("/usage", "/search", "/extract"),
        "keenable" => ("/v1/billing", "/v1/search", "/v1/fetch"),
        "firecrawl" => ("/v2/team/credit-usage", "/v2/search", "/v2/scrape"),
        _ => unreachable!(),
    };
    for step in 0..3 {
        let n = if stale { 0 } else { step };
        let response = match provider {
            "tavily" => json!({"account":{"plan_limit":50,"plan_usage":n}}),
            "keenable" => {
                json!({"account":{"balance":{"available":{"amount":1.0-0.004*(n as f64),"currency":"USD"}}}})
            }
            _ => json!({"data":{"remainingCredits":([50,48,47][n])}}),
        };
        Mock::given(path(usage))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
    let hits = vec![
        json!({"title":"SQLite","url":"https://example.org/","snippet":"wal","description":"wal","content":"wal"});
        3
    ];
    let text = "SQLite: WAL mode and checkpoint";
    let search_body = json!({"results":hits,"data":{"web":hits},"usage":{"credits_remaining":249}});
    let page_body = json!({
        "results":[{"url":returned_url,"content":text,"raw_content":text,"usage":{"credits_remaining":248}}],
        "data":{"markdown":text}
    });
    for (endpoint, body) in [(search, search_body), (fetch, page_body)] {
        Mock::given(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
    }
    let result = verify(provider, "demo-key", Some(&server)).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 5);
    result
}

#[tokio::test]
async fn offline_rehearsal_exercises_all_p0_checks() {
    for p in ["tavily", "keenable", "firecrawl"] {
        rehearse(p, false, PAGE).await.unwrap();
    }
}

#[tokio::test]
async fn mismatched_page_still_checks_billing_but_cannot_pass() {
    assert_eq!(
        rehearse("keenable", false, "https://example.org/other").await,
        Err("partial: SQLite WAL page URL or content did not match")
    );
}

#[tokio::test]
async fn delayed_billing_is_not_verified() {
    assert!(
        rehearse("tavily", true, PAGE)
            .await
            .unwrap_err()
            .starts_with("partial:")
    );
}
