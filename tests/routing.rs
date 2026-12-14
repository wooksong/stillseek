#![cfg(feature = "cli")]

mod support;

use serde_json::{Value, json};
use support::Fixture;
use wiremock::matchers::{body_partial_json, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const QUERY: &str = "sqlite WAL + 체크포인트";

fn config(server: &MockServer) -> String {
    format!(
        r#"
        [[account]]
        provider = "tavily"
        key = "first"
        tier = 1
        quota = {{ kind = "monthly", amount = 1000 }}
        base_url = "{base}"

        [[account]]
        provider = "keenable"
        key = "second"
        tier = 2
        base_url = "{base}"

        [[account]]
        provider = "brave"
        key = "third"
        tier = 3
        base_url = "{base}"
    "#,
        base = server.uri()
    )
}

async fn fallback(server: &MockServer) {
    Mock::given(path("/v1/search"))
        .and(body_partial_json(json!({"query":QUERY})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"title":"SQLite", "url":"https://example.org/", "snippet":"Checkpoint"}]
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn rust_cli_and_a_running_mcp_server_share_exhaustion_and_recovery() {
    use stillseek::{Keenable, Outcome, SkipReason, StillSeek, Tavily};

    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .and(body_partial_json(json!({"query":QUERY})))
        .respond_with(ResponseTemplate::new(432))
        .expect(2)
        .mount(&server)
        .await;
    fallback(&server).await;
    let fixture = Fixture::new(&config(&server));
    let mut mcp = fixture.mcp().await;
    let client = StillSeek::builder()
        .config(fixture.0.path().join("config.toml"))
        .ledger(fixture.0.path().join("ledger.db"))
        .providers(Tavily::new().or_else(Keenable::new()))
        .build()
        .unwrap();
    let initial = client.search(QUERY).await.unwrap();
    assert!(matches!(
        initial.attempts[0].outcome,
        Outcome::Failed {
            http_status: Some(432),
            ..
        }
    ));

    let via_cli = fixture.cli(&["search", QUERY], true).await;
    let via_mcp = mcp.call("web_search", json!({"query":QUERY}), true).await;
    assert_eq!(via_cli, via_mcp["structuredContent"]);
    assert_eq!(via_cli["attempts"][0]["outcome"], "skipped");
    assert_eq!(via_cli["attempts"][0]["source"], "cached_state");

    client.forget_failure("tavily:default").await.unwrap();
    let retried = mcp.call("web_search", json!({"query":QUERY}), true).await;
    assert_eq!(
        retried["structuredContent"],
        serde_json::to_value(initial).unwrap()
    );
    let cached = client.search(QUERY).await.unwrap();
    assert!(matches!(
        cached.attempts[0].outcome,
        Outcome::Skipped {
            reason: SkipReason::QuotaExhausted,
            ..
        }
    ));
    fixture.cli(&["forget-failure", "tavily"], true).await;
    assert_eq!(client.status().unwrap()[0].status, "ok");
    assert_eq!(client.status().unwrap()[1].requests, 5);
    mcp.close().await;
}

async fn mcp_search(fixture: &Fixture, success: bool) -> Value {
    let mut client = fixture.mcp().await;
    let response = client
        .call("web_search", json!({"query":QUERY}), success)
        .await;
    client.close().await;
    response["structuredContent"].clone()
}

async fn status(fixture: &Fixture) -> Value {
    let rows = fixture.cli(&["status"], true).await;
    let mut client = fixture.mcp().await;
    let response = client.call("pool_status", json!({}), true).await;
    assert_eq!(rows, response["structuredContent"]["accounts"]);
    client.close().await;
    rows
}

#[tokio::test]
async fn exhaustion_survives_restart_in_both_directions() {
    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .and(body_partial_json(json!({"query":QUERY})))
        .respond_with(ResponseTemplate::new(432))
        .mount(&server)
        .await;
    fallback(&server).await;
    let cli_first = Fixture::new(&config(&server));
    let mcp_first = Fixture::new(&config(&server));

    let first = cli_first.cli(&["search", QUERY], true).await;
    assert_eq!(first, mcp_search(&mcp_first, true).await);
    assert_eq!(first["provider"], "keenable");
    assert_eq!(first["attempts"][0]["http_status"], 432);
    assert_eq!(first["attempts"][0]["outcome"], "failed");

    // Each client now opens the database written by the other interface.
    let next = mcp_search(&cli_first, true).await;
    // Backoff runs from each independent response, not a calendar boundary.
    let other = mcp_first.cli(&["search", QUERY], true).await;
    let mut comparable = other.clone();
    comparable["attempts"][0]["until"] = next["attempts"][0]["until"].clone();
    assert_eq!(next, comparable);
    assert_eq!(next["attempts"][0]["outcome"], "skipped");
    assert_eq!(next["attempts"][0]["reason"], "quota_exhausted");
    assert_eq!(next["attempts"][0]["source"], "cached_state");
    let rows = status(&cli_first).await;
    let mut other_rows = status(&mcp_first).await;
    assert_eq!(other_rows[0]["until"], other["attempts"][0]["until"]);
    other_rows[0]["until"] = rows[0]["until"].clone();
    assert_eq!(rows, other_rows);
    assert_eq!(rows[0]["status"], "exhausted");
    assert!(rows[0]["until"].is_string());
    assert_eq!(rows[0]["until"], next["attempts"][0]["until"]);
    assert_eq!(rows[1]["used"], 2);
    assert_eq!(rows[2]["used"], 0);

    let requests = server.received_requests().await.unwrap();
    let paths: Vec<_> = requests.iter().map(|r| r.url.path()).collect();
    assert_eq!(
        paths,
        [
            "/search",
            "/v1/search",
            "/search",
            "/v1/search",
            "/v1/search",
            "/v1/search"
        ]
    );
}

#[tokio::test]
async fn cooldown_blocks_only_until_the_deadline() {
    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "600"))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    fallback(&server).await;
    let cli = Fixture::new(&config(&server));
    let mcp = Fixture::new(&config(&server));
    let first = cli.cli(&["search", QUERY], true).await;
    assert_eq!(first, mcp_search(&mcp, true).await);
    assert_eq!(first["attempts"][0]["reason"], "rate_limited");
    let skipped = cli.cli(&["search", QUERY], true).await;
    let skipped_mcp = mcp_search(&mcp, true).await;
    for (fixture, result) in [(&cli, skipped), (&mcp, skipped_mcp)] {
        let rows = status(fixture).await;
        assert_eq!(rows[0]["status"], "cooling down");
        assert_eq!(result["attempts"][0]["reason"], "cooldown");
        assert_eq!(result["attempts"][0]["until"], rows[0]["until"]);
        // Move the deadline, not the system clock. Avoid sleeps and timing races.
        let db = rusqlite::Connection::open(fixture.0.path().join("ledger.db")).unwrap();
        assert_eq!(
            db.execute("UPDATE account SET until = 1 WHERE status = 'cooldown'", [])
                .unwrap(),
            1
        );
    }
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"title":"Back","url":"https://example.org/"}]
        })))
        .expect(2)
        .mount(&server)
        .await;
    let resumed = cli.cli(&["search", QUERY], true).await;
    assert_eq!(resumed, mcp_search(&mcp, true).await);
    assert_eq!(resumed["provider"], "tavily");
    assert_eq!(status(&cli).await, status(&mcp).await);
    assert_eq!(server.received_requests().await.unwrap().len(), 8);
}

#[tokio::test]
async fn empty_results_and_server_errors_skip_sibling_accounts() {
    for (code, outcome) in [(200, "empty"), (503, "failed")] {
        let server = MockServer::start().await;
        Mock::given(path("/search"))
            .respond_with(ResponseTemplate::new(code).set_body_json(json!({"results":[]})))
            .expect(2)
            .mount(&server)
            .await;
        fallback(&server).await;
        let cfg = format!(
            r#"{}
            [[account]]
            provider = "tavily"
            label = "sibling"
            key = "other"
            tier = 1
            quota = {{ kind = "monthly", amount = 100 }}
            base_url = "{}"
        "#,
            config(&server),
            server.uri()
        );
        let cli = Fixture::new(&cfg);
        let mcp = Fixture::new(&cfg);
        let result = cli.cli(&["search", QUERY], true).await;
        assert_eq!(result, mcp_search(&mcp, true).await);
        let trace = &result["attempts"];
        assert_eq!(trace[0]["outcome"], outcome);
        assert_eq!(trace[1]["account"], "tavily:sibling");
        assert_eq!(trace[1]["reason"], "provider_skipped");
        assert_eq!(trace[2]["provider"], "keenable");
        assert_eq!(trace[2]["outcome"], "success");
        assert_eq!(status(&cli).await, status(&mcp).await);
        assert_eq!(server.received_requests().await.unwrap().len(), 4);
    }
}

#[tokio::test]
async fn all_providers_failing_keeps_the_whole_trace() {
    let server = MockServer::start().await;
    for endpoint in ["/search", "/v1/search", "/res/v1/web/search"] {
        Mock::given(path(endpoint))
            .respond_with(ResponseTemplate::new(503).set_body_string("private diagnostic"))
            .expect(2)
            .mount(&server)
            .await;
    }
    let cli = Fixture::new(&config(&server));
    let mcp = Fixture::new(&config(&server));
    let error = cli.cli(&["search", QUERY], false).await;
    assert_eq!(error, mcp_search(&mcp, false).await);
    assert_eq!(error["code"], "no_results");
    assert!(!error.to_string().contains("private diagnostic"));
    let attempts = error["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 3);
    for (attempt, provider) in attempts.iter().zip(["tavily", "keenable", "brave"]) {
        assert_eq!(attempt["provider"], provider);
        assert_eq!(attempt["reason"], "provider_error");
    }
    assert_eq!(status(&cli).await, status(&mcp).await);
}

#[tokio::test]
async fn invalid_queries_never_fall_through_to_another_provider() {
    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .and(body_partial_json(json!({"query":QUERY})))
        .respond_with(ResponseTemplate::new(400))
        .expect(2)
        .mount(&server)
        .await;
    fallback(&server).await;
    let cli = Fixture::new(&config(&server));
    let mcp = Fixture::new(&config(&server));
    let error = cli.cli(&["search", QUERY], false).await;
    assert_eq!(error, mcp_search(&mcp, false).await);
    assert_eq!(error["code"], "request_rejected");
    assert_eq!(error["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(error["attempts"][0]["http_status"], 400);
    assert_eq!(status(&cli).await, status(&mcp).await);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn extraction_keeps_the_url_and_reports_only_the_providers_called() {
    const PAGE: &str = "https://93.184.216.34/wal";
    let server = MockServer::start().await;
    Mock::given(path("/extract"))
        .and(body_partial_json(json!({"urls":[PAGE]})))
        .respond_with(ResponseTemplate::new(503))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/v1/fetch"))
        .and(body_partial_json(json!({"urls":[PAGE]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"url":PAGE,"content":"Checkpoint"}]
        })))
        .expect(2)
        .mount(&server)
        .await;
    let cli = Fixture::new(&config(&server));
    let mcp = Fixture::new(&config(&server));
    let mut client = mcp.mcp().await;
    let fetch = cli.cli(&["fetch", PAGE], true).await;
    let response = client.call("web_fetch", json!({"url":PAGE}), true).await;
    client.close().await;
    assert_eq!(response["structuredContent"], fetch);
    assert_eq!(fetch["page"]["content"], "Checkpoint");
    assert_eq!(fetch["attempts"][0]["http_status"], 503);
    assert_eq!(fetch["attempts"][1]["account"], "keenable:default");
    assert_eq!(fetch["attempts"][1]["outcome"], "success");
    assert_eq!(status(&cli).await, status(&mcp).await);
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn one_local_credit_cannot_be_spent_twice_by_cli_and_mcp() {
    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_millis(150))
                .set_body_json(json!({"results":[{"url":"https://example.org","title":"ok"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let cfg = format!(
        "[[account]]\nprovider='tavily'\nkey='dummy'\nbase_url='{}'\nquota={{kind='once',amount=1}}",
        server.uri()
    );
    let f = Fixture::new(&cfg);
    let mut client = f.mcp().await;
    let mut cmd = f.command();
    cmd.args(["search", QUERY, "--json"]);
    let (cli, mcp) = tokio::join!(
        cmd.output(),
        client.request(
            "tools/call",
            json!({"name":"web_search","arguments":{"query":QUERY}})
        )
    );
    let cli = cli.unwrap();
    assert_eq!(cli.status.success(), mcp["result"]["isError"] == true);
    let out: Value = serde_json::from_slice(&cli.stdout).unwrap();
    let denied = if cli.status.success() {
        &mcp["result"]["structuredContent"]
    } else {
        &out
    };
    assert_eq!(denied["attempts"][0]["outcome"], "skipped");
    client.close().await;
    let rows = status(&f).await;
    assert_eq!(rows[0]["requests"], 1);
    assert_eq!(rows[0]["used"], 1);
    assert_eq!(rows[0]["uncertain"], 0);
}

#[tokio::test]
async fn failed_reservations_and_settlements_are_not_exhaustion() {
    let server = MockServer::start().await;
    fallback(&server).await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(432))
        .expect(2)
        .mount(&server)
        .await;
    for (phase, operation) in [("reserve", "INSERT"), ("settle", "DELETE")] {
        let f = Fixture::new(&config(&server));
        let mut client = f.mcp().await;
        let db = rusqlite::Connection::open(f.0.path().join("ledger.db")).unwrap();
        db.execute_batch(&format!("CREATE TRIGGER fail BEFORE {operation} ON pending BEGIN SELECT RAISE(ABORT, 'private detail'); END;")).unwrap();
        let error = f.cli(&["search", QUERY], false).await;
        assert_eq!(
            error,
            client
                .call("web_search", json!({"query":QUERY}), false)
                .await["structuredContent"]
        );
        assert_eq!(error["code"], "database_error");
        assert_eq!(error["ledger_phase"], phase);
        assert!(!error.to_string().contains("private detail"));
        let held = if phase == "settle" { 2 } else { 0 };
        let rows = f.cli(&["status"], true).await;
        assert_eq!(rows[0]["uncertain"], held);
        assert_eq!(rows[0]["used"], held);
        client.close().await;
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn restrictions_follow_the_credential_and_shared_limits_follow_the_account() {
    use wiremock::matchers::header;
    for code in [401, 432, 433] {
        let server = MockServer::start().await;
        Mock::given(header("authorization", "Bearer first"))
            .respond_with(ResponseTemplate::new(code))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(header("authorization", "Bearer second"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "results":[{"title":"ok","url":"https://example.org"}]
            })))
            .expect(if code == 433 { 0 } else { 2 })
            .mount(&server)
            .await;
        let cfg = format!(
            "[[account]]\nprovider='tavily'\nkey='first'\nkey_cmd='echo second'\nbase_url='{}'",
            server.uri()
        );
        let f = Fixture::new(&cfg);
        let first = f.cli(&["search", QUERY], code != 433).await;
        assert_eq!(first["attempts"][0]["http_status"], code);
        let next = mcp_search(&f, code != 433).await;
        assert_eq!(next["attempts"][0]["outcome"], "skipped");
        if code != 433 {
            assert_eq!(next["attempts"][1]["outcome"], "success");
            assert_eq!(status(&f).await[0]["used"], 2);
        }
    }
}

#[tokio::test]
async fn replacing_a_rejected_key_reopens_an_account_without_sql_edits() {
    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    let cfg = format!(
        "[[account]]\nprovider='tavily'\nkey='before'\nbase_url='{}'",
        server.uri()
    );
    let f = Fixture::new(&cfg);
    f.cli(&["search", QUERY], false).await;
    assert_eq!(status(&f).await[0]["status"], "disabled");
    assert_eq!(
        mcp_search(&f, false).await["attempts"][0]["reason"],
        "disabled"
    );
    std::fs::write(
        f.0.path().join("config.toml"),
        cfg.replace("before", "after"),
    )
    .unwrap();
    assert_eq!(status(&f).await[0]["status"], "ok");
}

#[tokio::test]
async fn top_up_is_local_selective_and_visible_to_a_running_server() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/search"))
        .respond_with(
            ResponseTemplate::new(402).set_body_json(json!({"code":"insufficient_credits"})),
        )
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    let cfg = ["a", "b"]
        .map(|label| {
            format!(
                "[[account]]\nprovider='keenable'\nlabel='{label}'\nkey='dummy'\nbase_url='{}'\n",
                server.uri()
            )
        })
        .concat();
    let f = Fixture::new(&cfg);
    let mut client = f.mcp().await;
    f.cli(&["search", QUERY], false).await;
    let blocked = mcp_search(&f, false).await;
    assert_eq!(blocked["attempts"][0]["outcome"], "skipped");
    assert_eq!(status(&f).await[0]["until"], Value::Null);
    let a = f.cli(&["forget-failure", "keenable:a"], true).await;
    assert_eq!(a, json!({"cleared":["keenable:a"]}));
    let rows = client.call("pool_status", json!({}), true).await;
    assert_eq!(rows["structuredContent"]["accounts"][0]["status"], "ok");
    assert_eq!(
        rows["structuredContent"]["accounts"][1]["status"],
        "exhausted"
    );
    let b = client
        .call("pool_forget_failure", json!({"target":"keenable"}), true)
        .await;
    assert_eq!(b["structuredContent"], json!({"cleared":["keenable:b"]}));
    assert_eq!(
        f.cli(&["forget-failure", "keenable"], true).await,
        json!({"cleared":[]})
    );
    for target in ["unknown", "keenable:", "keenable:missing"] {
        assert_eq!(
            f.cli(&["forget-failure", target], false).await,
            client
                .call("pool_forget_failure", json!({"target":target}), false)
                .await["structuredContent"]
        );
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    fallback(&server).await;
    client
        .call("web_search", json!({"query":QUERY}), true)
        .await;
    client.close().await;
    let rows = status(&f).await;
    assert_eq!(rows[0]["requests"], 2);
    assert_eq!(rows[0]["used"], 1);
}

#[tokio::test]
async fn forget_preserves_local_usage_rate_limits_and_disabled_keys() {
    for code in [401, 429, 200] {
        let server = MockServer::start().await;
        Mock::given(path("/search"))
            .respond_with(
                ResponseTemplate::new(code)
                    .insert_header("Retry-After", "600")
                    .set_body_json(json!({"results":[{"url":"https://example.org","title":"ok"}]})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let cfg = format!(
            "[[account]]\nprovider='tavily'\nkey='dummy'\nbase_url='{}'\nquota={{kind='once',amount=1}}",
            server.uri()
        );
        let f = Fixture::new(&cfg);
        f.cli(&["search", QUERY], code == 200).await;
        let before = status(&f).await;
        assert_eq!(
            f.cli(&["forget-failure", "tavily"], true).await,
            json!({"cleared":[]})
        );
        assert_eq!(before, status(&f).await);
        assert_eq!(
            mcp_search(&f, false).await["attempts"][0]["outcome"],
            "skipped"
        );
    }
}
