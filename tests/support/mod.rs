//! Exercise the binary interfaces, not the Rust handlers.
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

const DEADLINE: Duration = Duration::from_secs(20);

pub struct Fixture(pub TempDir);

impl Fixture {
    pub fn new(config: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        Self(dir)
    }

    pub fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_stillseek"));
        cmd.current_dir(self.0.path())
            .args(["--config", "config.toml", "--db", "ledger.db"])
            .env("NO_PROXY", "*")
            .env("no_proxy", "*")
            .env("STILLSEEK_LOG", "stillseek=warn")
            .env("TOKIO_WORKER_THREADS", "2")
            .kill_on_drop(true);
        cmd
    }

    pub async fn cli(&self, args: &[&str], success: bool) -> Value {
        let output = timeout(DEADLINE, self.command().args(args).arg("--json").output())
            .await
            .expect("CLI timed out")
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if success { 0 } else { 1 }),
            "{output:?}"
        );
        serde_json::from_slice(&output.stdout).expect("one JSON value on stdout")
    }

    pub async fn mcp(&self) -> Mcp {
        self.start_mcp(self.command()).await
    }

    pub async fn start_mcp(&self, mut command: Command) -> Mcp {
        let mut child = command
            .arg("serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut client = Mcp {
            input: child.stdin.take().unwrap(),
            lines: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
            id: 0,
        };
        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion":"2025-06-18", "capabilities":{},
                    "clientInfo":{"name":"parity-tests","version":"1"}
                }),
            )
            .await;
        assert_eq!(init["serverInfo"]["name"], "stillseek");
        client
            .send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))
            .await;
        client
    }
}

pub struct Mcp {
    input: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    child: Child,
    id: u32,
}

impl Mcp {
    pub async fn send(&mut self, value: Value) {
        let line = format!("{value}\n");
        timeout(DEADLINE, self.input.write_all(line.as_bytes()))
            .await
            .unwrap()
            .unwrap();
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0", "id":self.id, "method":method, "params":params}))
            .await;
        let line = timeout(DEADLINE, self.lines.next_line())
            .await
            .expect("MCP timed out")
            .unwrap()
            .expect("MCP closed stdout");
        let mut response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], self.id);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].take()
    }

    pub async fn call(&mut self, name: &str, args: Value, success: bool) -> Value {
        let result = self
            .request("tools/call", json!({"name":name, "arguments":args}))
            .await;
        assert_eq!(
            result["isError"].as_bool().unwrap_or(false),
            !success,
            "{result}"
        );
        result
    }

    pub async fn close(mut self) {
        drop(self.input);
        let status = timeout(DEADLINE, self.child.wait())
            .await
            .expect("MCP did not exit on EOF")
            .unwrap();
        assert!(status.success());
    }
}
