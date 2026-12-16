//! Exported apps, persistent tmux shell sessions and host integration MCP handlers.

use std::{env, ffi::OsStr, process::Stdio};

use anyhow::{Context, Result, ensure};
use projecthub_core::{
    desktop_export::{AppIcon, AppOptions},
    lifecycle::Hub,
    local_http_url,
    registry::ProjectEntry,
    terminal::Emulator,
};
use rmcp::{ErrorData, model::CallToolResult};
use serde_json::{Value, json};

use super::{
    OUTPUT_LIMIT, bound_tail_str, launch_host,
    params::{
        AppParams, EditorParams, ExportAppParams, LspParams, OpenPortParams, OpenShellParams,
        ProjectParams, ShellInput, ShellParams, ShellResize,
    },
    project_query, runtime_summary, wait_for_startup,
};
use crate::workspace;

pub(super) async fn export_app(args: ExportAppParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        ensure!(
            args.host_icon.is_none() || args.guest_icon.is_none(),
            "Choose one icon source"
        );
        let icon = args
            .host_icon
            .as_deref()
            .map(AppIcon::Host)
            .or_else(|| args.guest_icon.as_deref().map(AppIcon::Container));
        let desktop = hub.export_app(
            &entry,
            &AppOptions {
                program: &args.program,
                id: args.id.as_deref(),
                replace: args.replace,
                args: &args.argv,
                label: args.label.as_deref(),
                icon,
            },
            |_| {},
        )?;
        Ok(json!({"project": entry.name, "launcher": desktop}))
    })
    .await
}

pub(super) async fn unexport_app(args: AppParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        Ok(json!({
            "project": entry.name,
            "app": args.app,
            "removed": hub.unexport_app(&entry, &args.app)?,
        }))
    })
    .await
}

pub(super) async fn list_apps(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        let sessions = workspace::Workspace::open(hub.data_path())?
            .map(|workspace| workspace.list())
            .transpose()?
            .unwrap_or_default();
        let apps: Vec<_> = hub
            .exported_apps(&entry)?
            .into_iter()
            .map(|(id, app)| {
                json!({
                    "app": id,
                    "state": workspace::app_state(&sessions, &entry.id, &id),
                    "label": app.label,
                    "launcher": app.desktop,
                })
            })
            .collect();
        Ok(json!({"project": entry.name, "apps": apps}))
    })
    .await
}

pub(super) async fn launch_app(args: AppParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        check_app(&hub, &entry, &args.app)?;
        let launched = managed_workspace(&hub)?.open_app(&entry, hub.data_path(), &args.app)?;
        Ok(json!({"project": entry.name, "app": args.app, "launched": launched}))
    })
    .await
}

pub(super) async fn app_logs(args: AppParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let workspace = active_app_workspace(&hub, &entry, &args.app)?;
        let raw_log = workspace.app_logs(&entry.id, &args.app)?;
        let truncated = raw_log.len() > OUTPUT_LIMIT;
        let log = bound_tail_str(&raw_log, OUTPUT_LIMIT);
        Ok(json!({
            "project": entry.name,
            "app": args.app,
            "log": log,
            "truncated": truncated,
        }))
    })
    .await
}

pub(super) async fn stop_app(args: AppParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let workspace = active_app_workspace(&hub, &entry, &args.app)?;
        workspace.stop_app(&entry.id, &args.app)?;
        Ok(json!({"project": entry.name, "app": args.app, "stopped": true}))
    })
    .await
}

pub(super) async fn list_shell_sessions(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        let sessions: Vec<_> = managed_workspace(&hub)?
            .list()?
            .into_iter()
            .filter(|item| item.project == entry.id && item.app.is_none())
            .map(|item| json!({"session": item.name, "failed": item.failed}))
            .collect();
        Ok(json!({"project": entry.name, "sessions": sessions}))
    })
    .await
}

pub(super) async fn open_shell_session(args: OpenShellParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let size = shell_size(args.columns.unwrap_or(100), args.rows.unwrap_or(28))?;
        let session = managed_workspace(&hub)?.open_shell(&entry, hub.data_path(), size)?;
        Ok(json!({"project": entry.name, "session": session}))
    })
    .await
}

pub(super) async fn read_shell_session(args: ShellParams) -> Result<CallToolResult, ErrorData> {
    shell_query(args.project, args.session, |workspace, session| {
        let raw_output = workspace.shell_output(session)?;
        let truncated = raw_output.len() > OUTPUT_LIMIT;
        let output = bound_tail_str(&raw_output, OUTPUT_LIMIT);
        Ok(json!({"output": output, "truncated": truncated}))
    })
    .await
}

pub(super) async fn send_shell_input(args: ShellInput) -> Result<CallToolResult, ErrorData> {
    shell_query(args.project, args.session, move |workspace, session| {
        let input = args.text.as_deref().unwrap_or("");
        ensure!(
            input.len() <= OUTPUT_LIMIT
                && !input
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t')),
            "Use at most 64 KiB of text without control characters other than newline and tab"
        );
        ensure!(
            args.keys.len() <= 32
                && args.keys.iter().all(|key| !key.is_empty()
                    && key.len() <= 24
                    && !key.starts_with('-')
                    && key
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))),
            "Use at most 32 terminal key names such as Enter or C-c"
        );
        ensure!(
            !input.is_empty() || !args.keys.is_empty(),
            "Provide text or terminal keys"
        );
        workspace.shell_input(session, args.text.as_deref(), &args.keys)?;
        Ok(json!({"sent": true}))
    })
    .await
}

pub(super) async fn resize_shell_session(args: ShellResize) -> Result<CallToolResult, ErrorData> {
    shell_query(args.project, args.session, move |workspace, session| {
        let (columns, rows) = shell_size(args.columns, args.rows)?;
        workspace.resize_shell(session, columns, rows)?;
        Ok(json!({"columns": columns, "rows": rows}))
    })
    .await
}

pub(super) async fn close_shell_session(args: ShellParams) -> Result<CallToolResult, ErrorData> {
    shell_query(args.project, args.session, |workspace, session| {
        workspace.close(session)?;
        Ok(json!({"closed": true}))
    })
    .await
}

pub(super) async fn open_http_port(args: OpenPortParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let activity = runtime_summary(&hub, &entry)?
            .activity
            .context("No runtime activity available")?;
        let address = args.address;
        ensure!(
            activity
                .published
                .iter()
                .any(|port| port.protocol == "tcp" && port.host == address)
                || (activity.host_network
                    && activity
                        .listeners
                        .iter()
                        .any(|listener| listener.protocol == "tcp" && listener.address == address)),
            "Choose a published TCP address or a TCP listener in host-network mode"
        );
        let url = local_http_url(address);
        let child = std::process::Command::new("xdg-open")
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .context("Open the host browser")?;
        let pid = wait_for_startup(child, "host browser")?;
        Ok(json!({"project": entry.name, "url": url, "launcher_pid": pid}))
    })
    .await
}

pub(super) async fn open_editor(args: EditorParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        ensure!(
            !(args.terminal_profile && args.attach_podman),
            "Choose a terminal profile or Podman attachment"
        );
        let editor = args.editor.name();
        ensure!(
            !args.terminal_profile || matches!(editor, "code" | "cursor"),
            "Terminal profiles are available for Code and Cursor"
        );
        ensure!(
            !args.attach_podman || editor == "code",
            "Podman attachment requires Code"
        );
        let mut command = vec!["code", &entry.name, "--editor", editor];
        if args.terminal_profile {
            command.push("--terminal-profile");
        }
        if args.attach_podman {
            command.push("--attach-podman");
        }
        let pid = if editor == "nvim" {
            let preferred = args
                .terminal
                .unwrap_or(hub.terminal_preferences(&entry)?.emulator);
            let window =
                select_terminal_emulator(preferred, env::var_os("WAYLAND_DISPLAY").as_deref());
            let (child, _) = crate::tui::spawn_terminal(&entry, window, &command)?;
            wait_for_startup(child, "terminal editor")?
        } else {
            launch_host(&command)?
        };
        Ok(json!({"project": entry.name, "launcher_pid": pid}))
    })
    .await
}

pub(super) async fn create_lsp_shim(args: LspParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        let path = hub.lsp_shim(&entry, &args.program, args.map_uris, |_| {})?;
        Ok(json!({"project": entry.name, "launcher": path}))
    })
    .await
}

fn select_terminal_emulator(preferred: Emulator, wayland_display: Option<&OsStr>) -> Emulator {
    match preferred {
        Emulator::Integrated if wayland_display.is_some_and(|value| !value.is_empty()) => {
            Emulator::Foot
        }
        Emulator::Integrated => Emulator::Kitty,
        other => other,
    }
}

fn check_app(hub: &Hub, entry: &ProjectEntry, app: &str) -> Result<()> {
    ensure!(
        hub.exported_apps(entry)?.contains_key(app),
        "No exported application named {app}"
    );
    Ok(())
}

fn active_app_workspace(
    hub: &Hub,
    entry: &ProjectEntry,
    app: &str,
) -> Result<workspace::Workspace> {
    check_app(hub, entry, app)?;
    let workspace = managed_workspace(hub)?;
    let listings = workspace.list()?;
    ensure!(
        workspace::app_state(&listings, &entry.id, app) != "Ready",
        "No background session for {app}; run launch_app first"
    );
    Ok(workspace)
}

fn managed_workspace(hub: &Hub) -> Result<workspace::Workspace> {
    workspace::Workspace::open(hub.data_path())?.context("Install tmux to manage project sessions")
}

fn shell_size(columns: u16, rows: u16) -> Result<(u16, u16)> {
    ensure!(
        (2..=500).contains(&columns) && (2..=150).contains(&rows),
        "Use 2–500 columns and 2–150 rows"
    );
    Ok((columns, rows))
}

async fn shell_query(
    project: String,
    session: String,
    operation: impl FnOnce(&workspace::Workspace, &str) -> Result<Value> + Send + 'static,
) -> Result<CallToolResult, ErrorData> {
    project_query(project, move |hub, entry| {
        ensure!(
            session.starts_with("s-")
                && session
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "Use a session returned by list_shell_sessions"
        );
        let workspace = managed_workspace(&hub)?;
        ensure!(
            workspace
                .list()?
                .into_iter()
                .any(|item| item.project == entry.id && item.app.is_none() && item.name == session),
            "The shell session does not belong to this project"
        );
        operation(&workspace, &session)
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn empty_wayland_display_is_treated_as_unset() {
        assert_eq!(
            select_terminal_emulator(Emulator::Integrated, None),
            Emulator::Kitty
        );
        assert_eq!(
            select_terminal_emulator(Emulator::Integrated, Some(OsStr::new(""))),
            Emulator::Kitty
        );
        assert_eq!(
            select_terminal_emulator(Emulator::Integrated, Some(OsStr::new("wayland-0"))),
            Emulator::Foot
        );
        assert_eq!(
            select_terminal_emulator(Emulator::Foot, Some(OsStr::new(""))),
            Emulator::Foot
        );
        assert_eq!(
            select_terminal_emulator(Emulator::Kitty, Some(OsStr::new("wayland-0"))),
            Emulator::Kitty
        );
    }

    #[test]
    fn bound_tail_str_respects_utf8_boundaries_and_limit() {
        let mut text = "a".repeat(OUTPUT_LIMIT - 1);
        text.push_str("éé");
        let bounded = bound_tail_str(&text, OUTPUT_LIMIT);
        assert!(bounded.len() <= OUTPUT_LIMIT);
        assert!(bounded.ends_with("éé"));
        assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());
    }
}
