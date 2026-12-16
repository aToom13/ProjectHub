//! Verify MCP initialization, tool discovery, and all 53 tools/call handlers over stdio.

use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

static SANDBOX_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempSandbox {
    root: PathBuf,
    home: PathBuf,
    data: PathBuf,
    xdg_data: PathBuf,
    xdg_config: PathBuf,
    xdg_runtime: PathBuf,
    bin_dir: PathBuf,
}

impl TempSandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "phub-mcp-stdio-{}-{}",
            std::process::id(),
            SANDBOX_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let home = root.join("home");
        let data = root.join("data");
        let xdg_data = root.join("xdg-data");
        let xdg_config = root.join("xdg-config");
        let xdg_runtime = root.join("xdg-runtime");
        let bin_dir = root.join("bin");
        for dir in [&home, &data, &xdg_data, &xdg_config, &xdg_runtime, &bin_dir] {
            fs::create_dir_all(dir).expect("create sandbox directory");
        }
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).expect("chmod data dir");
        fs::set_permissions(&xdg_runtime, fs::Permissions::from_mode(0o700))
            .expect("chmod xdg runtime");
        Self {
            root,
            home,
            data,
            xdg_data,
            xdg_config,
            xdg_runtime,
            bin_dir,
        }
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct McpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

impl McpClient {
    fn spawn(sandbox: &TempSandbox, wayland_display: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_phub"))
            .arg("mcp")
            .env_clear()
            .env("HOME", &sandbox.home)
            .env("PROJECTHUB_DATA_DIR", &sandbox.data)
            .env("XDG_DATA_HOME", &sandbox.xdg_data)
            .env("XDG_CONFIG_HOME", &sandbox.xdg_config)
            .env("XDG_RUNTIME_DIR", &sandbox.xdg_runtime)
            .env("PATH", &sandbox.bin_dir)
            .env("WAYLAND_DISPLAY", wayland_display)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn phub mcp");
        let stdin = child.stdin.take().expect("take mcp stdin");
        let stdout = BufReader::new(child.stdout.take().expect("take mcp stdout")).lines();
        Self {
            child,
            stdin: Some(stdin),
            stdout,
            next_id: 1,
        }
    }

    async fn send(&mut self, msg: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .expect("write json-rpc message");
        stdin.flush().await.expect("flush json-rpc message");
    }

    async fn read_response(&mut self, expected_id: u64) -> Value {
        let line = self
            .stdout
            .next_line()
            .await
            .expect("read stdout")
            .expect("unexpected EOF from mcp server");
        let value: Value = serde_json::from_str(&line).expect("parse json-rpc response");
        assert_eq!(value["id"], expected_id, "mismatched id: {value}");
        value
    }

    async fn initialize(&mut self) {
        let id = self.next_id;
        self.next_id += 1;
        let init = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "stdio-test", "version": "1"},
            }
        });
        self.send(&init).await;
        let resp = self.read_response(id).await;
        assert_eq!(resp["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(resp["result"]["serverInfo"]["name"], "projecthub");
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
    }

    async fn list_tools(&mut self) -> Vec<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"}))
            .await;
        let resp = self.read_response(id).await;
        resp["result"]["tools"]
            .as_array()
            .expect("tools array")
            .clone()
    }

    async fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
        called: &mut BTreeSet<String>,
    ) -> Value {
        called.insert(name.to_owned());
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": arguments,
            }
        }))
        .await;
        self.read_response(id).await
    }

    async fn close(mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().await.expect("wait mcp server");
        assert!(status.success(), "mcp server exited with {status}");
    }
}

fn assert_tool_ok(resp: &Value, tool: &str) {
    assert!(
        resp.get("error").is_none(),
        "{tool} returned RPC error: {resp}"
    );
    assert_eq!(
        resp["result"]["isError"], false,
        "{tool} unexpectedly failed: {resp}"
    );
}

fn assert_tool_err(resp: &Value, tool: &str) {
    assert!(
        resp.get("error").is_none(),
        "{tool} returned RPC error: {resp}"
    );
    assert_eq!(
        resp["result"]["isError"], true,
        "{tool} expected isError=true: {resp}"
    );
    assert!(
        resp["result"]["structuredContent"]["error"].is_string(),
        "{tool} missing structured error message: {resp}"
    );
}

fn assert_invalid_params(resp: &Value, tool: &str) {
    assert_eq!(
        resp["error"]["code"], -32602,
        "{tool} expected -32602 invalid params: {resp}"
    );
}

fn write_stub(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod stub");
}

#[tokio::test]
async fn discovers_and_calls_all_53_projecthub_tools_over_stdio() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let sandbox = TempSandbox::new();
        write_stub(&sandbox.bin_dir, "id", "echo phubtest");
        let ws_alpha = sandbox.root.join("ws-alpha");
        let ws_beta = sandbox.root.join("ws-beta");
        fs::create_dir_all(&ws_beta).expect("create beta workspace");

        let pw_file = sandbox.root.join("root-password.txt");
        fs::write(&pw_file, "secret-pass\n").expect("write password file");
        fs::set_permissions(&pw_file, fs::Permissions::from_mode(0o600)).expect("chmod pw");

        let mut client = McpClient::spawn(&sandbox, "");
        client.initialize().await;

        let tools = client.list_tools().await;
        assert_eq!(tools.len(), 53, "expected exactly 53 MCP tools");
        let listed: BTreeSet<String> = tools
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
            .collect();
        assert_eq!(listed.len(), 53);

        let mut called = BTreeSet::new();

        // 1-5: Global discovery & diagnostics
        let res = client
            .call_tool("list_projects", json!({}), &mut called)
            .await;
        assert_tool_ok(&res, "list_projects");
        assert_eq!(res["result"]["structuredContent"]["projects"], json!([]));

        let res = client
            .call_tool("list_templates", json!({}), &mut called)
            .await;
        assert_tool_ok(&res, "list_templates");
        assert!(
            res["result"]["structuredContent"]["templates"]
                .as_array()
                .is_some_and(|arr| !arr.is_empty())
        );

        let res = client
            .call_tool(
                "environment_catalog",
                json!({"os": "ubuntu-24.04"}),
                &mut called,
            )
            .await;
        assert_tool_ok(&res, "environment_catalog");
        assert_eq!(
            res["result"]["structuredContent"]["selected_os"],
            "ubuntu-24.04"
        );

        let res = client
            .call_tool("scan_devices", json!({}), &mut called)
            .await;
        assert_tool_ok(&res, "scan_devices");
        assert!(res["result"]["structuredContent"]["devices"].is_array());

        let res = client.call_tool("doctor", json!({}), &mut called).await;
        assert_tool_ok(&res, "doctor");
        assert!(res["result"]["structuredContent"]["checks"].is_array());

        let res = client
            .call_tool("list_images", json!({}), &mut called)
            .await;
        assert_tool_err(&res, "list_images");

        // 7-10: Project creation, registration & configuration
        let res = client
            .call_tool(
                "create_project",
                json!({
                    "project": "alpha",
                    "path": ws_alpha,
                    "image": "docker.io/library/alpine:latest",
                    "options": {"start": false}
                }),
                &mut called,
            )
            .await;
        assert_tool_ok(&res, "create_project");
        assert_eq!(res["result"]["structuredContent"]["project"], "alpha");

        let res = client
            .call_tool(
                "register_project",
                json!({
                    "path": ws_beta,
                    "project": "beta",
                    "image": "docker.io/library/alpine:latest",
                    "options": {"start": false}
                }),
                &mut called,
            )
            .await;
        assert_tool_ok(&res, "register_project");
        assert_eq!(res["result"]["structuredContent"]["project"], "beta");

        let res = client
            .call_tool(
                "get_project_config",
                json!({"project": "alpha"}),
                &mut called,
            )
            .await;
        assert_tool_ok(&res, "get_project_config");
        assert_eq!(
            res["result"]["structuredContent"]["config"]["name"],
            "alpha"
        );

        // update_project_config updates YAML before pending_config probes podman status
        let res = client
            .call_tool(
                "update_project_config",
                json!({"project": "alpha", "patch": {"env": {"MCP_KEY": "ok"}}}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "update_project_config");
        let cfg = client
            .call_tool(
                "get_project_config",
                json!({"project": "alpha"}),
                &mut called,
            )
            .await;
        assert_eq!(
            cfg["result"]["structuredContent"]["config"]["env"]["MCP_KEY"],
            "ok"
        );

        // 11-13: Tasks
        let res = client
            .call_tool("list_tasks", json!({"project": "alpha"}), &mut called)
            .await;
        assert_tool_ok(&res, "list_tasks");
        assert_eq!(res["result"]["structuredContent"]["tasks"], json!({}));

        let res = client
            .call_tool(
                "set_task",
                json!({
                    "project": "alpha",
                    "name": "hello",
                    "task": {"trigger": "start", "command": "echo hi"}
                }),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "set_task");
        let tasks = client
            .call_tool("list_tasks", json!({"project": "alpha"}), &mut called)
            .await;
        assert_tool_ok(&tasks, "list_tasks");
        assert!(tasks["result"]["structuredContent"]["tasks"]["hello"].is_object());

        let res = client
            .call_tool(
                "remove_task",
                json!({"project": "alpha", "name": "hello"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "remove_task");
        let tasks = client
            .call_tool("list_tasks", json!({"project": "alpha"}), &mut called)
            .await;
        assert_eq!(tasks["result"]["structuredContent"]["tasks"], json!({}));

        // 14-15: Settings
        let res = client
            .call_tool(
                "get_project_settings",
                json!({"project": "alpha"}),
                &mut called,
            )
            .await;
        assert_tool_ok(&res, "get_project_settings");
        assert_eq!(
            res["result"]["structuredContent"]["root_password_set"],
            false
        );

        let res = client
            .call_tool(
                "set_project_settings",
                json!({
                    "project": "alpha",
                    "emulator": "kitty",
                    "shell": "bash",
                    "root_password_file": pw_file
                }),
                &mut called,
            )
            .await;
        assert_tool_ok(&res, "set_project_settings");
        assert_eq!(
            res["result"]["structuredContent"]["root_password_set"],
            true
        );

        // 16-17: Devices
        let res = client
            .call_tool(
                "attach_device",
                json!({"project": "alpha", "path": "/dev/phub-nonexistent-test"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "attach_device");

        let res = client
            .call_tool(
                "detach_device",
                json!({"project": "alpha", "path": "/dev/phub-nonexistent-test"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "detach_device");

        // 18-23: Apps
        let res = client
            .call_tool(
                "export_app",
                json!({"project": "alpha", "program": "/bin/sh", "id": "tick", "label": "Tick"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "export_app");

        let res = client
            .call_tool("list_apps", json!({"project": "alpha"}), &mut called)
            .await;
        assert_tool_ok(&res, "list_apps");
        assert_eq!(res["result"]["structuredContent"]["apps"], json!([]));

        for app_tool in ["launch_app", "app_logs", "stop_app"] {
            let res = client
                .call_tool(
                    app_tool,
                    json!({"project": "alpha", "app": "tick"}),
                    &mut called,
                )
                .await;
            assert_tool_err(&res, app_tool);
        }

        let res = client
            .call_tool(
                "unexport_app",
                json!({"project": "alpha", "app": "tick"}),
                &mut called,
            )
            .await;
        assert_tool_ok(&res, "unexport_app");
        assert_eq!(res["result"]["structuredContent"]["removed"], false);

        // 24-29: Shell sessions (tmux absent -> clean error)
        let res = client
            .call_tool(
                "open_shell_session",
                json!({"project": "alpha", "columns": 80, "rows": 24}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "open_shell_session");

        let res = client
            .call_tool(
                "list_shell_sessions",
                json!({"project": "alpha"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "list_shell_sessions");

        let res = client
            .call_tool(
                "read_shell_session",
                json!({"project": "alpha", "session": "s-00000000-1"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "read_shell_session");

        let res = client
            .call_tool(
                "send_shell_input",
                json!({
                    "project": "alpha",
                    "session": "s-00000000-1",
                    "text": "echo hi",
                    "keys": ["Enter"]
                }),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "send_shell_input");

        let res = client
            .call_tool(
                "resize_shell_session",
                json!({
                    "project": "alpha",
                    "session": "s-00000000-1",
                    "columns": 90,
                    "rows": 30
                }),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "resize_shell_session");

        let res = client
            .call_tool(
                "close_shell_session",
                json!({"project": "alpha", "session": "s-00000000-1"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "close_shell_session");

        // 30-31: Host editor & LSP shim
        let res = client
            .call_tool(
                "open_editor",
                json!({"project": "alpha", "editor": "nvim", "terminal_profile": true}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "open_editor");

        let res = client
            .call_tool(
                "create_lsp_shim",
                json!({"project": "alpha", "program": "rust-analyzer"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "create_lsp_shim");

        // 32-41: Runtime, lifecycle, archive & run_command
        for project_tool in [
            "project_status",
            "runtime_activity",
            "start_project",
            "stop_project",
            "snapshot_project",
        ] {
            let res = client
                .call_tool(project_tool, json!({"project": "alpha"}), &mut called)
                .await;
            assert_tool_err(&res, project_tool);
        }

        let res = client
            .call_tool(
                "open_http_port",
                json!({"project": "alpha", "address": "127.0.0.1:8080"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "open_http_port");

        let res = client
            .call_tool(
                "apply_project",
                json!({"project": "alpha", "confirm": "wrong"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "apply_project");

        let res = client
            .call_tool(
                "export_project",
                json!({"project": "alpha", "output": "relative.phub.tar.zst"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "export_project");

        let res = client
            .call_tool(
                "import_project",
                json!({"archive": "relative.phub.tar.zst", "path": sandbox.root.join("ws-imp")}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "import_project");

        let res = client
            .call_tool(
                "run_command",
                json!({"project": "alpha", "argv": ["uname", "-s"], "timeout_seconds": 5}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "run_command");

        let bad_rc = client
            .call_tool(
                "run_command",
                json!({"project": "alpha", "argv": [], "timeout_seconds": 5}),
                &mut called,
            )
            .await;
        assert_invalid_params(&bad_rc, "run_command");

        // 42-51: GUI tools
        let res = client
            .call_tool("gui_enable", json!({"project": "alpha"}), &mut called)
            .await;
        assert_tool_err(&res, "gui_enable");
        let cfg = client
            .call_tool(
                "get_project_config",
                json!({"project": "alpha"}),
                &mut called,
            )
            .await;
        assert_eq!(
            cfg["result"]["structuredContent"]["config"]["capabilities"]["virtual_gui"],
            true
        );

        for gui_tool in [
            "gui_start",
            "gui_stop",
            "gui_view",
            "gui_list_windows",
            "gui_screenshot",
        ] {
            let res = client
                .call_tool(gui_tool, json!({"project": "alpha"}), &mut called)
                .await;
            assert_tool_err(&res, gui_tool);
        }

        let res = client
            .call_tool(
                "gui_click",
                json!({"project": "alpha", "x": 10, "y": 10}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "gui_click");

        let res = client
            .call_tool(
                "gui_type",
                json!({"project": "alpha", "text": "hello"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "gui_type");

        let res = client
            .call_tool(
                "gui_press_key",
                json!({"project": "alpha", "key": "Return"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "gui_press_key");

        let res = client
            .call_tool(
                "gui_focus_window",
                json!({"project": "alpha", "window_id": 1}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "gui_focus_window");

        // Verify -32602 consistency across GUI validation paths
        let bad_gui_type = client
            .call_tool(
                "gui_type",
                json!({"project": "alpha", "text": ""}),
                &mut called,
            )
            .await;
        assert_invalid_params(&bad_gui_type, "gui_type");

        let bad_gui_key = client
            .call_tool(
                "gui_press_key",
                json!({"project": "alpha", "key": "bad-key!"}),
                &mut called,
            )
            .await;
        assert_invalid_params(&bad_gui_key, "gui_press_key");

        let bad_gui_proj = client
            .call_tool("gui_start", json!({"project": "BAD"}), &mut called)
            .await;
        assert_invalid_params(&bad_gui_proj, "gui_start");

        // 52-53: Clean & delete confirmation guards
        let res = client
            .call_tool(
                "clean_project",
                json!({"project": "alpha", "confirm": "wrong"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "clean_project");

        let res = client
            .call_tool(
                "delete_project",
                json!({"project": "alpha", "confirm": "wrong"}),
                &mut called,
            )
            .await;
        assert_tool_err(&res, "delete_project");

        // Dynamic completeness check: every tool returned by tools/list was exercised via tools/call
        assert_eq!(called, listed, "tools/call coverage must match tools/list");

        client.close().await;
    })
    .await
    .expect("53-tool MCP stdio suite must finish");
}

#[tokio::test]
async fn empty_wayland_display_selects_kitty_for_open_editor_over_stdio() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let sandbox = TempSandbox::new();
        let ws = sandbox.root.join("ws-wl");
        let chosen = sandbox.root.join("chosen.txt");

        write_stub(
            &sandbox.bin_dir,
            "foot",
            &format!("echo foot >> '{}'", chosen.display()),
        );
        write_stub(
            &sandbox.bin_dir,
            "kitty",
            &format!("echo kitty >> '{}'", chosen.display()),
        );

        let mut client = McpClient::spawn(&sandbox, "");
        client.initialize().await;

        let mut called = BTreeSet::new();
        let created = client
            .call_tool(
                "create_project",
                json!({
                    "project": "wltest",
                    "path": ws,
                    "image": "docker.io/library/alpine:latest",
                    "options": {"start": false}
                }),
                &mut called,
            )
            .await;
        assert_tool_ok(&created, "create_project");

        let opened = client
            .call_tool(
                "open_editor",
                json!({"project": "wltest", "editor": "nvim"}),
                &mut called,
            )
            .await;
        assert_tool_ok(&opened, "open_editor");
        assert_eq!(
            fs::read_to_string(&chosen).expect("read stub log").trim(),
            "kitty"
        );

        client.close().await;
    })
    .await
    .expect("empty WAYLAND_DISPLAY stdio test must finish");
}
