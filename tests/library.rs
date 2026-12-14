//! Public API only. Use local mock servers and isolated ledgers.
use stillseek::{CancellationToken, ErrorCode, FetchRequest, SearchRequest, StillSeek};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

#[tokio::test]
async fn config_client_checks_inputs_and_limits_cancellation_to_the_bound_clone() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[[account]]\nprovider='tavily'\nkey='test-token'\nbase_url='{}'\n",
            server.uri()
        ),
    )
    .unwrap();
    let client = StillSeek::builder()
        .config(config)
        .in_memory()
        .build()
        .unwrap();
    let cancel = CancellationToken::new();
    let request = client.with_cancellation(cancel.clone());
    cancel.cancel();
    assert_eq!(
        request.search("wal").await.unwrap_err().code,
        ErrorCode::Cancelled
    );
    assert_eq!(
        client.search(" ").await.unwrap_err().code,
        ErrorCode::InvalidInput
    );
    assert_eq!(
        client.fetch("http://127.0.0.1/").await.unwrap_err().code,
        ErrorCode::InvalidInput
    );
    assert_eq!(client.status().unwrap()[0].requests, 0);
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(400))
        .expect(1)
        .mount(&server)
        .await;
    let err = client.search(SearchRequest::from("wal")).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::RequestRejected);
    assert_eq!(err.attempts.len(), 1);
    assert_eq!(request.status().unwrap()[0].requests, 1);

    let missing = FetchRequest {
        provider: Some("exa".into()),
        ..FetchRequest::from("https://93.184.216.34/wal")
    };
    assert_eq!(
        client.fetch(missing).await.unwrap_err().code,
        ErrorCode::NoAccount
    );
}

#[test]
fn builder_reports_invalid_timeouts_and_redacts_toml_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "key = 'test-secret' broken").unwrap();
    let builder = || StillSeek::builder().config(&path).in_memory();
    for seconds in [0, 601] {
        assert!(
            matches!(builder().timeout_secs(seconds).build(), Err(e) if e.code == ErrorCode::InvalidInput)
        );
    }
    let Err(err) = builder().build() else {
        panic!("expected a config error")
    };
    assert_eq!(err.code, ErrorCode::ConfigError);
    assert!(!format!("{err:?}").contains("test-secret"));
}
