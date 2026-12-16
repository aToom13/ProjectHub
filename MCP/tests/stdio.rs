//! Verify the standalone executable speaks MCP without command-line arguments.

use std::{
    fs,
    path::PathBuf,
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "phub-mcp-standalone-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("home")).expect("create temp home");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn serves_mcp_over_stdio_without_the_phub_command_on_path() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let sandbox = TempDir::new();
        let mut server = Command::new(env!("CARGO_BIN_EXE_phub-mcp"))
            .env_clear()
            .env("HOME", sandbox.0.join("home"))
            .env("PROJECTHUB_DATA_DIR", sandbox.0.join("data"))
            .env("PATH", "")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = server.stdin.take().unwrap();
        let mut output = BufReader::new(server.stdout.take().unwrap()).lines();
        let initialize = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "standalone-test", "version": "1"}
            },
        });
        input
            .write_all(format!("{initialize}\n").as_bytes())
            .await
            .unwrap();
        let response: Value =
            serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response["result"]["serverInfo"]["name"], "projecthub");

        input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n")
            .await
            .unwrap();
        let response: Value =
            serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
        let tools = response["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 53);
        assert!(tools.iter().any(|tool| tool["name"] == "runtime_activity"));

        let call = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "environment_catalog", "arguments": {}}
        });
        input
            .write_all(format!("{call}\n").as_bytes())
            .await
            .unwrap();
        let response: Value =
            serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response["id"], 3);
        assert_eq!(response["result"]["isError"], false);
        assert!(response["result"]["structuredContent"]["os"].is_array());

        drop(input);
        assert!(server.wait().await.unwrap().success());
    })
    .await
    .expect("standalone MCP initialize, tool listing and tool call must finish");
}
