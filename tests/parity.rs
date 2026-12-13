mod support;

use serde_json::{Value, json};
use support::Fixture;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

const PAGE: &str = "https://192.0.2.1/";

fn tavily(server: &MockServer) -> String {
    format!(
        r#"
        [[account]]
        provider = "tavily"
        key = "dummy"
        base_url = "{}"
        quota = {{ kind = "monthly", amount = 1000 }}
        tier = 1
    "#,
        server.uri()
    )
}

#[tokio::test]
async fn discover_tools_and_read_status_without_resolving_credentials() {
    let fixture = Fixture::new(
        r#"
        [[account]]
        provider = "tavily"
        key_cmd = "echo dummy > unexpected-key-lookup"
        quota = { kind = "once", amount = 20 }
    "#,
    );
    let rows = fixture.cli(&["status"], true).await;
    assert_eq!(
        rows,
        json!([{
            "account":"tavily:default", "tier":2, "used":0, "remaining":20,
            "status":"ok", "until":null, "note":null
        }])
    );
    let mut client = fixture.mcp().await;
    let list = client.request("tools/list", json!({})).await;
    let mut names: Vec<_> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["pool_status", "web_fetch", "web_search"]);
    let status = client.call("pool_status", json!({}), true).await;
    let text = status["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), rows);
    assert_eq!(status["structuredContent"], json!({"accounts":rows}));
    client.close().await;
    assert!(!fixture.0.path().join("unexpected-key-lookup").exists());
}

#[tokio::test]
async fn structured_results_include_the_winning_account_and_payload() {
    let server = MockServer::start().await;
    for (endpoint, item) in [
        (
            "/search",
            json!({"title":"SQLite","url":PAGE,"content":"WAL","score":0.8}),
        ),
        (
            "/extract",
            json!({"title":"SQLite","raw_content":"WAL mode"}),
        ),
    ] {
        Mock::given(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results":[item]})))
            .expect(2)
            .mount(&server)
            .await;
    }
    let cli = Fixture::new(&tavily(&server));
    let mcp = Fixture::new(&tavily(&server));
    let mut client = mcp.mcp().await;
    let search = cli.cli(&["search", "wal"], true).await;
    let result = client
        .call("web_search", json!({"query":"wal"}), true)
        .await;
    assert_eq!(search["account"], "tavily:default");
    assert_eq!(search["results"][0]["snippet"], "WAL");
    assert_eq!(result["structuredContent"], search);

    let fetch = cli.cli(&["fetch", PAGE], true).await;
    let result = client.call("web_fetch", json!({"url":PAGE}), true).await;
    assert_eq!(fetch["page"]["content"], "WAL mode");
    assert_eq!(result["structuredContent"], fetch);
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("trust=\"untrusted\"")
    );
    let status = client.call("pool_status", json!({}), true).await;
    assert_eq!(
        status["structuredContent"]["accounts"],
        cli.cli(&["status"], true).await
    );
    client.close().await;
}

#[tokio::test]
async fn preflight_errors_are_structured_and_have_no_attempts() {
    let fixture = Fixture::new("");
    let mut client = fixture.mcp().await;
    for (args, tool, params, code) in [
        (
            vec!["search", "sqlite"],
            "web_search",
            json!({"query":"sqlite"}),
            "no_account",
        ),
        (
            vec!["fetch", "file:///tmp"],
            "web_fetch",
            json!({"url":"file:///tmp"}),
            "invalid_input",
        ),
    ] {
        let error = fixture.cli(&args, false).await;
        assert_eq!(error["code"], code);
        assert!(error["error"].is_string());
        assert_eq!(error["attempts"], json!([]));
        assert_eq!(
            client.call(tool, params, false).await["structuredContent"],
            error
        );
    }
    client.close().await;
}
