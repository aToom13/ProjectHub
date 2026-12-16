//! JSON-RPC tool parameter schemas and setup helpers for the MCP server.

use std::{net::SocketAddr, path::PathBuf};

use anyhow::Result;
use projecthub_core::{
    config::{Access, IpcMode, NetworkMode},
    lifecycle::{Hub, RegisterOptions},
    provisioning::{Base, Package, Provisioning},
    registry::ProjectEntry,
    tasks::Task,
    terminal::{Emulator, Shell},
};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::HostEditor;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectParams {
    /// Explicit registered ProjectHub project name.
    pub(super) project: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateParams {
    pub(super) project: String,
    /// Absolute path to the new workspace.
    pub(super) path: PathBuf,
    /// Built-in or user template, such as ubuntu or python.
    pub(super) template: Option<String>,
    /// Explicit OCI image, if needed.
    pub(super) image: Option<String>,
    /// Catalog and access settings for the new workspace.
    pub(super) options: Option<SetupOptions>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PathParams {
    /// Absolute path to the workspace directory.
    pub(super) path: PathBuf,
    /// Override the folder name when creating new configuration.
    pub(super) project: Option<String>,
    pub(super) template: Option<String>,
    pub(super) image: Option<String>,
    /// Options used when generating new configuration for this folder.
    pub(super) options: Option<SetupOptions>,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SetupOptions {
    pub(super) os: Option<Base>,
    pub(super) packages: Vec<Package>,
    pub(super) skip_packages: Vec<Package>,
    pub(super) access: Option<Access>,
    pub(super) emulator: Option<Emulator>,
    pub(super) shell: Option<Shell>,
    pub(super) start: bool,
}

impl SetupOptions {
    pub(super) fn registration<'a>(
        &self,
        template: Option<&'a str>,
        image: Option<&'a str>,
    ) -> RegisterOptions<'a> {
        RegisterOptions {
            template,
            image,
            access: self.access,
            capabilities: None,
            start: false,
            refresh_identity: false,
        }
    }

    pub(super) fn provisioning(&self) -> Provisioning<'_> {
        Provisioning {
            base: self.os,
            packages: &self.packages,
            excluded_defaults: &self.skip_packages,
        }
    }

    pub(super) fn finish(&self, hub: &Hub, entry: &ProjectEntry) -> Result<Value> {
        if self.emulator.is_some() || self.shell.is_some() {
            hub.set_terminal_preferences(entry, self.emulator, self.shell)?;
        }
        if self.start {
            hub.start(entry, |_| {})?;
        }
        Ok(json!({
            "project": entry.name,
            "workspace": entry.workspace_path,
            "started": self.start,
        }))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfirmParams {
    pub(super) project: String,
    /// The exact registered project name, as confirmation.
    pub(super) confirm: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SnapshotParams {
    pub(super) project: String,
    pub(super) tag: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportParams {
    pub(super) project: String,
    /// Absolute output path for the archive.
    pub(super) output: PathBuf,
    pub(super) snapshot: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportParams {
    /// Absolute path to a trusted ProjectHub archive.
    pub(super) archive: PathBuf,
    /// Absolute path to a new workspace directory.
    pub(super) path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RunParams {
    /// Explicit registered ProjectHub project name.
    pub(super) project: String,
    /// Guest executable followed by its literal arguments.
    pub(super) argv: Vec<String>,
    /// Maximum command duration in seconds, from 1 to 600. Defaults to 180.
    pub(super) timeout_seconds: Option<u64>,
    /// Run as container root when the project's root policy allows noninteractive access.
    #[serde(default)]
    pub(super) root: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfigPatch {
    pub(super) project: String,
    /// Complete values for the top-level YAML fields to replace. Null removes a field.
    pub(super) patch: serde_json::Map<String, Value>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SetTaskParams {
    pub(super) project: String,
    pub(super) name: String,
    pub(super) task: Task,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NamedTask {
    pub(super) project: String,
    pub(super) name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CleanParams {
    pub(super) project: String,
    /// The exact registered project name, as confirmation.
    pub(super) confirm: String,
    #[serde(default)]
    pub(super) prune_image: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SettingsParams {
    pub(super) project: String,
    pub(super) emulator: Option<Emulator>,
    pub(super) shell: Option<Shell>,
    /// Absolute path to a private regular file with the root password on one line.
    pub(super) root_password_file: Option<PathBuf>,
    #[serde(default)]
    pub(super) clear_root_password: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceParams {
    pub(super) project: String,
    pub(super) path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AppParams {
    pub(super) project: String,
    pub(super) app: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ExportAppParams {
    pub(super) project: String,
    pub(super) program: String,
    pub(super) id: Option<String>,
    pub(super) label: Option<String>,
    #[serde(default)]
    pub(super) replace: bool,
    #[serde(default)]
    pub(super) argv: Vec<String>,
    pub(super) host_icon: Option<PathBuf>,
    pub(super) guest_icon: Option<PathBuf>,
}

impl HostEditor {
    pub(super) fn name(&self) -> &'static str {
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
pub(super) struct EditorParams {
    pub(super) project: String,
    pub(super) editor: HostEditor,
    #[serde(default)]
    pub(super) terminal_profile: bool,
    #[serde(default)]
    pub(super) attach_podman: bool,
    /// Terminal window to use for Neovim.
    pub(super) terminal: Option<Emulator>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LspParams {
    pub(super) project: String,
    pub(super) program: String,
    #[serde(default)]
    pub(super) map_uris: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct CatalogParams {
    /// Optional OS to filter packages for.
    pub(super) os: Option<Base>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenPortParams {
    pub(super) project: String,
    /// Exact host socket address from runtime_activity.
    pub(super) address: SocketAddr,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenShellParams {
    pub(super) project: String,
    pub(super) columns: Option<u16>,
    pub(super) rows: Option<u16>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ShellParams {
    pub(super) project: String,
    pub(super) session: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ShellInput {
    pub(super) project: String,
    pub(super) session: String,
    /// Literal UTF-8 text to type into the shell, without terminal control characters.
    pub(super) text: Option<String>,
    /// Terminal key names such as Enter, Up, Tab, Escape or C-c.
    #[serde(default)]
    pub(super) keys: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ShellResize {
    pub(super) project: String,
    pub(super) session: String,
    pub(super) columns: u16,
    pub(super) rows: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ClickParams {
    /// Explicit registered ProjectHub project name.
    pub(super) project: String,
    /// Horizontal pixel in the project's screenshot, starting at zero.
    pub(super) x: u16,
    /// Vertical pixel in the project's screenshot, starting at zero.
    pub(super) y: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct TypeParams {
    /// Explicit registered ProjectHub project name.
    pub(super) project: String,
    /// Text to type into the focused project window, without control characters.
    pub(super) text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GuiKeyParams {
    pub(super) project: String,
    /// XKB key name, such as Return, Escape, F5 or a.
    pub(super) key: String,
    /// Hold any of ctrl, shift, alt and logo when pressing the key.
    #[serde(default)]
    pub(super) modifiers: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GuiFocusParams {
    pub(super) project: String,
    /// Window ID returned by gui_list_windows.
    pub(super) window_id: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SecurityUpdateParams {
    pub(super) project: String,
    /// Optional capability preset (isolated, private-gui, host) applied before individual overrides.
    pub(super) access: Option<Access>,
    /// Network mode override (isolated or host).
    pub(super) network: Option<NetworkMode>,
    /// IPC mode override (private or host).
    pub(super) ipc: Option<IpcMode>,
    /// Enable or disable host GPU passthrough.
    pub(super) gpu: Option<bool>,
    /// Enable or disable host GUI (X11/Wayland) forwarding.
    pub(super) gui: Option<bool>,
    /// Enable or disable isolated virtual GUI (Xvfb/Wayland + VNC).
    pub(super) virtual_gui: Option<bool>,
    /// Enable or disable host audio forwarding.
    pub(super) audio: Option<bool>,
    /// Enable or disable /dev/bus/usb passthrough.
    pub(super) usb_bus: Option<bool>,
    /// Enable or disable --group-add=keep-groups.
    pub(super) keep_groups: Option<bool>,
    /// Enable or disable SELinux container confinement.
    pub(super) selinux_confinement: Option<bool>,
    /// Enable or disable `--cap-drop=ALL` capability dropping.
    pub(super) drop_capabilities: Option<bool>,
    /// Enable or disable `--security-opt=no-new-privileges` and omitting container `NOPASSWD` sudo.
    pub(super) no_root: Option<bool>,
}

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(super) enum ImportExternalSource {
    #[default]
    Auto,
    Compose,
    Devcontainer,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportExternalParams {
    /// Absolute path to an existing local workspace directory.
    pub(super) path: PathBuf,
    /// External format to import: auto (default), compose, or devcontainer.
    #[serde(default)]
    pub(super) source: ImportExternalSource,
    /// Optional registered project name override.
    pub(super) name: Option<String>,
    /// Optional Compose or Dev Container config file path.
    pub(super) file: Option<PathBuf>,
    /// Primary Compose service name when importing multi-service Compose stacks.
    pub(super) service: Option<String>,
    /// Optional security preset override applied on top of imported settings.
    pub(super) access: Option<Access>,
    /// Start the container immediately after importing.
    #[serde(default)]
    pub(super) start: bool,
}
