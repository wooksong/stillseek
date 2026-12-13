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
    assert_eq!(next, mcp_first.cli(&["search", QUERY], true).await);
    assert_eq!(next["attempts"][0]["outcome"], "skipped");
    assert_eq!(next["attempts"][0]["reason"], "quota_exhausted");
    assert_eq!(next["attempts"][0]["source"], "cached_state");
    let rows = status(&cli_first).await;
    assert_eq!(rows, status(&mcp_first).await);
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
