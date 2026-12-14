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
        let expected = "
            list_projects project_status runtime_activity open_http_port doctor
            create_project register_project get_project_config update_project_config
            get_project_settings set_project_settings list_templates list_images environment_catalog
            start_project stop_project apply_project clean_project delete_project
            snapshot_project export_project import_project
            list_tasks set_task remove_task run_command
            open_shell_session list_shell_sessions read_shell_session send_shell_input
            resize_shell_session close_shell_session
            export_app unexport_app list_apps launch_app app_logs stop_app
            scan_devices attach_device detach_device open_editor create_lsp_shim
            gui_enable gui_start gui_stop gui_list_windows gui_screenshot
            gui_click gui_type gui_press_key gui_focus_window gui_view
        ";
        assert_eq!(tools.len(), expected.split_whitespace().count());
        for name in expected.split_whitespace() {
            assert!(tools.iter().any(|tool| tool["name"] == name), "{name}");
        }

        drop(input);
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .expect("MCP stdio handshake must finish");
}
