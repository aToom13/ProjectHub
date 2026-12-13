//! Local stdio tools backed by the ProjectHub registry.

use std::{
    env, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use projecthub_core::{
    config::validate_name,
    lifecycle::{Hub, RegisterOptions},
    probe::doctor,
    registry::ProjectEntry,
    runner::SystemRunner,
};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

use crate::{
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
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PathParams {
    /// Absolute path to the workspace directory.
    path: PathBuf,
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

#[tool_router]
impl ProjectHub {
    #[tool(description = "Create a local workspace and register it without starting it")]
    async fn create_project(
        &self,
        Parameters(args): Parameters<CreateParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            ensure!(args.path.is_absolute(), "Use an absolute workspace path");
            let entry = Hub::open()?.create(
                &args.project,
                &args.path,
                &RegisterOptions {
                    template: args.template.as_deref(),
                    image: args.image.as_deref(),
                    ..RegisterOptions::default()
                },
                |_| {},
            )?;
            Ok(json!({"project": entry.name, "workspace": entry.workspace_path}))
        })
        .await
    }

    #[tool(description = "Register an existing trusted local workspace without starting it")]
    async fn register_project(
        &self,
        Parameters(args): Parameters<PathParams>,
    ) -> Result<CallToolResult, ErrorData> {
        query(move || {
            ensure!(args.path.is_absolute(), "Use an absolute workspace path");
            let entry = Hub::open()?.init(&args.path, None, &RegisterOptions::default(), |_| {})?;
            Ok(json!({"project": entry.name, "workspace": entry.workspace_path}))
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

    #[tool(description = "List registered local Podman projects and their service states")]
    async fn list_projects(&self) -> Result<CallToolResult, ErrorData> {
        query(|| Ok(json!({"projects": Hub::open()?.overview()?}))).await
    }

    #[tool(
        description = "Inspect a registered project's workspace, runtime, host connections, and drift"
    )]
    async fn project_status(
        &self,
        Parameters(ProjectParams { project }): Parameters<ProjectParams>,
    ) -> Result<CallToolResult, ErrorData> {
        validate_name(&project).map_err(|err| ErrorData::invalid_params(err.to_string(), None))?;
        query(move || {
            let hub = Hub::open()?;
            let entry = hub.resolve(Some(&project), Path::new(""))?;
            let status = hub.status(&entry)?;
            let services = hub
                .overview()?
                .into_iter()
                .find(|summary| summary.id == entry.id)
                .map(|summary| summary.services)
                .unwrap_or_default();
            Ok(json!({
                "project": entry.name,
                "workspace": entry.workspace_path,
                "runtime": status,
                "services": services,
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

        match run_command(&args.project, &args.argv, seconds).await {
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

async fn run_command(project: &str, argv: &[String], seconds: u64) -> Result<Value> {
    let exe = env::current_exe().context("Find phub executable")?;
    // Bound the guest command as well as the host bridge. Guest timeout uses
    // syntax supported by both GNU coreutils and BusyBox.
    let start = Instant::now();
    let mut child = Command::new(exe)
        .args([
            "run",
            project,
            "--",
            "timeout",
            "-k",
            "2",
            &seconds.to_string(),
        ])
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
