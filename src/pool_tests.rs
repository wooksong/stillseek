//! Failover tests against mock provider servers (wiremock).

use crate::config::parse;
use crate::input::{FetchArgs, SearchArgs};
use crate::ledger::{Ledger, Status};
use crate::pool::Pool;
fn op() -> crate::operation::Operation {
    crate::operation::Operation::new(90, Default::default())
}
use chrono::Utc;
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn pool(cfg: &str) -> Pool {
    Pool::new(parse(cfg).unwrap(), Ledger::in_memory().unwrap(), true).unwrap()
}

fn args(q: &str) -> SearchArgs {
    SearchArgs {
        query: q.into(),
        ..Default::default()
    }
}

fn tavily_hits() -> serde_json::Value {
    json!({ "results": [ { "title": "Rust", "url": "https://www.rust-lang.org/", "content": "A language", "score": 0.9 } ] })
}

async fn searxng_ok(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [ { "title": "From SearXNG", "url": "https://example.org/a", "content": "fallback" } ]
        })))
        .mount(server)
        .await;
}

fn cfg_two_tavily_and_searxng(t: &str, sx: &str) -> String {
    format!(
        r#"
        [[account]]
        provider = "tavily"
        label = "a"
        key = "ka"
        base_url = "{t}"
        quota = {{ kind = "monthly", amount = 1000 }}

        [[account]]
        provider = "tavily"
        label = "b"
        key = "kb"
        base_url = "{t}"
        quota = {{ kind = "monthly", amount = 10 }}

        [[account]]
        provider = "searxng"
        base_url = "{sx}"
        "#
    )
}

#[tokio::test]
async fn exhausted_key_moves_to_next_account_of_same_provider() {
    let t = MockServer::start().await;
    let sx = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer ka"))
        .respond_with(
            ResponseTemplate::new(432).set_body_json(json!({"detail": {"error": "plan limit"}})),
        )
        .mount(&t)
        .await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer kb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tavily_hits()))
        .mount(&t)
        .await;
    let p = pool(&cfg_two_tavily_and_searxng(&t.uri(), &sx.uri()));

    let out = p.search(&args("rust"), &op()).await.unwrap();
    assert_eq!(out.account, "tavily:b");
    assert_eq!(out.results[0].url, "https://www.rust-lang.org/");
    // a is tried first: more quota left (1000 vs 10), same tier.
    assert_eq!(out.attempts[0].account, "tavily:a");
    assert_eq!(
        json!(out.attempts[0]),
        json!({
            "provider": "tavily", "account": "tavily:a", "outcome": "failed",
            "reason": "quota_exhausted", "source": "provider_response", "http_status": 432
        })
    );

    let a = &p.accounts[0];
    let st = p.ledger.state(&a.id, &a.quota, Utc::now()).unwrap();
    assert_eq!(p.status().unwrap()[0].status, "exhausted");
    assert_eq!(st.used, 0, "an unbilled call is refunded");

    // Second search skips the exhausted account without calling it.
    let out = p.search(&args("rust"), &op()).await.unwrap();
    let skip = json!(out.attempts[0]);
    assert_eq!(skip["outcome"], "skipped");
    assert_eq!(skip["reason"], "quota_exhausted");
    assert_eq!(skip["source"], "cached_state");
    assert!(skip["until"].is_string());
    assert_eq!(t.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn empty_results_skip_the_whole_provider() {
    let t = MockServer::start().await;
    let sx = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
        .expect(1) // tavily:b must not be asked the same question
        .mount(&t)
        .await;
    searxng_ok(&sx).await;
    let p = pool(&cfg_two_tavily_and_searxng(&t.uri(), &sx.uri()));

    let out = p.search(&args("nothing here"), &op()).await.unwrap();
    assert_eq!(out.provider, "searxng");
    let trace = json!(out.attempts);
    assert_eq!(trace[0]["outcome"], "empty");
    assert_eq!(trace[1]["reason"], "provider_skipped");
    assert_eq!(trace[2]["outcome"], "success");
}

#[tokio::test]
async fn server_error_skips_provider_and_rate_limit_cools_account() {
    let t = MockServer::start().await;
    let sx = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer ka"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .mount(&t)
        .await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer kb"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&t)
        .await;
    searxng_ok(&sx).await;
    let p = pool(&cfg_two_tavily_and_searxng(&t.uri(), &sx.uri()));

    let out = p.search(&args("q"), &op()).await.unwrap();
    assert_eq!(out.provider, "searxng");
    let a = &p.accounts[0];
    let st = p.ledger.state(&a.id, &a.quota, Utc::now()).unwrap();
    let trace = json!(out.attempts);
    assert_eq!(trace[0]["reason"], "rate_limited");
    assert_eq!(trace[0]["http_status"], 429);
    assert_eq!(trace[1]["reason"], "provider_error");
    assert_eq!(trace[1]["http_status"], 503);
    assert_eq!(st.status, Status::Cooldown);
    assert!(st.until.unwrap() >= Utc::now().timestamp() + 100);
}

#[tokio::test]
async fn bad_request_stops_and_bad_key_disables() {
    let t = MockServer::start().await;
    let sx = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer ka"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&t)
        .await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer kb"))
        .respond_with(ResponseTemplate::new(400).set_body_string("query too long"))
        .mount(&t)
        .await;
    searxng_ok(&sx).await;
    let p = pool(&cfg_two_tavily_and_searxng(&t.uri(), &sx.uri()));

    let err = p.search(&args("q"), &op()).await.unwrap_err();
    assert_eq!(json!(err.attempts[1])["http_status"], 400);
    assert_eq!(json!(err.attempts[1])["reason"], "request_rejected");
    assert!(
        !json!(err).to_string().contains("query too long"),
        "no raw provider body"
    );
    assert_eq!(
        sx.received_requests().await.unwrap().len(),
        0,
        "stop means stop"
    );
    assert_eq!(p.status().unwrap()[0].status, "disabled");
}

#[tokio::test]
async fn one_firecrawl_credit_skips_search_but_still_allows_fetch() {
    let server = MockServer::start().await;
    let p = pool(&format!(
        r#"
        [[account]]
        provider = "firecrawl"
        key = "unused"
        base_url = "{}"
        quota = {{ kind = "once", amount = 1 }}
    "#,
        server.uri()
    ));
    let err = p.search(&args("rust"), &op()).await.unwrap_err();
    assert_eq!(
        json!(err.attempts[0]),
        json!({
            "provider": "firecrawl", "account": "firecrawl:default", "outcome": "skipped",
            "reason": "insufficient_credits", "required": 2, "remaining": 1, "source": "local_estimate"
        })
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(p.status().unwrap()[0].status, "ok");

    Mock::given(method("POST"))
        .and(path("/v2/scrape"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "data": {"markdown": "single page"}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let out = p
        .fetch(
            &FetchArgs {
                url: "https://93.184.216.34/".into(),
                max_chars: None,
                provider: None,
            },
            &op(),
        )
        .await
        .unwrap();
    assert_eq!(out.provider, "firecrawl");
    assert_eq!(out.page.content, "single page");
    let rows = p.status().unwrap();
    assert_eq!(rows[0].remaining, Some(0));
    assert_eq!(rows[0].requests, 1);
    assert_eq!(
        json!(rows[0])["estimated_cost"],
        json!({"amount":1,"unit":"credits","source":"local_estimate"})
    );
}

#[tokio::test]
async fn domain_filter_and_provider_pin() {
    let t = MockServer::start().await;
    let sx = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(tavily_hits()))
        .mount(&t)
        .await;
    searxng_ok(&sx).await;
    let p = pool(&cfg_two_tavily_and_searxng(&t.uri(), &sx.uri()));

    let mut a = args("q");
    a.include_domains = Some(vec!["example.org".into()]);
    let out = p.search(&a, &op()).await.unwrap();
    assert_eq!(
        out.provider, "searxng",
        "tavily's hit is filtered out, so it counts as empty"
    );

    let mut a = args("q");
    a.provider = Some("searxng".into());
    let out = p.search(&a, &op()).await.unwrap();
    assert_eq!(out.attempts.len(), 1);
}
