#![cfg(feature = "cli")]

mod support;
use serde_json::{Value, json};
use support::Fixture;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn config(server: &MockServer, provider: &str) -> String {
    format!(
        "[[account]]\nprovider='{provider}'\nkey='dummy'\nbase_url='{}'\nquota={{kind='once',amount=10}}\n",
        server.uri()
    )
}

#[tokio::test]
async fn explicit_refresh_is_scoped_and_never_rewrites_local_usage() {
    let server = MockServer::start().await;
    let cfg = [
        "tavily",
        "keenable",
        "firecrawl",
        "serpapi",
        "linkup",
        "brave",
    ]
    .map(|p| config(&server, p))
    .concat();
    let f = Fixture::new(&cfg);
    for (endpoint, body) in [
        (
            "/usage",
            json!({"key":{"limit":10,"usage":9},"account":{"plan_limit":1000,"plan_usage":200,"paygo_limit":12,"paygo_usage":2}}),
        ),
        (
            "/v1/billing",
            json!({"account":{"balance":{"available":{"amount":398.25,"currency":"usd"}}}}),
        ),
        (
            "/v2/team/credit-usage",
            json!({"data":{"remainingCredits":997,"billingPeriodEnd":"2027-01-05T12:00:00Z"}}),
        ),
        (
            "/account.json",
            json!({"api_key":"do-not-store","plan_searches_left":2,"total_searches_left":7,"plan_renewal_date":"2027-01-15"}),
        ),
        ("/v1/credits/balance", json!({"balance":1.75})),
    ] {
        let m = Mock::given(method("GET")).and(path(endpoint));
        let m = match endpoint {
            "/account.json" => m.and(query_param("api_key", "dummy")),
            "/v1/billing" => m.and(header("x-api-key", "dummy")),
            _ => m.and(header("authorization", "Bearer dummy")),
        };
        m.respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(2)
            .mount(&server)
            .await;
    }
    let mut client = f.mcp().await;
    client.call("pool_status", json!({}), true).await;
    assert!(server.received_requests().await.unwrap().is_empty());
    let cli = f.cli(&["status", "--refresh"], true).await;
    let server_rows = client
        .call("pool_status", json!({"refresh":true}), true)
        .await;
    for rows in [&cli, &server_rows["structuredContent"]["accounts"]] {
        assert!(!rows.to_string().contains("do-not-store"));
        for row in rows.as_array().unwrap() {
            assert_eq!(row["requests"], 0);
            assert_eq!(row["remaining"], 10);
            assert_eq!(row["used"], 0);
            let b = &row["balances"];
            if row["account"] == "brave:default" {
                assert_eq!(row["refresh"], "unsupported");
                assert_eq!(b, &json!([]));
                continue;
            }
            assert_eq!(row["refresh"], "updated");
            assert!(b[0]["observed_at"].is_string());
            assert_eq!(b[0]["source"], "provider_lookup");
            match row["account"].as_str().unwrap() {
                "tavily:default" => {
                    for (i, (scope, n)) in [("key", 1), ("plan", 800), ("paygo", 10)]
                        .into_iter()
                        .enumerate()
                    {
                        assert_eq!(b[i]["scope"], scope);
                        assert_eq!(b[i]["remaining"], n);
                    }
                }
                "keenable:default" => {
                    assert_eq!(b[0]["remaining"], 398.25);
                    assert_eq!(b[0]["unit"], "USD");
                }
                "firecrawl:default" => {
                    assert_eq!(b[0]["remaining"], 997);
                    assert!(b[0]["reset_at"].is_string());
                }
                "serpapi:default" => {
                    assert_eq!(b[0]["remaining"], 2);
                    assert_eq!(b[1]["remaining"], 7);
                    assert_eq!(b[0]["reset_at"], "2027-01-15");
                }
                "linkup:default" => assert_eq!(b[0]["remaining"], 1.75),
                _ => panic!("unexpected account"),
            }
        }
    }
    let cached = f.cli(&["status"], true).await;
    assert_eq!(
        cached,
        client.call("pool_status", json!({}), true).await["structuredContent"]["accounts"]
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 10);
    client.close().await;
}

#[tokio::test]
async fn failed_lookup_and_stale_zero_do_not_block_search_or_change_usage() {
    let server = MockServer::start().await;
    let f = Fixture::new(&config(&server, "keenable"));
    Mock::given(path("/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"url":"https://example.org","title":"ok"}],"usage":{"credits_remaining":0}
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/v1/billing"))
        .respond_with(ResponseTemplate::new(503).set_body_string("private"))
        .expect(1)
        .mount(&server)
        .await;
    f.cli(&["search", "wal"], true).await;
    let before = f.cli(&["status"], true).await;
    assert_eq!(before[0]["balances"][0]["remaining"], 0);
    assert_eq!(before[0]["remaining"], 9);
    let after = f.cli(&["status", "--refresh"], true).await;
    assert_eq!(after[0]["refresh"], "failed");
    assert!(!after.to_string().contains("private"));
    assert_eq!(before, f.cli(&["status"], true).await);
    let mut client = f.mcp().await;
    client
        .call("web_search", json!({"query":"wal"}), true)
        .await;
    let status: Value = f.cli(&["status"], true).await;
    assert_eq!(status[0]["requests"], 2);
    assert_eq!(status[0]["remaining"], 8);
    client.close().await;
}

#[tokio::test]
async fn a_valid_team_period_is_a_retry_hint_only_after_an_actual_rejection() {
    let server = MockServer::start().await;
    let f = Fixture::new(&config(&server, "firecrawl"));
    let end = (chrono::Utc::now() + chrono::Duration::days(3))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    Mock::given(path("/v2/team/credit-usage"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":{"remainingCredits":0,"billingPeriodEnd":end}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/v2/search"))
        .respond_with(ResponseTemplate::new(402))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        f.cli(&["status", "--refresh"], true).await[0]["status"],
        "ok"
    );
    let rejection = f.cli(&["search", "wal"], false).await;
    assert_eq!(rejection["attempts"][0]["outcome"], "failed");
    assert_eq!(f.cli(&["status"], true).await[0]["until"], end);
}
