//! Verify MCP initialization and tool discovery through the built binary.

use std::{process::Stdio, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[tokio::test]
async fn discovers_projecthub_tools_over_stdio() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut child = Command::new(env!("CARGO_BIN_EXE_phub"))
            .arg("mcp")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();

        let initialize = json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"stdio-test","version":"1"}}
        });
        input
            .write_all(format!("{initialize}\n").as_bytes())
            .await
            .unwrap();
        let response: Value =
            serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(response["result"]["serverInfo"]["name"], "projecthub");

        for request in [
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        ] {
            input
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
        }
        let response: Value =
            serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
        let tools = response["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 19);
        for name in [
            "list_projects",
            "project_status",
            "doctor",
            "run_command",
            "gui_start",
            "gui_stop",
            "gui_list_windows",
            "gui_screenshot",
            "gui_click",
            "gui_type",
            "create_project",
            "register_project",
            "start_project",
            "stop_project",
            "apply_project",
            "snapshot_project",
            "export_project",
            "import_project",
            "delete_project",
        ] {
            assert!(tools.iter().any(|tool| tool["name"] == name), "{name}");
        }

        drop(input);
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .expect("MCP stdio handshake must finish");
}
