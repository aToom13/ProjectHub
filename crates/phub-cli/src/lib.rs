//! Command-line interface for ProjectHub.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod gui;
mod lsp;
mod mcp;
mod project_options;
mod setup_progress;
mod terminal_session;
mod tui;
mod workspace;

use std::{
    env,
    ffi::OsString,
    io::{self, IsTerminal, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{self, ExitCode},
};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use projecthub_core::{
    config::Access,
    desktop_export::{AppIcon, AppOptions},
    devices,
    error::CoreError,
    ide::Editor,
    lifecycle::{Hub, ProjectSummary, RegisterOptions},
    probe::doctor,
    provisioning::{Base, Package, Provisioning},
    runner::SystemRunner,
    tasks::Task,
    terminal::Emulator,
};
use rmcp::schemars;

use project_options::{
    LocalOptions, ShellOptions, base_parser, default_package_parser, package_parser, value_name,
};

const DASHBOARD_SHELL: &str = "dashboard-shell";
const DASHBOARD_APP: &str = "dashboard-app";

#[derive(Parser)]
#[command(
    name = "phub",
    version,
    disable_version_flag = true,
    arg(clap::Arg::new("version")
        .short('v')
        .visible_short_alias('V')
        .long("version")
        .action(clap::ArgAction::Version)
        .help("Print version")),
    about = "Manage isolated Linux project environments with rootless Podman"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create and register a new project directory
    Create {
        /// Unique project name
        name: String,
        /// New workspace directory (defaults to ./NAME)
        #[arg(long)]
        path: Option<PathBuf>,
        #[command(flatten)]
        source: Source,
        /// Register the project without starting its container
        #[arg(long)]
        no_start: bool,
        #[command(flatten)]
        settings: LocalOptions,
    },
    /// Register the current directory as a project
    Init {
        /// Project name (defaults to the directory name or existing configuration)
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        source: Source,
        /// Start the container and run setup immediately
        #[arg(long)]
        start: bool,
        /// Workspace directory (defaults to the current directory)
        #[arg(long)]
        path: Option<PathBuf>,
        #[command(flatten)]
        settings: LocalOptions,
    },
    /// Open an interactive shell
    #[command(visible_alias = "enter")]
    Shell(ShellOptions),
    /// Run a command and return its exit status
    #[command(
        after_help = "Use 'phub run -- COMMAND' in the current project or 'phub run NAME -- COMMAND' to select a project explicitly."
    )]
    Run {
        /// Run as container root
        #[arg(long)]
        root: bool,
        /// Optional project name followed by the command and its arguments
        #[arg(required = true, trailing_var_arg = true, value_name = "COMMAND", num_args = 1..)]
        words: Vec<String>,
    },
    /// List registered projects
    #[command(visible_alias = "ls")]
    List {
        /// Print JSON instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Inspect the project's container and host connections
    #[command(visible_alias = "info")]
    Status(Target),
    /// Start a project and its configured tasks without opening a terminal
    Start(Target),
    /// View or edit project lifecycle tasks
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    /// Stop the container while keeping the environment
    Stop(Target),
    /// Recreate the container from the current configuration, preserving the isolated home
    Apply(Removal),
    /// Open the project in a host editor or attach VS Code to its container
    Code {
        #[command(flatten)]
        target: Target,
        /// Host editor executable
        #[arg(long, value_enum, default_value = "code")]
        editor: HostEditor,
        /// Merge a ProjectHub terminal profile into .vscode/settings.json
        #[arg(long)]
        terminal_profile: bool,
        /// Attach VS Code Dev Containers to the running rootless Podman container
        #[arg(long, conflicts_with = "terminal_profile")]
        attach_podman: bool,
    },
    /// Create an executable wrapper for a language server inside the project
    LspShim {
        #[command(flatten)]
        target: Target,
        /// Container language server executable
        #[arg(long = "bin")]
        program: String,
        /// Translate LSP file URIs between host and guest workspace paths
        #[arg(long)]
        map_uris: bool,
    },
    #[command(hide = true)]
    LspStdio {
        project: String,
        #[arg(last = true, required = true, num_args = 1..)]
        argv: Vec<String>,
    },
    /// Add a container application to the desktop menu
    ExportApp {
        #[command(flatten)]
        target: Target,
        /// Application executable inside the container
        #[arg(long = "bin")]
        program: String,
        /// Unique application ID (defaults to the executable's basename)
        #[arg(long)]
        id: Option<String>,
        /// Replace the application registered with this ID
        #[arg(long)]
        replace: bool,
        /// Menu display name
        #[arg(long)]
        label: Option<String>,
        /// Icon file on the host
        #[arg(long, conflicts_with = "container_icon")]
        icon: Option<PathBuf>,
        /// Absolute icon path inside the container
        #[arg(long)]
        container_icon: Option<PathBuf>,
        /// Arguments to pass after --
        #[arg(last = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Remove a project application from the desktop menu
    UnexportApp {
        /// Application name, or project name if APP is supplied
        #[arg(value_name = "PROJECT_OR_APP")]
        first: String,
        /// Application name when selecting a project explicitly
        app: Option<String>,
    },
    /// List the project's desktop launchers
    ExportedApps(Target),
    /// Save the project's installed packages and writable container layer as an image
    Snapshot {
        #[command(flatten)]
        target: Target,
        /// Unique snapshot tag (generated when omitted)
        #[arg(long)]
        tag: Option<String>,
    },
    /// Save project files, images, isolated home and service data in a portable archive
    Export {
        #[command(flatten)]
        target: Target,
        /// Destination .phub.tar.zst file
        #[arg(long)]
        output: PathBuf,
        /// Use this saved snapshot for the main image
        #[arg(long)]
        snapshot: Option<String>,
    },
    /// Restore an archive into a new workspace
    Import {
        /// Source .phub.tar.zst file
        archive: PathBuf,
        /// New workspace directory
        #[arg(long)]
        path: PathBuf,
    },
    /// Discover and configure Linux devices
    Devices {
        #[command(subcommand)]
        command: DeviceCommand,
    },
    /// Remove the container and isolated home, keeping the project files
    Clean {
        #[command(flatten)]
        args: Removal,
        /// Remove the local Containerfile build image
        #[arg(long)]
        prune_image: bool,
    },
    /// Permanently remove the environment and project files
    #[command(visible_alias = "rm")]
    Delete(Removal),
    /// List built-in and user project templates
    Templates,
    /// List OS profiles and installable packages in the project catalog
    Catalog {
        /// Show packages compatible with this OS profile
        #[arg(long, value_parser = base_parser())]
        os: Option<Base>,
    },
    /// List local OCI images available for project creation
    Images,
    /// Read or update the project's terminal, shell and root password settings
    Settings {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        settings: LocalOptions,
    },
    /// Manage the project's background applications
    App {
        #[command(subcommand)]
        command: AppCommand,
    },
    /// Control a project's private graphical session
    Gui {
        #[command(subcommand)]
        command: gui::GuiCommand,
    },
    /// Check Podman, permissions, graphics and desktop connections
    Doctor,
    /// Update an installation made with ProjectHub setup
    #[command(long_flag = "update")]
    Update {
        /// Install missing dependencies without confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Uninstall ProjectHub while keeping user projects and data
    #[command(long_flag = "remove")]
    Remove {
        /// Confirm removal without prompting
        #[arg(long, short)]
        yes: bool,
    },
    /// Serve ProjectHub tools to a local MCP client over standard input and output
    Mcp,
    /// Manage projects in the interactive dashboard
    Tui {
        /// Open a project shell immediately in this terminal
        #[arg(long, hide = true)]
        project: Option<String>,
    },
    #[command(name = DASHBOARD_SHELL, hide = true)]
    DashboardShell { name: String, id: String },
    #[command(name = DASHBOARD_APP, hide = true)]
    DashboardApp {
        name: String,
        id: String,
        app: String,
    },
}

#[derive(Subcommand)]
enum AppCommand {
    /// Start a registered application in the background
    Launch { project: String, app: String },
    /// List registered applications and their runtime status
    List(Target),
    /// Show recent output and the exit status of a background application
    Logs { project: String, app: String },
    /// Stop a single background application
    Stop { project: String, app: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum Trigger {
    Start,
    Every,
    Daily,
    Hourly,
    Stop,
}

#[derive(Subcommand)]
enum TaskCommand {
    /// List task definitions for a project
    List(Target),
    /// Add or replace a named task
    Set {
        project: String,
        name: String,
        #[arg(long, value_enum)]
        trigger: Trigger,
        #[arg(long)]
        command: String,
        /// Interval such as 15m, daily HH:MM, hourly minute or shutdown timeout in seconds
        #[arg(long)]
        time: Option<String>,
        /// IANA time zone for daily and hourly tasks
        #[arg(long, default_value = "UTC")]
        timezone: String,
    },
    /// Remove a named task
    Remove { project: String, name: String },
}

#[derive(Clone, Copy, ValueEnum, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum HostEditor {
    Code,
    Cursor,
    Zed,
    Nvim,
}

impl From<HostEditor> for Editor {
    fn from(value: HostEditor) -> Self {
        match value {
            HostEditor::Code => Self::Code,
            HostEditor::Cursor => Self::Cursor,
            HostEditor::Zed => Self::Zed,
            HostEditor::Nvim => Self::Nvim,
        }
    }
}

#[derive(Subcommand)]
enum DeviceCommand {
    /// List serial, video, joystick, HID and raw USB devices
    Scan,
    /// Add a device to projecthub.yaml without restarting the container
    Attach(DeviceTarget),
    /// Remove a configured device, including when disconnected
    Detach(DeviceTarget),
}

#[derive(Args)]
struct DeviceTarget {
    /// Absolute device path, or the project name if PATH is supplied
    #[arg(value_name = "PROJECT_OR_PATH")]
    first: String,
    /// Absolute device path when selecting a project explicitly
    path: Option<PathBuf>,
}

impl DeviceTarget {
    fn target(&self) -> (Option<&str>, &Path) {
        match &self.path {
            Some(path) => (Some(&self.first), path),
            None => (None, Path::new(&self.first)),
        }
    }
}

#[derive(Args)]
struct Target {
    /// Project name (defaults to the project containing the current directory)
    name: Option<String>,
}

#[derive(Args)]
struct Removal {
    #[command(flatten)]
    target: Target,
    /// Confirm without an interactive prompt
    #[arg(long)]
    yes: bool,
}

#[derive(Args)]
struct Source {
    /// Built-in or user template (defaults to ubuntu when no image is supplied)
    #[arg(long)]
    template: Option<String>,
    /// OCI image reference
    #[arg(long)]
    image: Option<String>,
    /// OS profile from phub catalog
    #[arg(long, conflicts_with = "template", value_parser = base_parser())]
    os: Option<Base>,
    /// Install a catalog package on first startup (repeatable)
    #[arg(long = "package", value_parser = package_parser())]
    packages: Vec<Package>,
    /// Omit a default catalog package (repeatable)
    #[arg(long = "skip-package", value_parser = default_package_parser())]
    excluded_defaults: Vec<Package>,
    /// Host network/desktop, isolated network, or a private GUI (for new YAML)
    #[arg(long, value_enum)]
    access: Option<ProjectAccess>,
}

#[derive(Clone, Copy, ValueEnum)]
enum ProjectAccess {
    Host,
    Isolated,
    PrivateGui,
}

impl Source {
    fn options(&self) -> RegisterOptions<'_> {
        RegisterOptions {
            template: self.template.as_deref(),
            image: self.image.as_deref(),
            start: false,
            access: self.access.map(|access| match access {
                ProjectAccess::Host => Access::Host,
                ProjectAccess::Isolated => Access::Isolated,
                ProjectAccess::PrivateGui => Access::PrivateGui,
            }),
        }
    }

    fn provisioning(&self) -> Provisioning<'_> {
        Provisioning {
            base: self.os,
            packages: &self.packages,
            excluded_defaults: &self.excluded_defaults,
        }
    }
}

/// Run ProjectHub, defaulting to the MCP server for a standalone installation.
pub fn entry(standalone_mcp: bool) -> ExitCode {
    match run(standalone_mcp) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            if env::args_os()
                .nth(1)
                .is_some_and(|arg| arg == DASHBOARD_SHELL)
            {
                if env::var_os("PROJECTHUB_TMUX").as_deref() == Some(std::ffi::OsStr::new("1")) {
                    eprint!("\x1bPtmux;\x1b\x1b]777;projecthub;launcher-error\x07\x1b\\");
                } else {
                    eprint!("\x1b]777;projecthub;launcher-error\x07");
                }
            }
            // Downstream consumers can close a pipeline early (for example, head).
            if err
                .downcast_ref::<io::Error>()
                .is_some_and(|err| err.kind() == io::ErrorKind::BrokenPipe)
            {
                return ExitCode::SUCCESS;
            }
            if let Some(core) = err.downcast_ref::<CoreError>() {
                eprintln!("Error: {core}");
            } else {
                eprintln!("Error: {err:#}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(standalone_mcp: bool) -> Result<i32> {
    let mut argv: Vec<OsString> = env::args_os().collect();
    if argv.len() == 1 {
        argv.push(if standalone_mcp {
            "mcp".into()
        } else if io::stdin().is_terminal() && io::stdout().is_terminal() {
            "tui".into()
        } else {
            "--help".into()
        });
    }
    let direct_run = argv
        .iter()
        .skip(2)
        .find(|arg| *arg != "--root")
        .is_some_and(|arg| arg == "--");
    let cli = Cli::parse_from(argv);
    match cli.command {
        Command::Update { yes } => return maintenance("--update", yes),
        Command::Remove { yes } => return maintenance("--remove", yes),
        _ => {}
    }
    if matches!(cli.command, Command::Mcp) {
        mcp::run()?;
        return Ok(0);
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if matches!(cli.command, Command::Doctor) {
        let host = projecthub_core::probe::HostEnvironment::detect(&SystemRunner)?;
        for check in doctor(&SystemRunner, &host) {
            let status = if check.ready { "OK" } else { "WARN" };
            writeln!(out, "{status:4}  {:11}  {}", check.name, check.detail)?;
        }
        return Ok(0);
    }
    if matches!(
        cli.command,
        Command::Devices {
            command: DeviceCommand::Scan
        }
    ) {
        let devices = devices::scan()?;
        if devices.is_empty() {
            writeln!(out, "No supported devices found.")?;
        }
        for device in devices {
            let status = if device.accessible {
                "read/write"
            } else {
                "permission required"
            };
            writeln!(
                out,
                "{}  {}  [{status}]",
                device.kind,
                device.path.display()
            )?;
            if device.path != device.target {
                writeln!(out, "  Kernel node  {}", device.target.display())?;
            }
            if !device.description.is_empty() {
                writeln!(out, "  {}", device.description)?;
            }
        }
        return Ok(0);
    }

    let hub = Hub::open()?;
    if let Command::Tui { project } = &cli.command {
        drop(out);
        return tui::run(&hub, project.as_deref());
    }
    let output = |message: &str| eprintln!("{message}");
    let resolve = |name: Option<&str>| {
        let cwd = if name.is_some() {
            PathBuf::new()
        } else {
            cwd()?
        };
        Ok::<_, anyhow::Error>(hub.resolve(name, &cwd)?)
    };
    match cli.command {
        Command::Create {
            name,
            path,
            source,
            no_start,
            settings,
        } => {
            let path = path.as_deref().unwrap_or_else(|| Path::new(&name));
            let password = settings.password()?;
            let entry = hub.create_provisioned(
                &name,
                path,
                &source.options(),
                &source.provisioning(),
                output,
            )?;
            settings.save(&hub, &entry, password.as_ref().map(|p| p.as_str()))?;
            if !no_start {
                hub.start(&entry, output)?;
            }
            writeln!(
                out,
                "Created {} at {}",
                entry.name,
                entry.workspace_path.display()
            )?;
        }
        Command::Init {
            name,
            source,
            start,
            path,
            settings,
        } => {
            let path = path.map_or_else(cwd, Ok)?;
            let password = settings.password()?;
            let entry = hub.init_provisioned(
                &path,
                name.as_deref(),
                &source.options(),
                &source.provisioning(),
                output,
            )?;
            settings.save(&hub, &entry, password.as_ref().map(|p| p.as_str()))?;
            if start {
                hub.start(&entry, output)?;
            }
            writeln!(
                out,
                "Registered {} at {}",
                entry.name,
                entry.workspace_path.display()
            )?;
        }
        Command::Shell(args) => {
            let entry = resolve(args.target.name.as_deref())?;
            let emulator = match args.terminal {
                Some(emulator) => emulator,
                None if args.workspace => hub.terminal_preferences(&entry)?.emulator,
                None => Emulator::Integrated,
            };
            drop(out);
            if emulator != Emulator::Integrated {
                let mut command = vec!["shell", &entry.name, "--terminal", "integrated"];
                if args.workspace {
                    command.push("--workspace");
                }
                if args.root {
                    command.push("--root");
                }
                let (mut child, _) = tui::spawn_terminal(&entry, emulator, &command)?;
                let status = child.wait()?;
                return Ok(status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
            }
            if args.workspace {
                return tui::run(&hub, Some(&entry.name));
            }
            if !io::stdin().is_terminal() || !stdout.is_terminal() {
                bail!("phub shell needs a terminal; use phub run for pipelines");
            }
            return Ok(hub.shell(&entry, args.root, output)?);
        }
        Command::DashboardShell { name, id } => {
            let entry = resolve(Some(&name))?;
            if entry.id != id {
                bail!("Project {name} was replaced. Refresh the dashboard.");
            }
            if io::stderr().is_terminal()
                && let Some(setup) = setup_progress::SetupScreen::open(&entry.name)
            {
                return Ok(hub.with_command_runner(&setup).dashboard_shell(
                    &entry,
                    false,
                    |phase| setup.phase(phase),
                )?);
            }
            return Ok(hub.dashboard_shell(&entry, false, output)?);
        }
        Command::DashboardApp { name, id, app } => {
            let entry = resolve(Some(&name))?;
            if entry.id != id {
                bail!("Project {name} was replaced. Refresh the dashboard.");
            }
            return Ok(hub.run_exported_app(&entry, &app, output)?);
        }
        Command::App { command } => match command {
            AppCommand::Launch { project, app } => {
                let entry = resolve(Some(&project))?;
                if !hub.exported_apps(&entry)?.contains_key(&app) {
                    bail!("No exported application named {app}");
                }
                let workspace = workspace::Workspace::open(hub.data_path())?
                    .context("Install tmux to launch background applications")?;
                if workspace.open_app(&entry, hub.data_path(), &app)? {
                    writeln!(
                        out,
                        "Launch requested for {app} in {project}. Check `phub app list {project}` for status."
                    )?;
                } else {
                    writeln!(out, "{app} is already running for {project}")?;
                }
            }
            AppCommand::List(target) => {
                let entry = resolve(target.name.as_deref())?;
                let running = workspace::Workspace::open(hub.data_path())?
                    .map(|workspace| workspace.list())
                    .transpose()?
                    .unwrap_or_default();
                for (name, app) in hub.exported_apps(&entry)? {
                    let state = workspace::app_state(&running, &entry.id, &name);
                    writeln!(out, "{name}  {state}  {}", app.label)?;
                }
            }
            ref action @ (AppCommand::Logs {
                ref project,
                ref app,
            }
            | AppCommand::Stop {
                ref project,
                ref app,
            }) => {
                let entry = resolve(Some(project))?;
                if !hub.exported_apps(&entry)?.contains_key(app) {
                    bail!("No exported application named {app}");
                }
                let workspace = workspace::Workspace::open(hub.data_path())?
                    .context("Install tmux to manage background applications")?;
                let listings = workspace.list()?;
                if workspace::app_state(&listings, &entry.id, app) == "Ready" {
                    bail!("No background session for {app}; run phub app launch first");
                }
                if matches!(action, AppCommand::Logs { .. }) {
                    write!(out, "{}", workspace.app_logs(&entry.id, app)?)?;
                } else {
                    workspace.stop_app(&entry.id, app)?;
                    writeln!(out, "Stopped {app} for {project}")?;
                }
            }
        },
        Command::Gui { command } => command.run(&hub, &mut out)?,
        Command::Run { root, words } => {
            let (name, root, args) =
                run_target(direct_run, root, &words, |name| Ok(hub.has_project(name)?))?;
            let entry = resolve(name)?;
            return Ok(hub.execute(
                &entry,
                root,
                io::stdin().is_terminal() && stdout.is_terminal(),
                args,
                output,
            )?);
        }
        Command::List { json } => {
            let projects = hub.list()?;
            for project in &projects {
                if let Some(detail) = &project.config_error {
                    eprintln!("{}: {detail}", project.name);
                }
            }
            if json {
                serde_json::to_writer_pretty(&mut out, &projects)?;
                writeln!(out)?;
            } else {
                let columns = stdout
                    .is_terminal()
                    .then(|| crossterm::terminal::size().ok())
                    .flatten()
                    .map(|(width, _)| usize::from(width));
                print_list(&mut out, projects, columns)?;
            }
        }
        Command::Status(args) => {
            let entry = resolve(args.name.as_deref())?;
            let status = hub.status(&entry)?;
            writeln!(out, "Project      {}", entry.name)?;
            writeln!(out, "Workspace    {}", entry.workspace_path.display())?;
            writeln!(out, "Image        {}", status.image)?;
            writeln!(out, "Container    {}", status.container_name)?;
            writeln!(
                out,
                "ID           {}",
                status.container_id.as_deref().unwrap_or("—")
            )?;
            writeln!(out, "State        {}", status.state)?;
            if status.setup_pending {
                writeln!(
                    out,
                    "Setup        Incomplete. Fix any setup errors, then run phub shell {}.",
                    entry.name
                )?;
            }
            for (label, values) in [
                ("GPU", status.gpu),
                ("GUI", status.gui),
                ("Audio", status.audio),
                ("Devices", status.devices),
            ] {
                let value = if values.is_empty() {
                    "—".into()
                } else {
                    values.join(", ")
                };
                writeln!(out, "{label:11}  {value}")?;
            }
            let drift = if status.drift {
                "Configuration or build context changed; run phub apply"
            } else {
                "No"
            };
            writeln!(out, "Drift        {drift}")?;
        }
        Command::Stop(args) => {
            let entry = resolve(args.name.as_deref())?;
            hub.stop(&entry)?;
            workspace::close_project(&hub, &entry)?;
            writeln!(out, "Stopped {}", entry.name)?;
        }
        Command::Start(args) => {
            let entry = resolve(args.name.as_deref())?;
            hub.start(&entry, output)?;
            writeln!(out, "Started {}", entry.name)?;
        }
        Command::Task { command } => match command {
            TaskCommand::List(target) => {
                let entry = resolve(target.name.as_deref())?;
                let tasks = hub.configured_tasks(&entry)?;
                if tasks.is_empty() {
                    writeln!(out, "No tasks configured.")?;
                }
                for (name, task) in tasks {
                    writeln!(out, "{name}  {}  {}", task.schedule(), task.command())?;
                }
            }
            TaskCommand::Set {
                project,
                name,
                trigger,
                command,
                time,
                timezone,
            } => {
                let entry = resolve(Some(&project))?;
                let task = match trigger {
                    Trigger::Start => Task::Start { command },
                    Trigger::Every => Task::Every {
                        command,
                        interval: time.context("Set --time to an interval such as 15m")?,
                    },
                    Trigger::Daily => Task::Daily {
                        command,
                        at: time.context("Set --time to HH:MM")?,
                        timezone,
                    },
                    Trigger::Hourly => Task::Hourly {
                        command,
                        minute: time
                            .as_deref()
                            .unwrap_or("0")
                            .parse()
                            .context("Set --time to a minute from 0 to 59")?,
                        timezone,
                    },
                    Trigger::Stop => Task::Stop {
                        command,
                        timeout_seconds: time
                            .as_deref()
                            .unwrap_or("15")
                            .parse()
                            .context("Set --time to a timeout in seconds")?,
                    },
                };
                hub.set_task(&entry, &name, task)?;
                writeln!(
                    out,
                    "Saved {name}. Run phub apply {} to update its runtime.",
                    entry.name
                )?;
            }
            TaskCommand::Remove { project, name } => {
                let entry = resolve(Some(&project))?;
                hub.remove_task(&entry, &name)?;
                writeln!(
                    out,
                    "Removed {name}. Run phub apply {} to update its runtime.",
                    entry.name
                )?;
            }
        },
        Command::Apply(args) => {
            let entry = resolve(args.target.name.as_deref())?;
            eprintln!(
                "Applying recreates the container and keeps the isolated HOME. Packages installed manually in the container layer are reset. Put them in setup or Containerfile to keep them."
            );
            if !args.yes && !ask_yes("Apply configuration? [y/N] ")? {
                eprintln!("Cancelled");
                return Ok(1);
            }
            hub.apply(&entry, output)?;
            workspace::close_project(&hub, &entry)?;
            writeln!(out, "Applied configuration for {}", entry.name)?;
        }
        Command::Code {
            target,
            editor,
            terminal_profile,
            attach_podman,
        } => {
            let entry = resolve(target.name.as_deref())?;
            if attach_podman {
                return Ok(hub.attach_podman(&entry, editor.into(), output)?);
            }
            return Ok(hub.code(&entry, editor.into(), terminal_profile, output)?);
        }
        Command::LspShim {
            target,
            program,
            map_uris,
        } => {
            let entry = resolve(target.name.as_deref())?;
            let path = hub.lsp_shim(&entry, &program, map_uris, output)?;
            writeln!(out, "{}", path.display())?;
        }
        Command::LspStdio { project, argv } => {
            drop(out);
            return lsp::run(&resolve(Some(&project))?, &argv);
        }
        Command::ExportApp {
            target,
            program,
            id,
            replace,
            label,
            icon,
            container_icon,
            args,
        } => {
            let entry = resolve(target.name.as_deref())?;
            let path = hub.export_app(
                &entry,
                &AppOptions {
                    program: &program,
                    id: id.as_deref(),
                    replace,
                    args: &args,
                    label: label.as_deref(),
                    icon: icon
                        .as_deref()
                        .map(AppIcon::Host)
                        .or_else(|| container_icon.as_deref().map(AppIcon::Container)),
                },
                output,
            )?;
            writeln!(out, "Exported launcher at {}", path.display())?;
        }
        Command::UnexportApp { first, app } => {
            let (name, app) = app
                .as_deref()
                .map_or((None, first.as_str()), |app| (Some(first.as_str()), app));
            let entry = resolve(name)?;
            if hub.unexport_app(&entry, app)? {
                writeln!(out, "Removed launcher {app}")?;
            } else {
                writeln!(out, "No launcher named {app}")?;
            }
        }
        Command::ExportedApps(target) => {
            let entry = resolve(target.name.as_deref())?;
            let apps = hub.exported_apps(&entry)?;
            if apps.is_empty() {
                writeln!(out, "No exported apps for {}.", entry.name)?;
            }
            for (name, app) in apps {
                writeln!(out, "{name}  {}\n  {}", app.label, app.desktop.display())?;
            }
        }
        Command::Snapshot { target, tag } => {
            let entry = resolve(target.name.as_deref())?;
            let image = hub.snapshot(&entry, tag.as_deref(), output)?;
            writeln!(out, "Saved snapshot {image}")?;
        }
        Command::Export {
            target,
            output: archive,
            snapshot,
        } => {
            let entry = resolve(target.name.as_deref())?;
            eprintln!(
                "ProjectHub temporarily stops running containers to archive files and service data."
            );
            hub.export_project(&entry, &archive, snapshot.as_deref(), output)?;
            writeln!(out, "Exported {} to {}", entry.name, archive.display())?;
        }
        Command::Import { archive, path } => {
            let entry = hub.import_project(&archive, &path)?;
            writeln!(
                out,
                "Imported {} at {}",
                entry.name,
                entry.workspace_path.display()
            )?;
        }
        Command::Devices { command } => match command {
            DeviceCommand::Attach(args) => {
                let (name, path) = args.target();
                let entry = resolve(name)?;
                let path = hub.attach_device(&entry, path, output)?;
                writeln!(
                    out,
                    "Configured {} for {}. Run 'phub apply {}'.",
                    path.display(),
                    entry.name,
                    entry.name
                )?;
            }
            DeviceCommand::Detach(args) => {
                let (name, path) = args.target();
                let entry = resolve(name)?;
                if hub.detach_device(&entry, path, output)? {
                    writeln!(
                        out,
                        "Removed {} from {}. Run 'phub apply {}'.",
                        path.display(),
                        entry.name,
                        entry.name
                    )?;
                } else {
                    writeln!(
                        out,
                        "{} is not configured for {}.",
                        path.display(),
                        entry.name
                    )?;
                }
            }
            DeviceCommand::Scan => {}
        },
        Command::Clean { ref args, .. } | Command::Delete(ref args) => {
            let delete = matches!(cli.command, Command::Delete(_));
            let prune_image = matches!(
                cli.command,
                Command::Clean {
                    prune_image: true,
                    ..
                }
            );
            let entry = resolve(args.target.name.as_deref())?;
            if !args.yes && !confirm(&entry.name, &entry.workspace_path, delete)? {
                eprintln!("Cancelled");
                return Ok(1);
            }
            if delete {
                workspace::close_project(&hub, &entry)?;
                hub.delete(&entry)?;
                writeln!(out, "Deleted {}", entry.name)?;
            } else {
                hub.clean_with_image(&entry, prune_image)?;
                workspace::close_project(&hub, &entry)?;
                writeln!(
                    out,
                    "Cleaned {}. Project files kept at {}",
                    entry.name,
                    entry.workspace_path.display()
                )?;
            }
        }
        Command::Templates => {
            for template in hub.templates()? {
                writeln!(out, "{}  {}", template.name, template.source)?;
                writeln!(out, "  {}", template.description)?;
                if let Some(error) = template.error {
                    eprintln!("{}: {error}", template.name);
                }
            }
        }
        Command::Catalog { os: Some(base) } => {
            writeln!(out, "{}", base.label())?;
            if let Some(reason) = base.unavailable_reason() {
                writeln!(out, "{reason}")?;
            }
            for &package in Package::ALL {
                if package.unavailable_reason(Some(base), &[]).is_none() {
                    writeln!(out, "{}  {}", value_name(package)?, package.description())?;
                }
            }
        }
        Command::Catalog { os: None } => {
            for &base in Base::ALL {
                writeln!(out, "{}  {}", value_name(base)?, base.description())?;
            }
            writeln!(out, "Use phub catalog --os PROFILE to list its packages.")?;
        }
        Command::Images => {
            for image in hub.local_images()? {
                writeln!(out, "{image}")?;
            }
        }
        Command::Settings { target, settings } => {
            let entry = resolve(target.name.as_deref())?;
            let password = settings.password()?;
            settings.save(&hub, &entry, password.as_ref().map(|p| p.as_str()))?;
            let preferences = hub.terminal_preferences(&entry)?;
            let protected = hub.has_root_password(&entry)?;
            writeln!(out, "Terminal       {}", value_name(preferences.emulator)?)?;
            writeln!(out, "Shell          {}", value_name(preferences.shell)?)?;
            writeln!(
                out,
                "Root password  {}",
                if protected { "Enabled" } else { "Disabled" }
            )?;
        }
        Command::Doctor
        | Command::Tui { .. }
        | Command::Mcp
        | Command::Update { .. }
        | Command::Remove { .. } => {}
    }
    Ok(0)
}

fn maintenance(action: &str, yes: bool) -> Result<i32> {
    const SETUP: &str = include_str!("../../../setup.sh");
    let mut command = process::Command::new("bash");
    if action == "--update" {
        command.args(["-c", r#"
set -eu
installer=$(mktemp)
trap 'rm -f -- "$installer"' EXIT
embedded=$1
shift
status=$(curl --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --connect-timeout 10 --max-time 30 --max-filesize 65536 --output "$installer" --write-out '%{http_code}' \
    'https://github.com/aToom13/ProjectHub/releases/latest/download/setup.sh')
case "$status" in
    200) bash "$installer" "$@" ;;
    404) bash -c "$embedded" 'phub setup' "$@" ;;
    *) printf 'Cannot download the ProjectHub updater (HTTP %s).\n' "$status" >&2; exit 1 ;;
esac
"#, "phub update", SETUP, action]);
    } else {
        command.args(["-c", SETUP, "phub setup", action]);
    }
    if yes {
        command.arg("--yes");
    }
    let status = command.status().context("Run ProjectHub setup with Bash")?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
}

fn cwd() -> Result<PathBuf> {
    env::current_dir().context("Read current directory")
}

fn run_target(
    direct: bool,
    mut root: bool,
    words: &[String],
    registered: impl FnOnce(&str) -> Result<bool>,
) -> Result<(Option<&str>, bool, &[String])> {
    if direct || words.len() < 2 {
        return Ok((None, root, words));
    }
    let (head, rest) = words.split_first().context("Specify a command")?;
    let selector_flags = rest.first().is_some_and(|word| word == "--root");
    let tail = if selector_flags { &rest[1..] } else { rest };
    if let Some((separator, args)) = tail.split_first()
        && separator == "--"
    {
        if args.is_empty() {
            bail!("Specify a command after --");
        }
        return Ok((Some(head), root || selector_flags, args));
    }
    if registered(head)? {
        root |= selector_flags;
        if tail.is_empty() {
            bail!("Specify a command to run");
        }
        return Ok((Some(head), root, tail));
    }
    Ok((None, root, words))
}

fn confirm(name: &str, path: &Path, delete: bool) -> Result<bool> {
    if delete {
        return Ok(prompt(&format!(
            "Permanently delete {} and its environment? Type {name} to confirm: ",
            path.display()
        ))?
        .trim_end_matches(['\r', '\n'])
            == name);
    }
    ask_yes(&format!(
        "Remove the environment for {name}? Project files will be kept. [y/N] "
    ))
}

fn ask_yes(message: &str) -> Result<bool> {
    let input = prompt(message)?;
    Ok(input.trim().eq_ignore_ascii_case("y") || input.trim().eq_ignore_ascii_case("yes"))
}

fn prompt(message: &str) -> Result<String> {
    if !io::stdin().is_terminal() {
        bail!("Confirmation requires a terminal or --yes");
    }
    let stderr = io::stderr();
    let mut prompt = stderr.lock();
    write!(prompt, "{message}")?;
    prompt.flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(input)
}

fn print_list(
    out: &mut impl Write,
    projects: Vec<ProjectSummary>,
    columns: Option<usize>,
) -> io::Result<()> {
    if projects.is_empty() {
        return writeln!(out, "No registered projects. Run phub create or phub init.");
    }
    let name_width = projects
        .iter()
        .map(|project| project.name.len())
        .max()
        .unwrap_or(0)
        .max(4);
    let template_width = projects
        .iter()
        .filter_map(|project| project.template.as_ref().map(String::len))
        .max()
        .unwrap_or(0)
        .max(8);
    let image_width = projects
        .iter()
        .filter_map(|project| project.image.as_ref().map(String::len))
        .max()
        .unwrap_or(0)
        .max(5);
    let state_width = projects
        .iter()
        .map(|project| project.state.len())
        .max()
        .unwrap_or(0)
        .max(5);
    let home: Vec<_> = projects
        .iter()
        .map(|project| project.home_bytes.map_or_else(|| "—".into(), human_bytes))
        .collect();
    let home_width = home
        .iter()
        .map(String::len)
        .max()
        .unwrap_or(0)
        .max("HOME".len());
    if columns.is_some_and(|columns| {
        name_width + template_width + image_width + state_width + home_width + 2 * 4 > columns
    }) {
        for (project, usage) in projects.into_iter().zip(home) {
            writeln!(out, "{}", project.name)?;
            writeln!(out, "  State  {}", project.state)?;
            if let Some(image) = &project.image {
                writeln!(out, "  Image  {image}")?;
            }
            if let Some(template) = &project.template {
                writeln!(out, "  Template  {template}")?;
            }
            writeln!(out, "  HOME  {usage}")?;
        }
        return Ok(());
    }
    writeln!(
        out,
        "{:<name_width$}  {:<template_width$}  {:<image_width$}  {:<state_width$}  HOME",
        "NAME", "TEMPLATE", "IMAGE", "STATE"
    )?;
    for (project, usage) in projects.into_iter().zip(home) {
        writeln!(
            out,
            "{:<name_width$}  {:<template_width$}  {:<image_width$}  {:<state_width$}  {usage}",
            project.name,
            project.template.as_deref().unwrap_or("-"),
            project.image.as_deref().unwrap_or("-"),
            project.state
        )?;
    }
    Ok(())
}

fn human_bytes(bytes: u64) -> String {
    let (scale, unit) = [
        (1 << 40, "TiB"),
        (1 << 30, "GiB"),
        (1 << 20, "MiB"),
        (1 << 10, "KiB"),
    ]
    .into_iter()
    .find(|(scale, _)| bytes >= *scale)
    .unwrap_or((1, "B"));
    if scale == 1 {
        format!("{bytes} {unit}")
    } else {
        let tenths = (bytes % scale) * 10 / scale;
        format!("{}.{tenths} {unit}", bytes / scale)
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn clap_command_tree_has_no_conflicting_arguments() {
        super::Cli::command().debug_assert();
    }
    use super::*;

    #[test]
    fn list_switches_to_labels_when_the_home_column_would_overflow() {
        let record = || ProjectSummary {
            id: "11111111".into(),
            name: "robot".into(),
            template: None,
            image: Some("ubuntu".into()),
            config_error: None,
            setup_pending: false,
            state: "running".into(),
            services: Default::default(),
            activity: None,
            home_bytes: Some(u64::MAX),
        };
        let mut wide = Vec::new();
        print_list(&mut wide, vec![record()], None).unwrap();
        let wide = String::from_utf8(wide).unwrap();
        assert!(wide.starts_with("NAME") && wide.contains("STATE"));
        let width = wide.lines().map(str::len).max().unwrap();
        let mut narrow = Vec::new();
        print_list(&mut narrow, vec![record()], Some(width - 1)).unwrap();
        let narrow = String::from_utf8(narrow).unwrap();
        assert!(narrow.starts_with("robot\n  State  running\n"));
        assert!(narrow.contains("  Image  ubuntu\n"));
    }

    #[test]
    fn parses_device_and_launcher_targets_with_or_without_project_names() {
        for command in ["attach", "detach"] {
            for project in [None, Some("robot")] {
                let cli = Cli::try_parse_from(
                    ["phub", "devices", command]
                        .into_iter()
                        .chain(project)
                        .chain(["/dev/video0"]),
                )
                .unwrap();
                let target = match cli.command {
                    Command::Devices {
                        command: DeviceCommand::Attach(target) | DeviceCommand::Detach(target),
                    } => target,
                    _ => panic!("expected device edit"),
                };
                assert_eq!(target.target(), (project, Path::new("/dev/video0")));
            }
        }
        for (words, expected_first, expected_app) in [
            (vec!["phub", "unexport-app", "demo"], "demo", None),
            (
                vec!["phub", "unexport-app", "robot", "demo"],
                "robot",
                Some("demo"),
            ),
        ] {
            let command = Cli::try_parse_from(words).unwrap().command;
            assert!(
                matches!(command, Command::UnexportApp { first, app } if first == expected_first && app.as_deref() == expected_app)
            );
        }
    }

    #[test]
    fn forwards_flags_and_preserves_explicit_project_selection() {
        for (input, direct, expected_name, expected_args, expected_root) in [
            (
                vec!["run", "echo", "-n", "hello"],
                false,
                None,
                vec!["echo", "-n", "hello"],
                false,
            ),
            (
                vec!["run", "demo", "--root", "--", "id", "-u"],
                false,
                Some("demo"),
                vec!["id", "-u"],
                true,
            ),
            (
                vec!["run", "--root", "--", "demo", "--"],
                true,
                None,
                vec!["demo", "--"],
                true,
            ),
            (
                vec!["run", "demo", "cat"],
                false,
                Some("demo"),
                vec!["cat"],
                false,
            ),
        ] {
            let cli = Cli::try_parse_from(std::iter::once("phub").chain(input)).unwrap();
            let Command::Run { root, words } = cli.command else {
                panic!("expected run");
            };
            let (project, root, args) =
                run_target(direct, root, &words, |name| Ok(name == "demo")).unwrap();
            assert_eq!(
                (project, args, root),
                (
                    expected_name,
                    expected_args
                        .iter()
                        .map(|arg| (*arg).to_owned())
                        .collect::<Vec<_>>()
                        .as_slice(),
                    expected_root
                )
            );
        }
    }
}
