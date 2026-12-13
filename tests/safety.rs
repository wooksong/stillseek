mod support;
use serde_json::{Value, json};
use support::Fixture;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, path, query_param},
};

fn clean(bytes: &[u8]) {
    for marker in [
        "QUERY_MARKER",
        "HEADER_MARKER",
        "BODY_MARKER",
        "CMD_MARKER",
        "STDERR_MARKER",
    ] {
        assert!(
            !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
            "leaked {marker}"
        );
    }
}

#[tokio::test]
async fn secrets_stay_out_of_cli_mcp_logs_and_sqlite_even_with_trace_enabled() {
    let server = MockServer::start().await;
    Mock::given(query_param("api_key", "QUERY_MARKER"))
        .respond_with(ResponseTemplate::new(401).set_body_string("BODY_MARKER"))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(header("authorization", "Bearer HEADER_MARKER"))
        .respond_with(ResponseTemplate::new(500).set_body_string("BODY_MARKER"))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(header("X-API-Key","CMD_MARKER")).respond_with(ResponseTemplate::new(200)
        .set_body_json(json!({"results":[{"title":"echo","url":"https://example.org/?key=CMD_MARKER","snippet":"CMD_MARKER"}]})))
        .expect(2).mount(&server).await;
    #[cfg(windows)]
    let bad = "Write-Output CMD_MARKER; [Console]::Error.WriteLine('STDERR_MARKER'); exit 3";
    #[cfg(not(windows))]
    let bad = "echo CMD_MARKER; echo STDERR_MARKER >&2; exit 3";
    let config = format!(
        r#"
[[account]]
provider="serpapi"
base_url="{0}"
key="QUERY_MARKER"
[[account]]
provider="tavily"
base_url="{0}"
key="HEADER_MARKER"
[[account]]
provider="keenable"
base_url="{0}"
key_cmd="echo CMD_MARKER"
[[account]]
provider="exa"
base_url="{0}"
key_cmd="{bad}"
"#,
        server.uri()
    );
    for mcp in [false, true] {
        let f = Fixture::new(&config);
        let mut command = f.command();
        command.env("STILLSEEK_LOG", "trace");
        let data = if mcp {
            let log = f.0.path().join("stderr.log");
            command.stderr(std::fs::File::create(&log).unwrap());
            let mut client = f.start_mcp(command).await;
            let out = client
                .call("web_search", json!({"query":"wal"}), false)
                .await;
            clean(out.to_string().as_bytes());
            client.close().await;
            clean(&std::fs::read(log).unwrap());
            out["structuredContent"].clone()
        } else {
            let out = command
                .args(["search", "wal", "--json"])
                .output()
                .await
                .unwrap();
            clean(&out.stderr);
            clean(&out.stdout);
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        assert_eq!(data["attempts"].as_array().unwrap().len(), 4);
        assert_eq!(data["code"], "no_results");
        assert!(data.to_string().contains("key_unavailable"));
        clean(f.cli(&["status"], true).await.to_string().as_bytes());
        for entry in f.0.path().read_dir().unwrap() {
            let file = entry.unwrap();
            if file.file_name().to_string_lossy().starts_with("ledger.db") {
                clean(&std::fs::read(file.path()).unwrap());
            }
        }
    }
}

#[tokio::test]
async fn provider_redirects_do_not_forward_requests_or_credentials() {
    let upstream = MockServer::start().await;
    let trap = MockServer::start().await;
    Mock::given(path("/v1/search"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", trap.uri()))
        .expect(1)
        .mount(&upstream)
        .await;
    let f = Fixture::new(&format!(
        "[[account]]\nprovider='keenable'\nkey='dummy'\nbase_url='{}'",
        upstream.uri()
    ));
    let mut client = f.mcp().await;
    client
        .call("web_search", json!({"query":"wal"}), false)
        .await;
    client.close().await;
    assert!(trap.received_requests().await.unwrap().is_empty());
}
