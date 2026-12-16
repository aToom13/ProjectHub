//! Clap CLI definitions for ProjectHub.

use std::path::{Path, PathBuf};

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use projecthub_core::{
    config::{Access, IpcMode, NetworkMode, SecurityPatch},
    ide::Editor,
    lifecycle::RegisterOptions,
    provisioning::{Base, Package, Provisioning},
};
use rmcp::schemars;

use crate::{
    DASHBOARD_APP, DASHBOARD_SHELL,
    mcp::McpProfile,
    project_options::{
        LocalOptions, ShellOptions, base_parser, default_package_parser, package_parser,
    },
};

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
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Subcommand)]
pub(crate) enum Command {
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
        /// Import an existing Docker/Podman Compose file into projecthub.yaml
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "",
            value_name = "FILE",
            conflicts_with = "from_devcontainer"
        )]
        from_compose: Option<String>,
        /// Primary Compose service to map to the main project environment
        #[arg(long, requires = "from_compose")]
        service: Option<String>,
        /// Import an existing .devcontainer/devcontainer.json into projecthub.yaml
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "",
            value_name = "FILE",
            conflicts_with = "from_compose"
        )]
        from_devcontainer: Option<String>,
        /// Start the container and run setup immediately
        #[arg(long)]
        start: bool,
        /// Workspace directory (defaults to the current directory)
        #[arg(long)]
        path: Option<PathBuf>,
        /// Refresh the stored workspace identity after filesystem recovery
        #[arg(long)]
        refresh_identity: bool,
        /// Confirm identity refresh without an interactive prompt
        #[arg(long, short, requires = "refresh_identity")]
        yes: bool,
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
    /// Inspect or update the project's container isolation and security capabilities
    Security {
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        patch: SecurityPatchArgs,
        /// Print JSON instead of a formatted summary
        #[arg(long)]
        json: bool,
    },
    /// Manage the project's background applications
    App {
        #[command(subcommand)]
        command: AppCommand,
    },
    /// Control a project's private graphical session
    Gui {
        #[command(subcommand)]
        command: crate::gui::GuiCommand,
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
    Mcp {
        /// Predefined tool profile to expose (or set PROJECTHUB_MCP_PROFILE)
        #[arg(long, value_enum)]
        profile: Option<McpProfile>,
        /// Comma-separated list of exact MCP tool names to expose
        #[arg(long, value_delimiter = ',', value_name = "TOOL,...")]
        tools: Option<Vec<String>>,
        /// Allow update_project_security to widen host privileges (blocked by default)
        #[arg(long)]
        allow_security_escalation: bool,
    },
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
pub(crate) enum AppCommand {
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
pub(crate) enum Trigger {
    Start,
    Every,
    Daily,
    Hourly,
    Stop,
}

#[derive(Subcommand)]
pub(crate) enum TaskCommand {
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
        /// IANA time zone for daily and hourly tasks (defaults to UTC)
        #[arg(long)]
        timezone: Option<String>,
    },
    /// Remove a named task
    Remove { project: String, name: String },
}

#[derive(Clone, Copy, ValueEnum, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum HostEditor {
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
pub(crate) enum DeviceCommand {
    /// List serial, video, joystick, HID and raw USB devices
    Scan,
    /// Add a device to projecthub.yaml without restarting the container
    Attach(DeviceTarget),
    /// Remove a configured device, including when disconnected
    Detach(DeviceTarget),
}

#[derive(Args)]
pub(crate) struct DeviceTarget {
    /// Absolute device path, or the project name if PATH is supplied
    #[arg(value_name = "PROJECT_OR_PATH")]
    first: String,
    /// Absolute device path when selecting a project explicitly
    path: Option<PathBuf>,
}

impl DeviceTarget {
    pub(crate) fn target(&self) -> (Option<&str>, &Path) {
        match &self.path {
            Some(path) => (Some(&self.first), path),
            None => (None, Path::new(&self.first)),
        }
    }
}

#[derive(Args)]
pub(crate) struct Target {
    /// Project name (defaults to the project containing the current directory)
    pub(crate) name: Option<String>,
}

#[derive(Args)]
pub(crate) struct Removal {
    #[command(flatten)]
    pub(crate) target: Target,
    /// Confirm without an interactive prompt
    #[arg(long)]
    pub(crate) yes: bool,
}

#[derive(Args)]
pub(crate) struct Source {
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
    #[command(flatten)]
    pub(crate) security: SecurityPatchArgs,
}

#[derive(Args, Default, Clone)]
pub(crate) struct SecurityPatchArgs {
    /// Preset access mode (isolated, private-gui, host)
    #[arg(long, value_enum)]
    pub(crate) access: Option<ProjectAccess>,
    /// Container network namespace mode
    #[arg(long, value_enum)]
    pub(crate) network: Option<CliNetworkMode>,
    /// Container IPC namespace mode
    #[arg(long, value_enum)]
    pub(crate) ipc: Option<CliIpcMode>,
    /// Enable host GPU device passthrough (/dev/dri / Nvidia)
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "no_gpu")]
    pub(crate) gpu: bool,
    /// Disable host GPU device passthrough
    #[arg(long = "no-gpu", action = ArgAction::SetTrue, conflicts_with = "gpu")]
    pub(crate) no_gpu: bool,
    /// Enable host GUI (X11/Wayland) socket forwarding
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "no_gui")]
    pub(crate) gui: bool,
    /// Disable host GUI socket forwarding
    #[arg(long = "no-gui", action = ArgAction::SetTrue, conflicts_with = "gui")]
    pub(crate) no_gui: bool,
    /// Enable isolated virtual display (Xvfb/Wayland + VNC)
    #[arg(long = "virtual-gui", action = ArgAction::SetTrue, conflicts_with = "no_virtual_gui")]
    pub(crate) virtual_gui: bool,
    /// Disable isolated virtual display
    #[arg(long = "no-virtual-gui", action = ArgAction::SetTrue, conflicts_with = "virtual_gui")]
    pub(crate) no_virtual_gui: bool,
    /// Enable host PipeWire/PulseAudio socket forwarding
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "no_audio")]
    pub(crate) audio: bool,
    /// Disable host audio socket forwarding
    #[arg(long = "no-audio", action = ArgAction::SetTrue, conflicts_with = "audio")]
    pub(crate) no_audio: bool,
    /// Enable /dev/bus/usb passthrough for USB discovery
    #[arg(long = "usb-bus", action = ArgAction::SetTrue, conflicts_with = "no_usb_bus")]
    pub(crate) usb_bus: bool,
    /// Disable /dev/bus/usb passthrough
    #[arg(long = "no-usb-bus", action = ArgAction::SetTrue, conflicts_with = "usb_bus")]
    pub(crate) no_usb_bus: bool,
    /// Retain host supplementary groups (--group-add=keep-groups)
    #[arg(long = "keep-groups", action = ArgAction::SetTrue, conflicts_with = "no_keep_groups")]
    pub(crate) keep_groups: bool,
    /// Drop unnecessary host supplementary groups
    #[arg(long = "no-keep-groups", action = ArgAction::SetTrue, conflicts_with = "keep_groups")]
    pub(crate) no_keep_groups: bool,
    /// Keep SELinux/AppArmor container confinement enabled
    #[arg(long = "selinux-confinement", action = ArgAction::SetTrue, conflicts_with = "no_selinux_confinement")]
    pub(crate) selinux_confinement: bool,
    /// Disable SELinux label confinement (--security-opt label=disable)
    #[arg(long = "no-selinux-confinement", action = ArgAction::SetTrue, conflicts_with = "selinux_confinement")]
    pub(crate) no_selinux_confinement: bool,
    /// Drop all Linux capabilities in the container (--cap-drop=ALL)
    #[arg(long = "drop-capabilities", action = ArgAction::SetTrue, conflicts_with = "no_drop_capabilities")]
    pub(crate) drop_capabilities: bool,
    /// Keep default rootless Podman container capabilities
    #[arg(long = "no-drop-capabilities", action = ArgAction::SetTrue, conflicts_with = "drop_capabilities")]
    pub(crate) no_drop_capabilities: bool,
    /// Block privilege escalation (--security-opt=no-new-privileges) and omit NOPASSWD sudo
    #[arg(long = "no-root", action = ArgAction::SetTrue, conflicts_with = "allow_root")]
    pub(crate) no_root: bool,
    /// Allow standard container sudo configuration (subject to host password policy)
    #[arg(long = "allow-root", action = ArgAction::SetTrue, conflicts_with = "no_root")]
    pub(crate) allow_root: bool,
}

fn opt_bool(on: bool, off: bool) -> Option<bool> {
    match (on, off) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

impl SecurityPatchArgs {
    pub(crate) fn is_empty(&self) -> bool {
        self.access.is_none()
            && self.network.is_none()
            && self.ipc.is_none()
            && !self.gpu
            && !self.no_gpu
            && !self.gui
            && !self.no_gui
            && !self.virtual_gui
            && !self.no_virtual_gui
            && !self.audio
            && !self.no_audio
            && !self.usb_bus
            && !self.no_usb_bus
            && !self.keep_groups
            && !self.no_keep_groups
            && !self.selinux_confinement
            && !self.no_selinux_confinement
            && !self.drop_capabilities
            && !self.no_drop_capabilities
            && !self.no_root
            && !self.allow_root
    }

    pub(crate) fn to_patch(&self) -> SecurityPatch {
        SecurityPatch {
            access: self.access.map(Access::from),
            network: self.network.map(NetworkMode::from),
            ipc: self.ipc.map(IpcMode::from),
            gpu: opt_bool(self.gpu, self.no_gpu),
            gui: opt_bool(self.gui, self.no_gui),
            virtual_gui: opt_bool(self.virtual_gui, self.no_virtual_gui),
            audio: opt_bool(self.audio, self.no_audio),
            usb_bus: opt_bool(self.usb_bus, self.no_usb_bus),
            keep_groups: opt_bool(self.keep_groups, self.no_keep_groups),
            selinux_confinement: opt_bool(self.selinux_confinement, self.no_selinux_confinement),
            drop_capabilities: opt_bool(self.drop_capabilities, self.no_drop_capabilities),
            no_root: opt_bool(self.no_root, self.allow_root),
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum ProjectAccess {
    Isolated,
    PrivateGui,
    Host,
}

impl From<ProjectAccess> for Access {
    fn from(value: ProjectAccess) -> Self {
        match value {
            ProjectAccess::Host => Self::Host,
            ProjectAccess::Isolated => Self::Isolated,
            ProjectAccess::PrivateGui => Self::PrivateGui,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum CliNetworkMode {
    Isolated,
    Host,
}

impl From<CliNetworkMode> for NetworkMode {
    fn from(value: CliNetworkMode) -> Self {
        match value {
            CliNetworkMode::Isolated => Self::Isolated,
            CliNetworkMode::Host => Self::Host,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum CliIpcMode {
    Private,
    Host,
}

impl From<CliIpcMode> for IpcMode {
    fn from(value: CliIpcMode) -> Self {
        match value {
            CliIpcMode::Private => Self::Private,
            CliIpcMode::Host => Self::Host,
        }
    }
}

impl Source {
    pub(crate) fn options(&self) -> RegisterOptions<'_> {
        let access = self.security.access.map(Access::from);
        let capabilities = if self.security.is_empty() {
            None
        } else {
            let mut caps = access.map(Access::capabilities).unwrap_or_default();
            caps.apply_patch(&self.security.to_patch());
            Some(caps)
        };
        RegisterOptions {
            template: self.template.as_deref(),
            image: self.image.as_deref(),
            start: false,
            access,
            capabilities,
            refresh_identity: false,
        }
    }

    pub(crate) fn provisioning(&self) -> Provisioning<'_> {
        Provisioning {
            base: self.os,
            packages: &self.packages,
            excluded_defaults: &self.excluded_defaults,
        }
    }
}
