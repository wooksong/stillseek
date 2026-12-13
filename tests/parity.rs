mod support;

use serde_json::{Value, json};
use support::Fixture;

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
    client.close().await;
    assert!(!fixture.0.path().join("unexpected-key-lookup").exists());
}
