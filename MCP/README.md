# ProjectHub MCP

`phub-mcp` is a standalone stdio server for ProjectHub. It exposes the same 56 tools as `phub mcp` (or filtered subsets via `--profile` / `--tools` to reduce client token costs) and shares the local registry, Podman containers, and tmux sessions. Run it as a regular Linux user with rootless Podman and `crun`. Use tmux for persistent shell tabs and background apps. [Architecture](../ARCHITECTURE.md)

## Install

Build from a ProjectHub checkout with Rust 1.100 or later. The installer writes `~/.local/bin/phub-mcp`. Use `--bin-dir DIRECTORY` to choose a different destination.

```sh
bash MCP/install.sh --source
```

For a GitHub release with a standalone asset, download `MCP/install.sh` (`setup-mcp.sh`) and run `bash setup-mcp.sh --release` (add `--static` for the statically linked musl binary, or `--profile core` when combined with `--codex`). Release downloads support x86-64 Linux, automatically fall back to static musl on incompatible glibc hosts, and verify SHA-256 checksums. [Releases](https://github.com/aToom13/ProjectHub/releases)

## Client configuration & profiles

Use `--profile` (or `PROJECTHUB_MCP_PROFILE`) to reduce the number of advertised tool schemas in the agent context:

| Profile | Tool count | Intended workflow |
| --- | --- | --- |
| `core` | 12 | Lifecycle, inspection, `run_command`, config, and security controls |
| `agent` | 19 | `core` plus `import_external_config` and persistent shell sessions |
| `web` | 29 | `agent` plus ports, runtime activity, apps, and tasks |
| `gui` | 35 | `agent` plus private X11/Wayland GUI inspection/input and app launchers |
| `robotics` | 29 | `agent` plus USB/serial/video devices, ports, and private GUI preview/screenshots |
| `all` (default) | 56 | Full tool surface |

Use `--tools tool_a,tool_b` to expose an explicit allowlist of tool names. Both `phub mcp --profile core` and `phub-mcp --profile core` accept the same flags.

Add `--codex` to the installer to register the binary when `codex` is available. The installer preserves an existing Codex entry. For manual registration in Codex, use either the standalone executable or the bundled server.

```sh
codex mcp add projecthub -- "$HOME/.local/bin/phub-mcp" --profile agent
```

The bundled equivalent takes the argument `mcp` after the path to `phub`. Run `codex mcp get projecthub` to inspect the launcher. Start a new client session to load updated tools. Cold image pulls, GUI provisioning, and portable exports can run longer than the client's default timeout. In Codex, set `tool_timeout_sec = 600` in the `[mcp_servers.projecthub]` table when needed.

A generic stdio client can use an absolute executable path as in this example. Set `PROJECTHUB_DATA_DIR` in the client environment if your CLI uses a separate registry.

```json
{
  "mcpServers": {
    "projecthub": {
      "command": "/home/you/.local/bin/phub-mcp",
      "args": []
    }
  }
}
```

## Operations

| Area | Tools |
| --- | --- |
| Discovery and live ports | `list_projects`, `project_status`, `runtime_activity`, `open_http_port`, `doctor` |
| Create, import, and security | `create_project`, `register_project`, `import_external_config`, `get_project_config`, `update_project_config`, `get_project_security`, `update_project_security`, `get_project_settings`, `set_project_settings` |
| Catalog | `list_templates`, `list_images`, `environment_catalog` |
| Lifecycle | `start_project`, `stop_project`, `apply_project`, `clean_project`, `delete_project` |
| Tasks | `list_tasks`, `set_task`, `remove_task` |
| Shells and commands | `run_command`, `open_shell_session`, `list_shell_sessions`, `read_shell_session`, `send_shell_input`, `resize_shell_session`, `close_shell_session` |
| Applications | `export_app`, `unexport_app`, `list_apps`, `launch_app`, `app_logs`, `stop_app` |
| Private display | `gui_enable`, `gui_start`, `gui_stop`, `gui_view`, `gui_list_windows`, `gui_screenshot`, `gui_click`, `gui_type`, `gui_press_key`, `gui_focus_window` |
| Hardware and editors | `scan_devices`, `attach_device`, `detach_device`, `open_editor`, `create_lsp_shim` |
| Backup and transfer | `snapshot_project`, `export_project`, `import_project` |

### Configuration and tasks

Use `list_projects` to find the registered name. `update_project_config` replaces complete top-level fields such as `services`, `capabilities`, or `env`. Read the current values first when changing one property inside a field. Use null to remove a field. Call `project_status` after saving to check drift. `apply_project`, `clean_project`, and `delete_project` require the exact project name in `confirm`. Snapshot important writable-layer data before applying changes. Export a complete archive while the saved configuration matches the runtime. [Data-retention rules](../docs/backup-and-transfer.md)

The following arguments save a daily task with `set_task`. Apply the project to activate it, then inspect `runtime_activity` for live task state and port ownership.

```json
{
  "project": "robot",
  "name": "backup",
  "task": {
    "trigger": "daily",
    "at": "13:00",
    "timezone": "Europe/Istanbul",
    "command": "./backup.sh"
  }
}
```

### Processes and terminal tabs

`run_command` takes a literal argument array. It can start a stopped project and run its first-start setup. Output retains up to 64 KiB per stream. The tool returns `exit_code`, `timed_out`, `stdout`, `stderr`, and truncation flags. Specify `timeout_seconds` from 1 to 600, with a default of 180. The guest needs `timeout` and `setsid`. Container root commands follow the CLI root policy. Use a user-owned password file with private permissions for `set_project_settings`.

For interactive programs, open or select a persistent session. Use `send_shell_input` with `text` and an optional key list such as `["Enter"]`. Read a terminal excerpt with `read_shell_session`. The same tab can be opened from the TUI. [Dashboard controls](../docs/usage.md#dashboard-and-guest-controls)

### Applications, ports, and archives

- Use `export_app` with a guest `program`, an optional launcher `id`, and literal `argv`. Pass the exported ID as `app` to launch it, read its logs, or stop it. `list_apps` reports the background state. [Desktop launchers](../docs/integrations.md#desktop-application-launchers)
- Read `runtime_activity` for published host addresses and listener ownership. Pass an address exactly as listed to `open_http_port`. The supported addresses are published TCP endpoints and TCP listeners in host-network projects. [Network configuration](../docs/configuration.md#services)
- For transfer, pass an absolute `output` path to `export_project`. An optional `snapshot` tag selects the main image layer. Restore with `import_project` using absolute `archive` and new workspace `path` values. [Export and import](../docs/backup-and-transfer.md#export-and-import-behavior)

### Private GUI

Enable the private screen, apply the project, and call `gui_start`. Launch a guest GUI application and list windows. Use IDs from `gui_list_windows` with `gui_focus_window`. `gui_click` accepts zero-based coordinates in the full PNG from `gui_screenshot`. `gui_type` accepts up to 4,096 bytes of text without control characters. `gui_press_key` accepts XKB names such as `Return` with optional `ctrl`, `shift`, `alt`, and `logo` modifiers. `gui_view` launches the optional read-only preview on the host. [GUI and preview dependencies](../docs/integrations.md#private-graphical-sessions)

Use a trusted local client and trusted workspaces. Tools can read configuration values and run guest commands under the project's configured capabilities. Preview, browser, and editor tools can open host windows. [Trust boundaries](../ARCHITECTURE.md#cross-cutting-rules)
