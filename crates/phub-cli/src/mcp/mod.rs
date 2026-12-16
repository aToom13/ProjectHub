//! Local stdio tools backed by the ProjectHub registry.

mod exec;
mod gui;
mod params;
mod profile;
mod projects;
mod sessions;

pub(crate) use self::profile::McpProfile;

use std::{
    env,
    path::Path,
    process::Stdio,
    sync::{Arc, Condvar, Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use projecthub_core::{
    config::validate_name,
    lifecycle::{Hub, ProjectSummary},
    registry::ProjectEntry,
};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::CallToolResult,
    tool, tool_handler, tool_router,
    transport::stdio,
};
use serde_json::{Value, json};

use self::params::{
    AppParams, CatalogParams, CleanParams, ClickParams, ConfigPatch, ConfirmParams, CreateParams,
    DeviceParams, EditorParams, ExportAppParams, ExportParams, GuiFocusParams, GuiKeyParams,
    ImportExternalParams, ImportParams, LspParams, NamedTask, OpenPortParams, OpenShellParams,
    PathParams, ProjectParams, RunParams, SecurityUpdateParams, SetTaskParams, SettingsParams,
    ShellInput, ShellParams, ShellResize, SnapshotParams, TypeParams,
};

pub(super) const OUTPUT_LIMIT: usize = 64 * 1024;
const MAX_BACKGROUND_CHILDREN: usize = 64;
const STARTUP_PROBE_STEPS: usize = 10;
const STARTUP_PROBE_INTERVAL: Duration = Duration::from_millis(25);

type ReaperHandle = Arc<(Mutex<Vec<std::process::Child>>, Condvar)>;
static REAPER: OnceLock<ReaperHandle> = OnceLock::new();

pub(crate) fn run(
    profile: Option<McpProfile>,
    tools: Option<Vec<String>>,
    allow_security_escalation: bool,
) -> Result<()> {
    let server = ProjectHub::new(profile, tools, allow_security_escalation)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let service = server.serve(stdio()).await?;
            service.waiting().await?;
            Ok(())
        })
}

#[derive(Clone)]
struct ProjectHub {
    tool_router: ToolRouter<Self>,
    allow_security_escalation: bool,
}

impl ProjectHub {
    fn new(
        profile: Option<McpProfile>,
        tools: Option<Vec<String>>,
        allow_security_escalation: bool,
    ) -> Result<Self> {
        let mut tool_router = Self::tool_router();
        profile::filter_router(&mut tool_router, profile, tools)?;
        Ok(Self {
            tool_router,
            allow_security_escalation,
        })
    }
}

#[tool_router]
impl ProjectHub {
    #[tool(
        description = "Create and register a new local workspace with optional catalog packages, access settings and startup"
    )]
    async fn create_project(
        &self,
        Parameters(args): Parameters<CreateParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::create_project(args).await
    }

    #[tool(
        description = "Register an existing trusted local workspace, using its YAML or provisioning a new configuration"
    )]
    async fn register_project(
        &self,
        Parameters(args): Parameters<PathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::register_project(args).await
    }

    #[tool(description = "Start a registered project and its sidecars")]
    async fn start_project(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::start_project(args).await
    }

    #[tool(
        description = "Stop a project's runtime, background applications and attached shell sessions"
    )]
    async fn stop_project(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::stop_project(args).await
    }

    #[tool(
        description = "Apply projecthub.yaml, replacing the runtime and retaining the isolated home"
    )]
    async fn apply_project(
        &self,
        Parameters(args): Parameters<ConfirmParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::apply_project(args).await
    }

    #[tool(description = "Snapshot a project's writable container layer as a local image")]
    async fn snapshot_project(
        &self,
        Parameters(args): Parameters<SnapshotParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::snapshot_project(args).await
    }

    #[tool(
        description = "Export a portable project archive. Running project containers stop temporarily"
    )]
    async fn export_project(
        &self,
        Parameters(args): Parameters<ExportParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::export_project(args).await
    }

    #[tool(description = "Restore an archive into a new local workspace and register it")]
    async fn import_project(
        &self,
        Parameters(args): Parameters<ImportParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::import_project(args).await
    }

    #[tool(
        description = "Permanently remove a registered workspace and environment. Pass the exact name in confirm"
    )]
    async fn delete_project(
        &self,
        Parameters(args): Parameters<ConfirmParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::delete_project(args).await
    }

    #[tool(
        description = "Remove runtime, isolated HOME, service data and launchers while keeping the workspace. Confirm with the exact project name"
    )]
    async fn clean_project(
        &self,
        Parameters(args): Parameters<CleanParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::clean_project(args).await
    }

    #[tool(
        description = "Read projecthub.yaml including build, services, tasks, capabilities and environment values"
    )]
    async fn get_project_config(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::get_project_config(args).await
    }

    #[tool(
        description = "Validate and replace selected top-level projecthub.yaml settings. Apply separately to rebuild the runtime"
    )]
    async fn update_project_config(
        &self,
        Parameters(args): Parameters<ConfigPatch>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::update_project_config(args).await
    }

    #[tool(
        description = "List the saved start, interval, hourly, daily and shutdown tasks for a project"
    )]
    async fn list_tasks(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::list_tasks(args).await
    }

    #[tool(
        description = "Add or replace a named start, interval, hourly, daily or shutdown task. Apply separately to activate it"
    )]
    async fn set_task(
        &self,
        Parameters(args): Parameters<SetTaskParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::set_task(args).await
    }

    #[tool(
        description = "Remove a named task from project configuration. Apply separately to update the running environment"
    )]
    async fn remove_task(
        &self,
        Parameters(args): Parameters<NamedTask>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::remove_task(args).await
    }

    #[tool(
        description = "List published ports, actual TCP/UDP listeners and their owning processes, sidecars and live task state"
    )]
    async fn runtime_activity(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::runtime_activity(args).await
    }

    #[tool(
        description = "Open a project's published TCP address or host-network TCP listener in the host browser over HTTP"
    )]
    async fn open_http_port(
        &self,
        Parameters(args): Parameters<OpenPortParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::open_http_port(args).await
    }

    #[tool(description = "List built-in and user workspace templates")]
    async fn list_templates(&self) -> Result<CallToolResult, ErrorData> {
        projects::list_templates().await
    }

    #[tool(description = "List OCI images available in the local Podman image store")]
    async fn list_images(&self) -> Result<CallToolResult, ErrorData> {
        projects::list_images().await
    }

    #[tool(
        description = "List supported OS profiles, packages and development defaults. Optionally filter packages by OS"
    )]
    async fn environment_catalog(
        &self,
        Parameters(args): Parameters<CatalogParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::environment_catalog(args).await
    }

    #[tool(
        description = "Read the project's selected terminal and shell and whether root is password-protected"
    )]
    async fn get_project_settings(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::get_project_settings(args).await
    }

    #[tool(
        description = "Change terminal or shell preferences, or set or clear the root password policy using a private file"
    )]
    async fn set_project_settings(
        &self,
        Parameters(args): Parameters<SettingsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::set_project_settings(args).await
    }

    #[tool(
        description = "Discover serial, USB, camera and controller devices available on the host"
    )]
    async fn scan_devices(&self) -> Result<CallToolResult, ErrorData> {
        projects::scan_devices().await
    }

    #[tool(
        description = "Save a host device passthrough for a project. Apply separately to attach it"
    )]
    async fn attach_device(
        &self,
        Parameters(args): Parameters<DeviceParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::attach_device(args).await
    }

    #[tool(
        description = "Remove a host device passthrough from project configuration. Apply separately to detach it"
    )]
    async fn detach_device(
        &self,
        Parameters(args): Parameters<DeviceParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::detach_device(args).await
    }

    #[tool(
        description = "Enable a project's private GUI and isolated networking in projecthub.yaml. Apply before starting the screen"
    )]
    async fn gui_enable(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_enable(args).await
    }

    #[tool(
        description = "Export a project application as a desktop launcher and register it for background management"
    )]
    async fn export_app(
        &self,
        Parameters(args): Parameters<ExportAppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::export_app(args).await
    }

    #[tool(description = "Remove an exported desktop launcher and its registration")]
    async fn unexport_app(
        &self,
        Parameters(args): Parameters<AppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::unexport_app(args).await
    }

    #[tool(
        description = "List exported applications, launcher paths and current background states"
    )]
    async fn list_apps(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::list_apps(args).await
    }

    #[tool(description = "Launch an exported application in a project-owned background session")]
    async fn launch_app(
        &self,
        Parameters(args): Parameters<AppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::launch_app(args).await
    }

    #[tool(
        description = "Read output and exit status from an exported application's background session"
    )]
    async fn app_logs(
        &self,
        Parameters(args): Parameters<AppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::app_logs(args).await
    }

    #[tool(description = "Stop a project-owned background application session")]
    async fn stop_app(
        &self,
        Parameters(args): Parameters<AppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::stop_app(args).await
    }

    #[tool(
        description = "List the project's persistent interactive shell tabs shared with the TUI"
    )]
    async fn list_shell_sessions(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::list_shell_sessions(args).await
    }

    #[tool(
        description = "Open a persistent interactive guest shell tab that the TUI can reattach to"
    )]
    async fn open_shell_session(
        &self,
        Parameters(args): Parameters<OpenShellParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::open_shell_session(args).await
    }

    #[tool(
        description = "Read the visible terminal and up to 200 prior lines from a project shell tab"
    )]
    async fn read_shell_session(
        &self,
        Parameters(args): Parameters<ShellParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::read_shell_session(args).await
    }

    #[tool(
        description = "Paste text and then send terminal keys to a project shell tab. Send Enter explicitly to submit a command"
    )]
    async fn send_shell_input(
        &self,
        Parameters(args): Parameters<ShellInput>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::send_shell_input(args).await
    }

    #[tool(description = "Resize a persistent project shell tab")]
    async fn resize_shell_session(
        &self,
        Parameters(args): Parameters<ShellResize>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::resize_shell_session(args).await
    }

    #[tool(description = "Close a persistent project shell tab")]
    async fn close_shell_session(
        &self,
        Parameters(args): Parameters<ShellParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::close_shell_session(args).await
    }

    #[tool(
        description = "Request a supported host editor to open the workspace or attach to its Podman container"
    )]
    async fn open_editor(
        &self,
        Parameters(args): Parameters<EditorParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::open_editor(args).await
    }

    #[tool(description = "Create a host LSP launcher for a project guest executable")]
    async fn create_lsp_shim(
        &self,
        Parameters(args): Parameters<LspParams>,
    ) -> Result<CallToolResult, ErrorData> {
        sessions::create_lsp_shim(args).await
    }

    #[tool(description = "Open a read-only host window showing the project's private screen")]
    async fn gui_view(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_view(args).await
    }

    #[tool(description = "Start the private screen for a project with virtual_gui enabled")]
    async fn gui_start(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_start(args).await
    }

    #[tool(description = "Stop the project's private screen and close its GUI windows")]
    async fn gui_stop(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_stop(args).await
    }

    #[tool(description = "List native Wayland and X11 windows on the project's private screen")]
    async fn gui_list_windows(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_list_windows(args).await
    }

    #[tool(description = "Return a PNG image of the project's private screen")]
    async fn gui_screenshot(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_screenshot(args).await
    }

    #[tool(description = "Left-click a pixel on the project's private screen")]
    async fn gui_click(
        &self,
        Parameters(args): Parameters<ClickParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_click(args).await
    }

    #[tool(description = "Type text into the focused window on the project's private screen")]
    async fn gui_type(
        &self,
        Parameters(args): Parameters<TypeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_type(args).await
    }

    #[tool(
        description = "Press an XKB key with optional modifiers on the project's private screen"
    )]
    async fn gui_press_key(
        &self,
        Parameters(args): Parameters<GuiKeyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_press_key(args).await
    }

    #[tool(description = "Focus a window on the project's private screen by its listed ID")]
    async fn gui_focus_window(
        &self,
        Parameters(args): Parameters<GuiFocusParams>,
    ) -> Result<CallToolResult, ErrorData> {
        gui::gui_focus_window(args).await
    }

    #[tool(description = "List registered local Podman projects and their service states")]
    async fn list_projects(&self) -> Result<CallToolResult, ErrorData> {
        projects::list_projects().await
    }

    #[tool(
        description = "Inspect a registered project's workspace, runtime, host connections, and drift"
    )]
    async fn project_status(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::project_status(args).await
    }

    #[tool(description = "Check rootless Podman, permissions, graphics and audio connections")]
    async fn doctor(&self) -> Result<CallToolResult, ErrorData> {
        projects::doctor().await
    }

    #[tool(
        description = "Run a non-interactive command as the project's regular guest user and capture output and exit status"
    )]
    async fn run_command(
        &self,
        Parameters(args): Parameters<RunParams>,
    ) -> Result<CallToolResult, ErrorData> {
        exec::run_command_tool(args).await
    }

    #[tool(
        description = "Inspect a project's isolation and capability settings (network, IPC, GPU, GUI, audio, USB, groups, SELinux)"
    )]
    async fn get_project_security(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::get_project_security(args).await
    }

    #[tool(
        description = "Update a project's isolation preset or individual security capabilities without overwriting unrelated YAML"
    )]
    async fn update_project_security(
        &self,
        Parameters(args): Parameters<SecurityUpdateParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::update_project_security(args, self.allow_security_escalation).await
    }

    #[tool(
        description = "Import a Docker/Podman Compose or Dev Container workspace configuration into projecthub.yaml and register it"
    )]
    async fn import_external_config(
        &self,
        Parameters(args): Parameters<ImportExternalParams>,
    ) -> Result<CallToolResult, ErrorData> {
        projects::import_external_config(args).await
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "projecthub",
    instructions = "Use list_projects to find an explicit project name. Only run commands in trusted local ProjectHub workspaces."
)]
impl ServerHandler for ProjectHub {}

pub(super) fn bound_tail_str(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

pub(super) fn launch_host(command: &[&str]) -> Result<u32> {
    let child = std::process::Command::new(env::current_exe()?)
        .args(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .context("Launch the host integration")?;
    wait_for_startup(child, "host integration")
}

pub(super) fn wait_for_startup(mut child: std::process::Child, label: &str) -> Result<u32> {
    let pid = child.id();
    for _ in 0..STARTUP_PROBE_STEPS {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("Check {label} startup"))?
        {
            ensure!(status.success(), "{label} failed to start ({status})");
            return Ok(pid);
        }
        std::thread::sleep(STARTUP_PROBE_INTERVAL);
    }
    reap_in_background(child)?;
    Ok(pid)
}

fn reaper_sync() -> &'static ReaperHandle {
    REAPER.get_or_init(|| {
        let handle = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let worker = Arc::clone(&handle);
        let _ = std::thread::Builder::new()
            .name("phub-mcp-reaper".into())
            .spawn(move || reaper_loop(&worker));
        handle
    })
}

fn reaper_loop(handle: &ReaperHandle) {
    let (lock, condvar) = &**handle;
    let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        if guard.is_empty() {
            guard = condvar
                .wait(guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        } else {
            guard = condvar
                .wait_timeout(guard, Duration::from_millis(250))
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }
}

pub(super) fn reap_in_background(mut child: std::process::Child) -> Result<u32> {
    let pid = child.id();
    if matches!(child.try_wait(), Ok(Some(_))) {
        return Ok(pid);
    }
    let handle = reaper_sync();
    let (lock, condvar) = &**handle;
    let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.retain_mut(|entry| matches!(entry.try_wait(), Ok(None)));
    ensure!(
        guard.len() < MAX_BACKGROUND_CHILDREN,
        "Too many background launcher processes are still running"
    );
    guard.push(child);
    condvar.notify_one();
    Ok(pid)
}

pub(super) fn runtime_summary(hub: &Hub, entry: &ProjectEntry) -> Result<ProjectSummary> {
    hub.overview_with_activity(&entry.id)?
        .into_iter()
        .find(|summary| summary.id == entry.id)
        .context("Project registration changed during the request")
}

pub(super) fn pending_config(hub: &Hub, entry: &ProjectEntry) -> Result<Value> {
    let status = hub.status(entry)?;
    Ok(json!({
        "project": entry.name,
        "saved": true,
        "state": status.state,
        "apply_needed": status.drift,
    }))
}

pub(super) fn settings(hub: &Hub, entry: &ProjectEntry) -> Result<Value> {
    Ok(json!({
        "project": entry.name,
        "terminal": hub.terminal_preferences(entry)?,
        "root_password_set": hub.has_root_password(entry)?,
    }))
}

pub(super) async fn query(
    operation: impl FnOnce() -> Result<Value> + Send + 'static,
) -> Result<CallToolResult, ErrorData> {
    tool_result(move || operation().map(CallToolResult::structured)).await
}

pub(super) async fn project_query(
    name: String,
    operation: impl FnOnce(Hub, ProjectEntry) -> Result<Value> + Send + 'static,
) -> Result<CallToolResult, ErrorData> {
    project_tool_result(name, move |hub, entry| {
        operation(hub, entry).map(CallToolResult::structured)
    })
    .await
}

pub(super) async fn project_tool_result(
    name: String,
    operation: impl FnOnce(Hub, ProjectEntry) -> Result<CallToolResult> + Send + 'static,
) -> Result<CallToolResult, ErrorData> {
    validate_name(&name).map_err(|err| ErrorData::invalid_params(format!("{err:#}"), None))?;
    tool_result(move || {
        let hub = Hub::open()?;
        let entry = hub.resolve(Some(&name), Path::new(""))?;
        operation(hub, entry)
    })
    .await
}

pub(super) async fn tool_result(
    operation: impl FnOnce() -> Result<CallToolResult> + Send + 'static,
) -> Result<CallToolResult, ErrorData> {
    match tokio::task::spawn_blocking(operation).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Ok(CallToolResult::structured_error(
            json!({"error": format!("{err:#}")}),
        )),
        Err(err) => Err(ErrorData::internal_error(
            format!("ProjectHub worker: {err}"),
            None,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_for_startup_reports_immediate_failure_and_accepts_zero_exit() {
        let ok = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .expect("spawn ok");
        wait_for_startup(ok, "test").expect("exit 0 should succeed");

        let fail = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .spawn()
            .expect("spawn fail");
        let err = wait_for_startup(fail, "test").expect_err("exit 7 must fail");
        assert!(format!("{err:#}").contains("failed to start"), "{err:#}");
    }

    #[test]
    fn mcp_profiles_reference_only_registered_tools_with_expected_counts() {
        let all_router = ProjectHub::tool_router();
        let all_names: std::collections::BTreeSet<String> = all_router
            .list_all()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect();
        assert_eq!(all_names.len(), 56);

        for (profile, expected_len) in [
            (McpProfile::All, 56),
            (McpProfile::Core, 12),
            (McpProfile::Agent, 19),
            (McpProfile::Web, 29),
            (McpProfile::Gui, 35),
            (McpProfile::Robotics, 29),
        ] {
            if let Some(allowed) = profile.allowed_tools() {
                for name in &allowed {
                    assert!(
                        all_names.contains(*name),
                        "profile {profile:?} references unknown tool {name}"
                    );
                }
            }
            let hub = ProjectHub::new(Some(profile), None, false).expect("build filtered router");
            assert_eq!(
                hub.tool_router.list_all().len(),
                expected_len,
                "unexpected count for {profile:?}"
            );
        }

        let explicit = ProjectHub::new(
            Some(McpProfile::Core),
            Some(vec!["list_projects".into(), "get_project_security".into()]),
            false,
        )
        .expect("explicit tools should filter cleanly");
        assert_eq!(explicit.tool_router.list_all().len(), 2);
        assert!(
            ProjectHub::new(None, Some(vec!["does_not_exist".into()]), false).is_err(),
            "unknown tool name must fail fast"
        );
    }
}
