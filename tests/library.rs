//! Public API only. Use local mock servers and isolated ledgers.
use serde_json::json;
use stillseek::{
    CancellationToken, ErrorCode, Failure, FetchRequest, Firecrawl, Keenable, OrElse, Outcome,
    SearchRequest, SkipReason, Source, StillSeek, Tavily,
};
use wiremock::matchers::body_partial_json;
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

const QUERY: &str = "WAL + 체크포인트";

fn accounts(server: &MockServer) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            r#"
        [[account]]
        provider = "keenable"
        key = "backup-token"
        base_url = "{base}"
        tier = 1

        [[account]]
        provider = "tavily"
        key = "primary-token"
        base_url = "{base}"
        tier = 9

        [[account]]
        provider = "firecrawl"
        key = "last-token"
        base_url = "{base}"
        tier = 2
    "#,
            base = server.uri()
        ),
    )
    .unwrap();
    dir
}

#[tokio::test]
async fn explicit_order_survives_conflicting_tiers_and_reopening_the_ledger() {
    let server = MockServer::start().await;
    let dir = accounts(&server);
    let builder = || {
        StillSeek::builder()
            .config(dir.path().join("config.toml"))
            .ledger(dir.path().join("ledger.db"))
    };
    let chain: OrElse<Tavily, Keenable> = Tavily::new().or_else(Keenable::new());
    assert_eq!(
        builder().build().unwrap().status().unwrap()[0].account,
        "keenable:default"
    );
    assert!(
        matches!(builder().providers(chain.or_else(Tavily)).build(), Err(e) if e.code == ErrorCode::InvalidInput)
    );
    let open = || {
        builder()
            .providers(chain.or_else(Firecrawl::new()))
            .build()
            .unwrap()
    };

    Mock::given(path("/search"))
        .and(body_partial_json(json!({"query":QUERY})))
        .respond_with(ResponseTemplate::new(432))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/v1/search"))
        .and(body_partial_json(json!({"query":QUERY})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"url":"https://example.org/", "title":"SQLite", "snippet":"WAL"}]
        })))
        .expect(2)
        .mount(&server)
        .await;
    let first = open().search(QUERY).await.unwrap();
    assert_eq!(first.provider, "keenable");
    assert_eq!(first.attempts.len(), 2);
    assert_eq!(first.attempts[0].provider, "tavily");
    assert!(matches!(
        first.attempts[0].outcome,
        Outcome::Failed {
            reason: Failure::QuotaExhausted,
            source: Source::ProviderResponse,
            http_status: Some(432)
        }
    ));
    assert!(matches!(first.attempts[1].outcome, Outcome::Success));
    let client = open();
    let next = client.search(QUERY).await.unwrap();
    assert_eq!(next.results[0].title, "SQLite");
    assert!(matches!(
        next.attempts[0].outcome,
        Outcome::Skipped {
            reason: SkipReason::QuotaExhausted,
            source: Source::CachedState,
            ..
        }
    ));
    let cleared = client.forget_failure("tavily").await.unwrap();
    assert_eq!(cleared.cleared, ["tavily:default"]);
    assert_eq!(open().status().unwrap()[0].status, "ok");
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn extraction_respects_the_chain_and_never_leaks_to_an_unselected_service() {
    const URL: &str = "https://93.184.216.34/wal";
    let server = MockServer::start().await;
    let dir = accounts(&server);
    let builder = || {
        StillSeek::builder()
            .config(dir.path().join("config.toml"))
            .in_memory()
    };
    Mock::given(path("/extract"))
        .and(body_partial_json(json!({"urls":[URL]})))
        .respond_with(ResponseTemplate::new(503))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/v1/fetch"))
        .and(body_partial_json(json!({"urls":[URL]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results":[{"url":URL,"content":"Checkpoint"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let only = builder().providers(Tavily::new()).build().unwrap();
    let err = only.fetch(URL).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::FetchFailed);
    assert_eq!(err.attempts.len(), 1);
    let client = builder()
        .providers(Tavily.or_else(Keenable))
        .build()
        .unwrap();
    assert_eq!(client.status().unwrap().len(), 2);
    let page = client.fetch(URL).await.unwrap();
    assert_eq!(page.page.content, "Checkpoint");
    assert_eq!(page.attempts[0].provider, "tavily");
    assert_eq!(page.provider, "keenable");
}

#[tokio::test]
async fn aborting_a_rust_task_settles_the_dispatched_request_without_fallback() {
    use std::time::Duration;
    let server = MockServer::start().await;
    let dir = accounts(&server);
    let client = StillSeek::builder()
        .config(dir.path().join("config.toml"))
        .providers(Tavily.or_else(Keenable))
        .in_memory()
        .build()
        .unwrap();
    let started = std::sync::Arc::new(tokio::sync::Notify::new());
    let signal = started.clone();
    Mock::given(path("/search"))
        .respond_with(move |_: &wiremock::Request| {
            signal.notify_one();
            ResponseTemplate::new(503).set_delay(Duration::from_secs(30))
        })
        .expect(1)
        .mount(&server)
        .await;
    let task = tokio::spawn({
        let client = client.clone();
        async move { client.search(QUERY).await }
    });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let rows = client.status().unwrap();
    assert_eq!(
        (rows[0].requests, rows[0].used, rows[0].uncertain),
        (1, 1, 1)
    );
    assert_eq!(rows[1].requests, 0);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn tier_and_quota_only_rank_accounts_within_the_same_stage() {
    let server = MockServer::start().await;
    let dir = accounts(&server);
    let cfg = dir.path().join("config.toml");
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(&cfg).unwrap();
    for (label, amount) in [("a", 1), ("b", 2)] {
        writeln!(file,"[[account]]\nprovider='tavily'\nkey='demo-token'\nlabel='{label}'\ntier=8\nquota={{kind='once',amount={amount}}}\nbase_url='{}'",server.uri()).unwrap();
    }
    drop(file);
    let client = StillSeek::builder()
        .config(cfg)
        .providers(Tavily.or_else(Keenable.or_else(Firecrawl)))
        .in_memory()
        .build()
        .unwrap();
    let order: Vec<_> = client
        .status()
        .unwrap()
        .into_iter()
        .map(|s| s.account)
        .collect();
    assert_eq!(
        order,
        [
            "tavily:b",
            "tavily:a",
            "tavily:default",
            "keenable:default",
            "firecrawl:default"
        ]
    );
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(400))
        .expect(1)
        .mount(&server)
        .await;
    let err = client.search(QUERY).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::RequestRejected);
    assert_eq!(err.attempts.len(), 1);
    assert_eq!(err.attempts[0].account, "tavily:b");
}
