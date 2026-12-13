//! Each adapter against a mock of its documented contract (provider-specs, 2026-12).

use crate::providers::{Ctx, ProviderId, SearchReq};
use crate::signal::Signal;
use serde_json::json;
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn req() -> SearchReq {
    SearchReq {
        query: "rust tokio".into(),
        max_results: 3,
    }
}

async fn run(
    p: ProviderId,
    server: &MockServer,
    key: &str,
) -> Result<crate::providers::Out<Vec<crate::providers::Hit>>, crate::signal::CallErr> {
    let http = reqwest::Client::new();
    let base = server.uri();
    let ctx = Ctx {
        http: &http,
        key,
        base_url: Some(&base),
    };
    p.search(&ctx, &req()).await
}

fn ok(body: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

#[tokio::test]
async fn keenable_search_reads_credits_and_classifies_billing() {
    let m = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v1/search")).and(header("x-api-key", "k"))
        .and(body_partial_json(json!({"query": "rust tokio", "max_results": 3})))
        .respond_with(ok(json!({
            "results": [{"title": "Tokio", "url": "https://tokio.rs", "snippet": "runtime", "published_at": "2026-11-01T00:00:00Z"}],
            "usage": {"credits_remaining": 99_998}
        })))
        .mount(&m).await;
    let out = run(ProviderId::Keenable, &m, "k").await.unwrap();
    assert_eq!(out.items[0].url, "https://tokio.rs");
    assert_eq!(out.remaining, Some(99_998));

    let e = crate::signal::CallErr::Http {
        status: 402,
        retry_after: None,
        body: r#"{"type":"billing_error","code":"insufficient_credits"}"#.into(),
    };
    assert_eq!(ProviderId::Keenable.classify(&e), Signal::TopUpRequired);
    let e = crate::signal::CallErr::Http {
        status: 429,
        retry_after: None,
        body: r#"{"type":"rate_limit_error","retry_after_seconds":7}"#.into(),
    };
    assert_eq!(
        ProviderId::Keenable.classify(&e),
        Signal::RateLimited(Some(7))
    );
}

#[tokio::test]
async fn keenable_fetch_reads_the_pages_credit_balance() {
    let m = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/fetch"))
        .respond_with(ok(json!({
            "results": [{
                "url": "https://x.test/", "content": "page text",
                "usage": {"credits_remaining": 42}
            }]
        })))
        .mount(&m)
        .await;
    let http = reqwest::Client::new();
    let base = m.uri();
    let ctx = Ctx {
        http: &http,
        key: "k",
        base_url: Some(&base),
    };
    let out = ProviderId::Keenable
        .fetch(&ctx, "https://x.test/")
        .await
        .unwrap();
    assert_eq!(out.items.content, "page text");
    assert_eq!(out.remaining, Some(42));
}

#[tokio::test]
async fn keenable_fetch_turns_per_url_error_into_failure() {
    let m = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v1/fetch"))
        .respond_with(ok(json!({"results": [{"url": "https://x.test", "error": {"status": 404, "code": "not_found"}}]})))
        .mount(&m).await;
    let http = reqwest::Client::new();
    let base = m.uri();
    let ctx = Ctx {
        http: &http,
        key: "k",
        base_url: Some(&base),
    };
    let err = ProviderId::Keenable
        .fetch(&ctx, "https://x.test")
        .await
        .err()
        .unwrap();
    assert!(matches!(
        err,
        crate::signal::CallErr::Http { status: 404, .. }
    ));
}

#[tokio::test]
async fn exa_uses_highlights_as_snippet() {
    let m = MockServer::start().await;
    Mock::given(method("POST")).and(path("/search")).and(header("x-api-key", "k"))
        .and(body_partial_json(json!({"numResults": 3})))
        .respond_with(ok(json!({"results": [{"title": "T", "url": "https://a.test", "highlights": ["one", "two"], "publishedDate": "2026-01-01"}]})))
        .mount(&m).await;
    let out = run(ProviderId::Exa, &m, "k").await.unwrap();
    assert_eq!(out.items[0].snippet, "one … two");
}

#[tokio::test]
async fn brave_quirks() {
    let m = MockServer::start().await;
    Mock::given(method("GET")).and(path("/res/v1/web/search")).and(header("x-subscription-token", "k"))
        .and(query_param("q", "rust tokio")).and(query_param("count", "3"))
        .respond_with(ok(json!({"web": {"results": [{"title": "T", "url": "https://b.test", "description": "d"}]}}))
            .insert_header("x-ratelimit-limit", "1, 2000")
            .insert_header("x-ratelimit-remaining", "0, 1234"))
        .mount(&m).await;
    let out = run(ProviderId::Brave, &m, "k").await.unwrap();
    assert_eq!(out.items[0].snippet, "d");
    assert_eq!(
        out.remaining,
        Some(1234),
        "monthly value, the second of the pair"
    );

    let quota = r#"{"type":"ErrorResponse","error":{"code":"QUOTA_LIMITED","status":429}}"#;
    let bad_key =
        r#"{"type":"ErrorResponse","error":{"code":"SUBSCRIPTION_TOKEN_INVALID","status":422}}"#;
    let e = |status, body: &str| crate::signal::CallErr::Http {
        status,
        retry_after: None,
        body: body.into(),
    };
    assert_eq!(
        ProviderId::Brave.classify(&e(429, quota)),
        Signal::Exhausted
    );
    assert_eq!(
        ProviderId::Brave.classify(&e(422, bad_key)),
        Signal::AuthFailed
    );
}

#[tokio::test]
async fn brave_rate_limit_wait_comes_from_reset_header() {
    let m = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/res/v1/web/search"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("x-ratelimit-reset", "3, 1419704")
                .set_body_json(json!({"error": {"code": "RATE_LIMITED"}})),
        )
        .mount(&m)
        .await;
    let err = run(ProviderId::Brave, &m, "k").await.err().unwrap();
    assert_eq!(
        ProviderId::Brave.classify(&err),
        Signal::RateLimited(Some(3))
    );
}

#[tokio::test]
async fn serper_reads_organic() {
    let m = MockServer::start().await;
    Mock::given(method("POST")).and(path("/search")).and(header("x-api-key", "k"))
        .respond_with(ok(json!({"organic": [{"title": "T", "link": "https://s.test", "snippet": "x", "position": 1}]})))
        .mount(&m).await;
    assert_eq!(
        run(ProviderId::Serper, &m, "k").await.unwrap().items[0].url,
        "https://s.test"
    );
}

#[tokio::test]
async fn serpapi_key_in_query_and_runout_text() {
    let m = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("api_key", "k"))
        .and(query_param("engine", "google"))
        .respond_with(ok(
            json!({"organic_results": [{"title": "T", "link": "https://g.test", "snippet": "x"}]}),
        ))
        .mount(&m)
        .await;
    assert_eq!(
        run(ProviderId::Serpapi, &m, "k").await.unwrap().items.len(),
        1
    );

    let e = |b: &str| crate::signal::CallErr::Http {
        status: 429,
        retry_after: None,
        body: b.into(),
    };
    assert_eq!(
        ProviderId::Serpapi.classify(&e(r#"{"error":"Your account has run out of searches."}"#)),
        Signal::Exhausted
    );
    assert_eq!(
        ProviderId::Serpapi.classify(&e(r#"{"error":"hourly throughput"}"#)),
        Signal::RateLimited(None)
    );
}

#[tokio::test]
async fn linkup_keeps_text_results_and_no_results_is_empty() {
    let m = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(header("authorization", "Bearer k"))
        .and(body_partial_json(
            json!({"outputType": "searchResults", "q": "rust tokio"}),
        ))
        .respond_with(ok(json!({"results": [
            {"type": "text", "name": "T", "url": "https://l.test", "content": "c"},
            {"type": "image", "name": "I", "url": "https://l.test/i.png"}
        ]})))
        .mount(&m)
        .await;
    assert_eq!(
        run(ProviderId::Linkup, &m, "k").await.unwrap().items.len(),
        1
    );

    let m2 = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({"error": {"message": "No results found"}})),
        )
        .mount(&m2)
        .await;
    assert!(
        run(ProviderId::Linkup, &m2, "k")
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn jina_search_and_balance() {
    let m = MockServer::start().await;
    Mock::given(method("GET")).and(path("/")).and(header("accept", "application/json")).and(query_param("q", "rust tokio"))
        .respond_with(ok(json!({"code": 200, "data": [{"title": "T", "url": "https://j.test", "description": "d"}]})))
        .mount(&m).await;
    assert_eq!(
        run(ProviderId::Jina, &m, "k").await.unwrap().items[0].snippet,
        "d"
    );
    let e = crate::signal::CallErr::Http {
        status: 403,
        retry_after: None,
        body: "Insufficient balance".into(),
    };
    assert_eq!(ProviderId::Jina.classify(&e), Signal::Exhausted);
}

#[tokio::test]
async fn firecrawl_reads_data_web_and_scrape_title_array() {
    let m = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v2/search")).and(header("authorization", "Bearer k"))
        .respond_with(ok(json!({"success": true, "data": {"web": [{"title": "T", "url": "https://f.test", "description": "d"}]}})))
        .mount(&m).await;
    Mock::given(method("POST"))
        .and(path("/v2/scrape"))
        .respond_with(ok(
            json!({"data": {"markdown": "# Hi", "metadata": {"title": ["Page"]}}}),
        ))
        .mount(&m)
        .await;
    assert_eq!(
        run(ProviderId::Firecrawl, &m, "k")
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let http = reqwest::Client::new();
    let base = m.uri();
    let ctx = Ctx {
        http: &http,
        key: "k",
        base_url: Some(&base),
    };
    let page = ProviderId::Firecrawl
        .fetch(&ctx, "https://f.test")
        .await
        .ok()
        .unwrap()
        .items;
    assert_eq!(
        (page.title.as_deref(), page.content.as_str()),
        (Some("Page"), "# Hi")
    );
}

#[tokio::test]
async fn parallel_joins_excerpts() {
    let m = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/search"))
        .and(header("x-api-key", "k"))
        .and(body_partial_json(json!({"search_queries": ["rust tokio"]})))
        .respond_with(ok(
            json!({"results": [{"url": "https://p.test", "title": null, "excerpts": ["a", "b"]}]}),
        ))
        .mount(&m)
        .await;
    let out = run(ProviderId::Parallel, &m, "k").await.unwrap();
    assert_eq!(
        (out.items[0].title.as_str(), out.items[0].snippet.as_str()),
        ("", "a … b")
    );
}

#[tokio::test]
async fn kagi_reads_data_search() {
    let m = MockServer::start().await;
    Mock::given(method("POST")).and(path("/api/v1/search")).and(header("authorization", "Bearer k"))
        .respond_with(ok(json!({"meta": {}, "data": {"search": [{"title": "T", "url": "https://k.test", "snippet": "s"}]}})))
        .mount(&m).await;
    assert_eq!(
        run(ProviderId::Kagi, &m, "k").await.unwrap().items[0].url,
        "https://k.test"
    );
}

#[tokio::test]
async fn tavily_extract_and_classify() {
    let m = MockServer::start().await;
    Mock::given(method("POST")).and(path("/extract")).and(body_partial_json(json!({"urls": ["https://t.test"]})))
        .respond_with(ok(json!({"results": [{"url": "https://t.test", "raw_content": "body"}], "failed_results": []})))
        .mount(&m).await;
    let http = reqwest::Client::new();
    let base = m.uri();
    let ctx = Ctx {
        http: &http,
        key: "k",
        base_url: Some(&base),
    };
    assert_eq!(
        ProviderId::Tavily
            .fetch(&ctx, "https://t.test")
            .await
            .ok()
            .unwrap()
            .items
            .content,
        "body"
    );
    let e = crate::signal::CallErr::Http {
        status: 433,
        retry_after: None,
        body: String::new(),
    };
    assert_eq!(ProviderId::Tavily.classify(&e), Signal::Exhausted);
}

#[tokio::test]
async fn ambiguous_denials_and_foreign_reset_units_do_not_disable_accounts() {
    for status in [403, 429] {
        let m = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(status).insert_header("x-ratelimit-reset", "1893456000"),
            )
            .mount(&m)
            .await;
        let err = run(ProviderId::Tavily, &m, "dummy").await.err().unwrap();
        assert_eq!(
            ProviderId::Tavily.classify(&err),
            if status == 403 {
                Signal::AccessDenied
            } else {
                Signal::RateLimited(None)
            }
        );
    }
}

#[tokio::test]
async fn brave_uses_the_monthly_window_only_for_a_confirmed_monthly_limit() {
    for (limit, expected) in [
        ("1, 1000", Signal::ExhaustedFor(6000)),
        ("1, 0", Signal::Exhausted),
    ] {
        let m = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("x-ratelimit-limit", limit)
                    .insert_header("x-ratelimit-remaining", "0, 0")
                    .insert_header("x-ratelimit-reset", "1, 6000")
                    .set_body_json(json!({"error":{"code":"QUOTA_LIMITED"}})),
            )
            .mount(&m)
            .await;
        let err = run(ProviderId::Brave, &m, "dummy").await.err().unwrap();
        assert_eq!(ProviderId::Brave.classify(&err), expected);
    }
}

#[test]
fn ambiguous_429_reports_the_limit_without_claiming_to_know_its_cause() {
    for p in [ProviderId::Linkup, ProviderId::Kagi] {
        assert_eq!(
            p.classify(&crate::signal::CallErr::Http {
                status: 429,
                retry_after: Some(10),
                body: String::new()
            }),
            Signal::Limited(Some(10))
        );
    }
}

#[tokio::test]
async fn oversized_success_is_not_a_result_and_errors_keep_their_status() {
    for status in [200, 401] {
        let m = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_string(" ".repeat(crate::body::MAX_BYTES + 1) + "{}"),
            )
            .mount(&m)
            .await;
        let err = run(ProviderId::Brave, &m, "dummy").await.err().unwrap();
        match err {
            crate::signal::CallErr::Decode => assert_eq!(status, 200),
            crate::signal::CallErr::Http {
                status: 401, body, ..
            } => assert_eq!(body.len(), 2000),
            _ => panic!("unexpected classification"),
        }
    }
}

#[tokio::test]
async fn extraction_does_not_claim_a_match_when_the_provider_returns_a_different_page() {
    let server = MockServer::start().await;
    let http = reqwest::Client::new();
    let base = server.uri();
    let ctx = Ctx {
        http: &http,
        key: "dummy",
        base_url: Some(&base),
    };
    Mock::given(path("/extract"))
        .respond_with(ok(
            json!({"results":[{"url":"https://final.example/","raw_content":"text"}]}),
        ))
        .mount(&server)
        .await;
    Mock::given(path("/v1/fetch"))
        .respond_with(ok(json!({"results":[{"content":"text"}]})))
        .mount(&server)
        .await;
    let initial = "https://initial.example/";
    let page = ProviderId::Tavily.fetch(&ctx, initial).await.unwrap().items;
    assert_eq!(page.url, "https://final.example/");
    assert!(matches!(
        ProviderId::Keenable.fetch(&ctx, initial).await,
        Err(crate::signal::CallErr::Decode)
    ));
}
