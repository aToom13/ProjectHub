//! Local stdio tools backed by the ProjectHub registry.

use std::{
    env, fs,
    io::{self, Read},
    net::SocketAddr,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use projecthub_core::{
    config::{Access, validate_name},
    desktop_export::{AppIcon, AppOptions},
    devices,
    lifecycle::{Hub, RegisterOptions},
    local_http_url,
    probe::doctor,
    provisioning::{Base, Package, Provisioning},
    registry::ProjectEntry,
    runner::SystemRunner,
    tasks::Task,
    terminal::{Emulator, Shell},
};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use rustix::{
    fs::{Mode, OFlags, open},
    process::{Pid, Signal, geteuid, kill_process_group},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use zeroize::Zeroizing;

use crate::{
    HostEditor,
    gui::{self, Session},
    workspace,
};

const OUTPUT_LIMIT: usize = 64 * 1024;
const DEFAULT_TIMEOUT: u64 = 180;
const MAX_TIMEOUT: u64 = 600;

// BusyBox timeout signals only its child. Put the command in its own
// guest process group so its ordinary subprocesses also receive the deadline.
const GUEST_COMMAND: &str = r#"
on_timeout() {
    kill -s TERM -- "-$pid" 2>/dev/null || :
    sleep 0.2
    kill -s KILL -- "-$pid" 2>/dev/null || :
    wait "$pid" 2>/dev/null || :
    exit 124
}
setsid -- "$@" &
pid=$!
trap on_timeout TERM
wait "$pid"
"#;

pub(crate) fn run() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let service = ProjectHub.serve(stdio()).await?;
            service.waiting().await?;
            Ok(())
        })
}

#[derive(Clone)]
struct ProjectHub;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectParams {
    /// Explicit registered ProjectHub project name.
    project: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateParams {
    project: String,
    /// Absolute path to the new workspace.
    path: PathBuf,
    /// Built-in or user template, such as ubuntu or python.
    template: Option<String>,
    /// Explicit OCI image, if needed.
    image: Option<String>,
    /// Catalog and access settings for the new workspace.
    options: Option<SetupOptions>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PathParams {
    /// Absolute path to the workspace directory.
    path: PathBuf,
    /// Override the folder name when creating new configuration.
    project: Option<String>,
    template: Option<String>,
    image: Option<String>,
    /// Options used when generating new configuration for this folder.
    options: Option<SetupOptions>,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct SetupOptions {
    os: Option<Base>,
    packages: Vec<Package>,
    skip_packages: Vec<Package>,
    access: Option<Access>,
    emulator: Option<Emulator>,
    shell: Option<Shell>,
    start: bool,
}

impl SetupOptions {
    fn registration<'a>(
        &self,
        template: Option<&'a str>,
        image: Option<&'a str>,
    ) -> RegisterOptions<'a> {
        RegisterOptions {
            template,
            image,
            access: self.access,
            start: false,
        }
    }

    fn provisioning(&self) -> Provisioning<'_> {
        Provisioning {
            base: self.os,
            packages: &self.packages,
            excluded_defaults: &self.skip_packages,
        }
    }

    fn finish(&self, hub: &Hub, entry: &ProjectEntry) -> Result<Value> {
        if self.emulator.is_some() || self.shell.is_some() {
            hub.set_terminal_preferences(entry, self.emulator, self.shell)?;
        }
        if self.start {
            hub.start(entry, |_| {})?;
        }
        Ok(json!({"project": entry.name, "workspace": entry.workspace_path, "started": self.start}))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfirmParams {
    project: String,
    /// The exact registered project name, as confirmation.
    confirm: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SnapshotParams {
    project: String,
    tag: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExportParams {
    project: String,
    /// Absolute output path for the archive.
    output: PathBuf,
    snapshot: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportParams {
    /// Absolute path to a trusted ProjectHub archive.
    archive: PathBuf,
    /// Absolute path to a new workspace directory.
    path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunParams {
    /// Explicit registered ProjectHub project name.
    project: String,
    /// Guest executable followed by its literal arguments.
    argv: Vec<String>,
    /// Maximum command duration in seconds, from 1 to 600. Defaults to 180.
    timeout_seconds: Option<u64>,
    /// Run as container root when the project's root policy allows noninteractive access.
    #[serde(default)]
    root: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfigPatch {
    project: String,
    /// Complete values for the top-level YAML fields to replace. Null removes a field.
    patch: serde_json::Map<String, Value>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTaskParams {
    project: String,
    name: String,
    task: Task,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NamedTask {
    project: String,
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CleanParams {
    project: String,
    /// The exact registered project name, as confirmation.
    confirm: String,
    #[serde(default)]
    prune_image: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SettingsParams {
    project: String,
    emulator: Option<Emulator>,
    shell: Option<Shell>,
    /// Absolute path to a private regular file with the root password on one line.
    root_password_file: Option<PathBuf>,
    #[serde(default)]
    clear_root_password: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeviceParams {
    project: String,
    path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AppParams {
    project: String,
    app: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExportAppParams {
    project: String,
    program: String,
    id: Option<String>,
    label: Option<String>,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    argv: Vec<String>,
    host_icon: Option<PathBuf>,
    guest_icon: Option<PathBuf>,
}

impl HostEditor {
    fn name(&self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Cursor => "cursor",
            Self::Zed => "zed",
            Self::Nvim => "nvim",
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditorParams {
    project: String,
    editor: HostEditor,
    #[serde(default)]
    terminal_profile: bool,
    #[serde(default)]
    attach_podman: bool,
    /// Terminal window to use for Neovim.
    terminal: Option<Emulator>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LspParams {
    project: String,
    program: String,
    #[serde(default)]
    map_uris: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CatalogParams {
    /// Optional OS to filter packages for.
    os: Option<Base>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenPortParams {
    project: String,
    /// Exact host socket address from runtime_activity.
    address: SocketAddr,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenShellParams {
    project: String,
    columns: Option<u16>,
    rows: Option<u16>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShellParams {
    project: String,
    session: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShellInput {
    project: String,
    session: String,
    /// Literal UTF-8 text to type into the shell, without terminal control characters.
    text: Option<String>,
    /// Terminal key names such as Enter, Up, Tab, Escape or C-c.
    #[serde(default)]
    keys: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShellResize {
    project: String,
    session: String,
    columns: u16,
    rows: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClickParams {
    /// Explicit registered ProjectHub project name.
    project: String,
    /// Horizontal pixel in the project's screenshot, starting at zero.
    x: u16,
    /// Vertical pixel in the project's screenshot, starting at zero.
    y: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TypeParams {
    /// Explicit registered ProjectHub project name.
    project: String,
    /// Text to type into the focused project window, without control characters.
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GuiKeyParams {
    project: String,
    /// XKB key name, such as Return, Escape, F5 or a.
    key: String,
    /// Hold any of ctrl, shift, alt and logo when pressing the key.
    #[serde(default)]
    modifiers: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GuiFocusParams {
    project: String,
    /// Window ID returned by gui_list_windows.
    window_id: u64,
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
        query(move || {
            ensure!(args.path.is_absolute(), "Use an absolute workspace path");
            let hub = Hub::open()?;
            let setup = args.options.unwrap_or_default();
            let entry = hub.create_provisioned(
                &args.project,
                &args.path,
                &setup.registration(args.template.as_deref(), args.image.as_deref()),
                &setup.provisioning(),
                |_| {},
            )?;
            setup.finish(&hub, &entry)
        })
        .await
    }

    #[tool(
        description = "Register an existing trusted local workspace, using its YAML or provisioning a new configuration"
    )]
    async fn register_project(
        &self,
        Parameters(args): Parameters<PathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            ensure!(args.path.is_absolute(), "Use an absolute workspace path");
            let hub = Hub::open()?;
            let setup = args.options.unwrap_or_default();
            let entry = hub.init_provisioned(
                &args.path,
                args.project.as_deref(),
                &setup.registration(args.template.as_deref(), args.image.as_deref()),
                &setup.provisioning(),
                |_| {},
            )?;
            setup.finish(&hub, &entry)
        })
        .await
    }

    #[tool(description = "Start a registered project and its sidecars")]
    async fn start_project(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| {
            hub.start(&entry, |_| {})?;
            Ok(json!({"project": entry.name, "started": true}))
        })
        .await
    }

    #[tool(
        description = "Stop a project's runtime, background applications and attached shell sessions"
    )]
    async fn stop_project(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| {
            hub.stop(&entry)?;
            workspace::close_project(&hub, &entry)?;
            Ok(json!({"project": entry.name, "stopped": true}))
        })
        .await
    }

    #[tool(
        description = "Apply projecthub.yaml, replacing the runtime and retaining the isolated home"
    )]
    async fn apply_project(
        &self,
        Parameters(args): Parameters<ConfirmParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            ensure!(
                args.confirm == entry.name,
                "Pass the exact project name in confirm"
            );
            hub.apply(&entry, |_| {})?;
            workspace::close_project(&hub, &entry)?;
            Ok(json!({"project": entry.name, "applied": true}))
        })
        .await
    }

    #[tool(description = "Snapshot a project's writable container layer as a local image")]
    async fn snapshot_project(
        &self,
        Parameters(args): Parameters<SnapshotParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            let image = hub.snapshot(&entry, args.tag.as_deref(), |_| {})?;
            Ok(json!({"project": entry.name, "image": image}))
        })
        .await
    }

    #[tool(
        description = "Export a portable project archive. Running project containers stop temporarily"
    )]
    async fn export_project(
        &self,
        Parameters(args): Parameters<ExportParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            ensure!(args.output.is_absolute(), "Use an absolute archive path");
            hub.export_project(&entry, &args.output, args.snapshot.as_deref(), |_| {})?;
            Ok(json!({"project": entry.name, "archive": args.output}))
        })
        .await
    }

    #[tool(description = "Restore an archive into a new local workspace and register it")]
    async fn import_project(
        &self,
        Parameters(args): Parameters<ImportParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            ensure!(
                args.path.is_absolute() && args.archive.is_absolute(),
                "Use absolute archive and workspace paths"
            );
            let entry = Hub::open()?.import_project(&args.archive, &args.path)?;
            Ok(json!({"project": entry.name, "workspace": entry.workspace_path}))
        })
        .await
    }

    #[tool(
        description = "Permanently remove a registered workspace and environment. Pass the exact name in confirm"
    )]
    async fn delete_project(
        &self,
        Parameters(args): Parameters<ConfirmParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            ensure!(
                args.confirm == entry.name,
                "Pass the exact project name in confirm"
            );
            workspace::close_project(&hub, &entry)?;
            hub.delete(&entry)?;
            Ok(json!({"project": entry.name, "deleted": true}))
        })
        .await
    }

    #[tool(
        description = "Remove runtime, isolated HOME, service data and launchers while keeping the workspace. Confirm with the exact project name"
    )]
    async fn clean_project(
        &self,
        Parameters(args): Parameters<CleanParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            ensure!(
                args.confirm == entry.name,
                "Pass the exact project name in confirm"
            );
            hub.clean_with_image(&entry, args.prune_image)?;
            workspace::close_project(&hub, &entry)?;
            Ok(json!({"project": entry.name, "cleaned": true, "workspace": entry.workspace_path}))
        })
        .await
    }

    #[tool(
        description = "Read projecthub.yaml including build, services, tasks, capabilities and environment values"
    )]
    async fn get_project_config(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| {
            Ok(json!({"project": entry.name, "config": hub.project_config(&entry)?}))
        })
        .await
    }

    #[tool(
        description = "Validate and replace selected top-level projecthub.yaml settings. Apply separately to rebuild the runtime"
    )]
    async fn update_project_config(
        &self,
        Parameters(args): Parameters<ConfigPatch>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            hub.update_project_config(&entry, args.patch)?;
            pending_config(&hub, &entry)
        })
        .await
    }

    #[tool(
        description = "List the saved start, interval, hourly, daily and shutdown tasks for a project"
    )]
    async fn list_tasks(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| {
            Ok(json!({"project": entry.name, "tasks": hub.configured_tasks(&entry)?}))
        })
        .await
    }

    #[tool(
        description = "Add or replace a named start, interval, hourly, daily or shutdown task. Apply separately to activate it"
    )]
    async fn set_task(
        &self,
        Parameters(args): Parameters<SetTaskParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            hub.set_task(&entry, &args.name, args.task)?;
            pending_config(&hub, &entry)
        })
        .await
    }

    #[tool(
        description = "Remove a named task from project configuration. Apply separately to update the running environment"
    )]
    async fn remove_task(
        &self,
        Parameters(args): Parameters<NamedTask>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            hub.remove_task(&entry, &args.name)?;
            pending_config(&hub, &entry)
        })
        .await
    }

    #[tool(
        description = "List published ports, actual TCP/UDP listeners and their owning processes, sidecars and live task state"
    )]
    async fn runtime_activity(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| {
            let summary = runtime_summary(&hub, &entry)?;
            Ok(json!({"project": entry.name, "state": summary.state,
                "services": summary.services, "activity": summary.activity}))
        })
        .await
    }

    #[tool(
        description = "Open a project's published TCP address or host-network TCP listener in the host browser over HTTP"
    )]
    async fn open_http_port(
        &self,
        Parameters(args): Parameters<OpenPortParams>,
    ) -> Result<CallToolResult, ErrorData> {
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
                            .any(|listener| listener.protocol == "tcp"
                                && listener.address == address)),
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
            let pid = reap_in_background(child);
            Ok(json!({"project": entry.name, "url": url, "launcher_pid": pid}))
        })
        .await
    }

    #[tool(description = "List built-in and user workspace templates")]
    async fn list_templates(&self) -> Result<CallToolResult, ErrorData> {
        query(|| {
            let templates: Vec<_> = Hub::open()?
                .templates()?
                .into_iter()
                .map(|template| {
                    json!({
                        "name": template.name, "source": template.source,
                        "description": template.description, "error": template.error,
                    })
                })
                .collect();
            Ok(json!({"templates": templates}))
        })
        .await
    }

    #[tool(description = "List OCI images available in the local Podman image store")]
    async fn list_images(&self) -> Result<CallToolResult, ErrorData> {
        query(|| Ok(json!({"images": Hub::open()?.local_images()?}))).await
    }

    #[tool(
        description = "List supported OS profiles, packages and development defaults. Optionally filter packages by OS"
    )]
    async fn environment_catalog(
        &self,
        Parameters(args): Parameters<CatalogParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            let os: Vec<_> = Base::ALL
                .iter()
                .map(|&base| {
                    json!({
                        "id": base, "label": base.label(), "description": base.description(),
                        "unavailable_reason": base.unavailable_reason(),
                    })
                })
                .collect();
            let packages: Vec<_> = Package::ALL.iter().filter_map(|&package| {
                let reason = package.unavailable_reason(args.os, &[]);
                if args.os.is_some() && reason.is_some() { return None; }
                Some(json!({
                    "id": package, "label": package.label(), "description": package.description(),
                    "development_default": Package::DEVELOPMENT_DEFAULTS.contains(&package),
                    "unavailable_reason": reason,
                }))
            }).collect();
            Ok(json!({"os": os, "packages": packages, "selected_os": args.os}))
        })
        .await
    }

    #[tool(
        description = "Read the project's selected terminal and shell and whether root is password-protected"
    )]
    async fn get_project_settings(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| settings(&hub, &entry)).await
    }

    #[tool(
        description = "Change terminal or shell preferences, or set or clear the root password policy using a private file"
    )]
    async fn set_project_settings(
        &self,
        Parameters(args): Parameters<SettingsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            ensure!(
                !(args.clear_root_password && args.root_password_file.is_some()),
                "Choose either a new password file or clear_root_password"
            );
            if let Some(path) = args.root_password_file {
                let password = read_password(&path)?;
                hub.set_root_password(&entry, Some(password.trim_end_matches(['\r', '\n'])))?;
            } else if args.clear_root_password {
                hub.set_root_password(&entry, None)?;
            }
            if args.emulator.is_some() || args.shell.is_some() {
                hub.set_terminal_preferences(&entry, args.emulator, args.shell)?;
            }
            settings(&hub, &entry)
        })
        .await
    }

    #[tool(
        description = "Discover serial, USB, camera and controller devices available on the host"
    )]
    async fn scan_devices(&self) -> Result<CallToolResult, ErrorData> {
        query(|| {
            let devices: Vec<_> = devices::scan()?
                .into_iter()
                .map(|device| {
                    json!({
                        "path":device.path, "target":device.target, "kind":device.kind,
                        "description":device.description, "accessible":device.accessible,
                    })
                })
                .collect();
            Ok(json!({"devices": devices}))
        })
        .await
    }

    #[tool(
        description = "Save a host device passthrough for a project. Apply separately to attach it"
    )]
    async fn attach_device(
        &self,
        Parameters(args): Parameters<DeviceParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            let path = hub.attach_device(&entry, &args.path, |_| {})?;
            let mut result = pending_config(&hub, &entry)?;
            result["path"] = json!(path);
            Ok(result)
        })
        .await
    }

    #[tool(
        description = "Remove a host device passthrough from project configuration. Apply separately to detach it"
    )]
    async fn detach_device(
        &self,
        Parameters(args): Parameters<DeviceParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            let removed = hub.detach_device(&entry, &args.path, |_| {})?;
            let mut result = pending_config(&hub, &entry)?;
            result["removed"] = json!(removed);
            Ok(result)
        })
        .await
    }

    #[tool(
        description = "Enable a project's private GUI and isolated networking in projecthub.yaml. Apply before starting the screen"
    )]
    async fn gui_enable(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| {
            hub.enable_private_gui(&entry, |_| {})?;
            pending_config(&hub, &entry)
        })
        .await
    }

    #[tool(
        description = "Export a project application as a desktop launcher and register it for background management"
    )]
    async fn export_app(
        &self,
        Parameters(args): Parameters<ExportAppParams>,
    ) -> Result<CallToolResult, ErrorData> {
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

    #[tool(description = "Remove an exported desktop launcher and its registration")]
    async fn unexport_app(
        &self,
        Parameters(args): Parameters<AppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            Ok(json!({"project": entry.name, "app": args.app, "removed": hub.unexport_app(&entry, &args.app)?}))
        }).await
    }

    #[tool(
        description = "List exported applications, launcher paths and current background states"
    )]
    async fn list_apps(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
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
                        "app": id, "state": workspace::app_state(&sessions, &entry.id, &id),
                        "label": app.label, "launcher": app.desktop,
                    })
                })
                .collect();
            Ok(json!({"project": entry.name, "apps": apps}))
        })
        .await
    }

    #[tool(description = "Launch an exported application in a project-owned background session")]
    async fn launch_app(
        &self,
        Parameters(args): Parameters<AppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            check_app(&hub, &entry, &args.app)?;
            let launched = managed_workspace(&hub)?.open_app(&entry, hub.data_path(), &args.app)?;
            Ok(json!({"project": entry.name, "app": args.app, "launched": launched}))
        })
        .await
    }

    #[tool(
        description = "Read output and exit status from an exported application's background session"
    )]
    async fn app_logs(
        &self,
        Parameters(args): Parameters<AppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            check_app(&hub, &entry, &args.app)?;
            let log = managed_workspace(&hub)?.app_logs(&entry.id, &args.app)?;
            Ok(json!({"project": entry.name, "app": args.app, "log": log}))
        })
        .await
    }

    #[tool(description = "Stop a project-owned background application session")]
    async fn stop_app(
        &self,
        Parameters(args): Parameters<AppParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            check_app(&hub, &entry, &args.app)?;
            managed_workspace(&hub)?.stop_app(&entry.id, &args.app)?;
            Ok(json!({"project": entry.name, "app": args.app, "stopped": true}))
        })
        .await
    }

    #[tool(
        description = "List the project's persistent interactive shell tabs shared with the TUI"
    )]
    async fn list_shell_sessions(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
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

    #[tool(
        description = "Open a persistent interactive guest shell tab that the TUI can reattach to"
    )]
    async fn open_shell_session(
        &self,
        Parameters(args): Parameters<OpenShellParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            let size = shell_size(args.columns.unwrap_or(100), args.rows.unwrap_or(28))?;
            let session = managed_workspace(&hub)?.open_shell(&entry, hub.data_path(), size)?;
            Ok(json!({"project": entry.name, "session": session}))
        })
        .await
    }

    #[tool(
        description = "Read the visible terminal and up to 200 prior lines from a project shell tab"
    )]
    async fn read_shell_session(
        &self,
        Parameters(args): Parameters<ShellParams>,
    ) -> Result<CallToolResult, ErrorData> {
        shell_query(args.project, args.session, |workspace, session| {
            Ok(json!({"output": workspace.shell_output(session)?}))
        })
        .await
    }

    #[tool(
        description = "Paste text and then send terminal keys to a project shell tab. Send Enter explicitly to submit a command"
    )]
    async fn send_shell_input(
        &self,
        Parameters(args): Parameters<ShellInput>,
    ) -> Result<CallToolResult, ErrorData> {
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
                        && key.bytes().all(
                            |byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
                        )),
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

    #[tool(description = "Resize a persistent project shell tab")]
    async fn resize_shell_session(
        &self,
        Parameters(args): Parameters<ShellResize>,
    ) -> Result<CallToolResult, ErrorData> {
        shell_query(args.project, args.session, move |workspace, session| {
            let (columns, rows) = shell_size(args.columns, args.rows)?;
            workspace.resize_shell(session, columns, rows)?;
            Ok(json!({"columns": columns, "rows": rows}))
        })
        .await
    }

    #[tool(description = "Close a persistent project shell tab")]
    async fn close_shell_session(
        &self,
        Parameters(args): Parameters<ShellParams>,
    ) -> Result<CallToolResult, ErrorData> {
        shell_query(args.project, args.session, |workspace, session| {
            workspace.close(session)?;
            Ok(json!({"closed": true}))
        })
        .await
    }

    #[tool(
        description = "Request a supported host editor to open the workspace or attach to its Podman container"
    )]
    async fn open_editor(
        &self,
        Parameters(args): Parameters<EditorParams>,
    ) -> Result<CallToolResult, ErrorData> {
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
                let window = match preferred {
                    Emulator::Integrated if env::var_os("WAYLAND_DISPLAY").is_some() => {
                        Emulator::Foot
                    }
                    Emulator::Integrated => Emulator::Kitty,
                    other => other,
                };
                let (child, _) = crate::tui::spawn_terminal(&entry, window, &command)?;
                reap_in_background(child)
            } else {
                launch_host(&command)?
            };
            Ok(json!({"project": entry.name, "launcher_pid": pid}))
        })
        .await
    }

    #[tool(description = "Create a host LSP launcher for a project guest executable")]
    async fn create_lsp_shim(
        &self,
        Parameters(args): Parameters<LspParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            let path = hub.lsp_shim(&entry, &args.program, args.map_uris, |_| {})?;
            Ok(json!({"project": entry.name, "launcher": path}))
        })
        .await
    }

    #[tool(description = "Open a read-only host window showing the project's private screen")]
    async fn gui_view(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| {
            Session::open(&hub, &entry)?;
            let pid = launch_host(&["gui", "view", &entry.name])?;
            Ok(json!({"project": entry.name, "viewer_pid": pid}))
        })
        .await
    }

    #[tool(description = "Start the private screen for a project with virtual_gui enabled")]
    async fn gui_start(
        &self,
        Parameters(ProjectParams { project }): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            let hub = Hub::open()?;
            let entry = hub.resolve(Some(&project), Path::new(""))?;
            gui::start(&hub, &entry)?;
            Ok(json!({"project": project, "running": true}))
        })
        .await
    }

    #[tool(description = "Stop the project's private screen and close its GUI windows")]
    async fn gui_stop(
        &self,
        Parameters(ProjectParams { project }): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            Session::for_project(&project)?.stop()?;
            Ok(json!({"project": project, "running": false}))
        })
        .await
    }

    #[tool(description = "List native Wayland and X11 windows on the project's private screen")]
    async fn gui_list_windows(
        &self,
        Parameters(ProjectParams { project }): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || Ok(json!({"windows": Session::for_project(&project)?.windows()?}))).await
    }

    #[tool(description = "Return a PNG image of the project's private screen")]
    async fn gui_screenshot(
        &self,
        Parameters(ProjectParams { project }): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        tool_result(move || {
            let png = Session::for_project(&project)?.screenshot()?;
            Ok(CallToolResult::success(vec![ContentBlock::image(
                STANDARD.encode(png),
                "image/png",
            )]))
        })
        .await
    }

    #[tool(description = "Left-click a pixel on the project's private screen")]
    async fn gui_click(
        &self,
        Parameters(ClickParams { project, x, y }): Parameters<ClickParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            Session::for_project(&project)?.click(x, y)?;
            Ok(json!({"project": project, "x": x, "y": y}))
        })
        .await
    }

    #[tool(description = "Type text into the focused window on the project's private screen")]
    async fn gui_type(
        &self,
        Parameters(TypeParams { project, text }): Parameters<TypeParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            Session::for_project(&project)?.type_text(&text)?;
            Ok(json!({"project": project, "typed": true}))
        })
        .await
    }

    #[tool(
        description = "Press an XKB key with optional modifiers on the project's private screen"
    )]
    async fn gui_press_key(
        &self,
        Parameters(args): Parameters<GuiKeyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            Session::open(&hub, &entry)?.press_key(&args.key, &args.modifiers)?;
            Ok(json!({"project": entry.name, "key": args.key}))
        })
        .await
    }

    #[tool(description = "Focus a window on the project's private screen by its listed ID")]
    async fn gui_focus_window(
        &self,
        Parameters(args): Parameters<GuiFocusParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, move |hub, entry| {
            Session::open(&hub, &entry)?.focus_window(args.window_id)?;
            Ok(json!({"project": entry.name, "window_id": args.window_id}))
        })
        .await
    }

    #[tool(description = "List registered local Podman projects and their service states")]
    async fn list_projects(&self) -> Result<CallToolResult, ErrorData> {
        query(|| Ok(json!({"projects": Hub::open()?.overview()?}))).await
    }

    #[tool(
        description = "Inspect a registered project's workspace, runtime, host connections, and drift"
    )]
    async fn project_status(
        &self,
        Parameters(args): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        project_query(args.project, |hub, entry| {
            let status = hub.status(&entry)?;
            let summary = runtime_summary(&hub, &entry)?;
            Ok(json!({
                "project": entry.name,
                "workspace": entry.workspace_path,
                "runtime": status,
                "services": summary.services,
                "activity": summary.activity,
            }))
        })
        .await
    }

    #[tool(description = "Check rootless Podman, permissions, graphics and audio connections")]
    async fn doctor(&self) -> Result<CallToolResult, ErrorData> {
        query(|| {
            let host = Hub::open()?.host()?;
            let checks: Vec<_> = doctor(&SystemRunner, &host).into_iter()
                .map(|check| json!({"name": check.name, "ready": check.ready, "detail": check.detail}))
                .collect();
            Ok(json!({"checks": checks}))
        }).await
    }

    #[tool(
        description = "Run a non-interactive command as the project's regular guest user and capture output and exit status"
    )]
    async fn run_command(
        &self,
        Parameters(args): Parameters<RunParams>,
    ) -> Result<CallToolResult, ErrorData> {
        validate_name(&args.project)
            .map_err(|err| ErrorData::invalid_params(err.to_string(), None))?;
        if args
            .argv
            .first()
            .is_none_or(|program| program.is_empty() || program.starts_with('-'))
            || args.argv.iter().any(|word| word.contains('\0'))
        {
            return Err(ErrorData::invalid_params(
                "argv must start with an executable and contain no NUL bytes",
                None,
            ));
        }
        let seconds = args.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT);
        if !(1..=MAX_TIMEOUT).contains(&seconds) {
            return Err(ErrorData::invalid_params(
                format!("timeout_seconds must be between 1 and {MAX_TIMEOUT}"),
                None,
            ));
        }

        match run_command(&args.project, &args.argv, seconds, args.root).await {
            Ok(value) if value["exit_code"] == 0 => Ok(CallToolResult::structured(value)),
            Ok(value) => Ok(CallToolResult::structured_error(value)),
            Err(err) => Ok(CallToolResult::structured_error(
                json!({"error": err.to_string()}),
            )),
        }
    }
}

#[tool_handler(
    name = "projecthub",
    instructions = "Use list_projects to find an explicit project name. Only run commands in trusted local ProjectHub workspaces."
)]
impl ServerHandler for ProjectHub {}

fn launch_host(command: &[&str]) -> Result<u32> {
    let child = std::process::Command::new(env::current_exe()?)
        .args(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .context("Launch the host integration")?;
    Ok(reap_in_background(child))
}

fn reap_in_background(mut child: std::process::Child) -> u32 {
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    pid
}

fn runtime_summary(
    hub: &Hub,
    entry: &ProjectEntry,
) -> Result<projecthub_core::lifecycle::ProjectSummary> {
    hub.overview_with_activity(&entry.id)?
        .into_iter()
        .find(|summary| summary.id == entry.id)
        .context("Project registration changed during the request")
}

fn pending_config(hub: &Hub, entry: &ProjectEntry) -> Result<Value> {
    let status = hub.status(entry)?;
    Ok(
        json!({"project": entry.name, "saved": true, "state": status.state, "apply_needed": status.drift}),
    )
}

fn settings(hub: &Hub, entry: &ProjectEntry) -> Result<Value> {
    Ok(
        json!({"project": entry.name, "terminal": hub.terminal_preferences(entry)?,
        "root_password_set": hub.has_root_password(entry)?}),
    )
}

fn read_password(path: &Path) -> Result<Zeroizing<String>> {
    ensure!(path.is_absolute(), "Use an absolute password file path");
    let file = fs::File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .context("Open the private password file")?,
    );
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == geteuid().as_raw() && metadata.mode() & 0o077 == 0,
        "Use a regular password file owned by this user with no group or other permissions"
    );
    let mut password = Zeroizing::new(String::new());
    file.take(258).read_to_string(&mut password)?;
    ensure!(password.len() <= 257, "The password file is too long");
    Ok(password)
}

fn check_app(hub: &Hub, entry: &ProjectEntry, app: &str) -> Result<()> {
    ensure!(
        hub.exported_apps(entry)?.contains_key(app),
        "No exported application named {app}"
    );
    Ok(())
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

async fn query(
    operation: impl FnOnce() -> Result<Value> + Send + 'static,
) -> Result<CallToolResult, ErrorData> {
    tool_result(move || operation().map(CallToolResult::structured)).await
}

async fn project_query(
    name: String,
    operation: impl FnOnce(Hub, ProjectEntry) -> Result<Value> + Send + 'static,
) -> Result<CallToolResult, ErrorData> {
    validate_name(&name).map_err(|err| ErrorData::invalid_params(err.to_string(), None))?;
    query(move || {
        let hub = Hub::open()?;
        let entry = hub.resolve(Some(&name), Path::new(""))?;
        operation(hub, entry)
    })
    .await
}

async fn tool_result(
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

async fn run_command(project: &str, argv: &[String], seconds: u64, root: bool) -> Result<Value> {
    let exe = env::current_exe().context("Find phub executable")?;
    // Bound the guest command as well as the host bridge. Guest timeout uses
    // syntax supported by both GNU coreutils and BusyBox.
    let start = Instant::now();
    let mut command = Command::new(exe);
    command.arg("run");
    if root {
        command.arg("--root");
    }
    let mut child = command
        .args([project, "--", "timeout", "-k", "2", &seconds.to_string()])
        .args(["/bin/sh", "-c", GUEST_COMMAND, "phub-mcp"])
        .args(argv)
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Start ProjectHub command")?;
    let mut group = CommandGroup(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw),
    );
    let stdout_pipe = child.stdout.take().context("Open command stdout")?;
    let stderr_pipe = child.stderr.take().context("Open command stderr")?;
    let mut stdout = Capture::default();
    let mut stderr = Capture::default();
    let result = tokio::time::timeout(Duration::from_secs(seconds + 3), async {
        let (status, (), ()) = tokio::try_join!(
            child.wait(),
            stdout.read(stdout_pipe),
            stderr.read(stderr_pipe),
        )?;
        Ok::<_, io::Error>(status)
    })
    .await;

    let (exit_code, timed_out) = match result {
        Ok(status) => {
            use std::os::unix::process::ExitStatusExt;
            let status = status.context("Read ProjectHub command result")?;
            group.0 = None;
            let code = status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
            // BusyBox returns the signal status; GNU timeout normally returns 124.
            let timed_out =
                matches!(code, 124 | 137 | 143) && start.elapsed() >= Duration::from_secs(seconds);
            (Some(code), timed_out)
        }
        Err(_) => {
            drop(group);
            child
                .wait()
                .await
                .context("Reap timed-out ProjectHub command")?;
            (None, true)
        }
    };
    Ok(json!({
        "project": project,
        "exit_code": exit_code,
        "timed_out": timed_out,
        "stdout": String::from_utf8_lossy(&stdout.bytes),
        "stderr": String::from_utf8_lossy(&stderr.bytes),
        "stdout_truncated": stdout.truncated,
        "stderr_truncated": stderr.truncated,
    }))
}

struct CommandGroup(Option<Pid>);

impl Drop for CommandGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capture {
    async fn read(&mut self, mut pipe: impl AsyncRead + Unpin) -> io::Result<()> {
        let mut buffer = [0_u8; 8192];
        loop {
            let count = pipe.read(&mut buffer).await?;
            if count == 0 {
                return Ok(());
            }
            let retained = count.min(OUTPUT_LIMIT - self.bytes.len());
            self.bytes.extend_from_slice(&buffer[..retained]);
            self.truncated |= retained < count;
        }
    }
}
