//! Project configuration stored in `projecthub.yaml`.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    error::{CoreError, invalid, io_error},
    provisioning::ProvisionConfig,
    registry::{ProjectEntry, write_bytes_if_unchanged},
    tasks::{self, Task},
};

/// Name of the workspace configuration file.
pub const CONFIG_FILE: &str = "projecthub.yaml";

pub(crate) fn edit_config(
    entry: &ProjectEntry,
    notify: impl Fn(&str),
    edit: impl FnOnce(&mut ProjectConfig, &yaml_edit::Mapping) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    let path = entry.workspace_path.join(CONFIG_FILE);
    let meta = fs::symlink_metadata(&path)
        .map_err(|err| io_error("Inspect project configuration at", &path, err))?;
    if !meta.is_file() {
        return Err(invalid("Editing requires a regular projecthub.yaml file"));
    }
    let source = fs::read_to_string(&path).map_err(|err| io_error("Read", &path, err))?;
    let parse = |source: &str| {
        serde_yaml_ng::from_str::<ProjectConfig>(source).map_err(|source| CoreError::Yaml {
            path: path.clone(),
            source,
        })
    };
    let mut expected = parse(&source)?;
    if expected.name != entry.name {
        return Err(invalid(
            "projecthub.yaml name changed; restore the registered name",
        ));
    }
    expected.validate()?;
    let doc: yaml_edit::Document = source
        .parse()
        .map_err(|err| invalid(format!("Could not edit {}: {err}", path.display())))?;
    let mapping = doc
        .as_mapping()
        .ok_or_else(|| invalid("projecthub.yaml must be a mapping"))?;
    edit(&mut expected, &mapping)?;
    let edited = doc.to_string();
    let actual = parse(&edited)?;
    actual.validate()?;
    if actual.digest()? != expected.digest()?
        || actual.name != expected.name
        || actual.template != expected.template
    {
        return Err(invalid("Could not preserve the other YAML settings"));
    }
    if edited == source {
        return Ok(());
    }
    if let Some(backup) =
        write_bytes_if_unchanged(&path, edited.as_bytes(), meta.mode() & 0o777, Some(&source))?
    {
        notify(&format!(
            "Previous project configuration preserved at {}",
            backup.display()
        ));
    }
    Ok(())
}

/// Declarative environment configuration.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    /// Configuration schema version.
    pub version: u32,
    /// Local project name.
    pub name: String,
    /// Template identifier used at registration.
    pub template: Option<String>,
    /// OCI image reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Local image build recipe.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
    /// Workspace mount settings.
    #[serde(default)]
    pub workspace: Workspace,
    /// Host integration settings.
    #[serde(default)]
    pub capabilities: Capabilities,
    /// Additional host devices.
    #[serde(default)]
    pub devices: Vec<DeviceConfig>,
    /// Additional container environment variables.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Commands run in order on first startup.
    #[serde(default)]
    pub setup: Vec<String>,
    /// Distribution packages installed before user setup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provision: Option<ProvisionConfig>,
    /// Sidecars sharing the project's network namespace.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, Service>,
    /// Named lifecycle and scheduled commands in the main container.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tasks: BTreeMap<String, Task>,
}

/// A Containerfile build rooted in the project workspace.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// Build context relative to the project directory.
    pub context: PathBuf,
    /// Containerfile relative to the build context.
    pub containerfile: PathBuf,
    /// Build arguments passed verbatim to Podman.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub args: BTreeMap<String, String>,
}

/// Host device passthrough entry supporting optional hot-plug devices.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum DeviceConfig {
    /// Simple required device node path (backward-compatible string form).
    Path(PathBuf),
    /// Structured device entry allowing hot-plug devices to be marked optional.
    Detailed {
        /// Absolute path to the host device node or symlink.
        path: PathBuf,
        /// Skip missing devices at container creation/startup instead of failing.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        optional: bool,
    },
}

impl DeviceConfig {
    /// Return the configured host device path.
    pub fn path(&self) -> &Path {
        match self {
            Self::Path(path) | Self::Detailed { path, .. } => path,
        }
    }

    /// Return `true` when this device may be absent at container startup.
    pub fn is_optional(&self) -> bool {
        matches!(self, Self::Detailed { optional: true, .. })
    }
}

impl From<PathBuf> for DeviceConfig {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}

impl From<&Path> for DeviceConfig {
    fn from(path: &Path) -> Self {
        Self::Path(path.to_path_buf())
    }
}

impl From<&str> for DeviceConfig {
    fn from(path: &str) -> Self {
        Self::Path(PathBuf::from(path))
    }
}

/// Configuration for one Podman sidecar.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// OCI image reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Local Containerfile build recipe for this sidecar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
    /// Override the image's command arguments, preserving its entrypoint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Optional executable and arguments replacing the image's entrypoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<Vec<String>>,
    /// Environment passed to the service.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Persist the service's data under the isolated environment directory.
    #[serde(default)]
    pub data_volume: bool,
    /// Mount target override for images with a nonstandard data directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_path: Option<PathBuf>,
}

/// Workspace mount options.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Workspace {
    /// Absolute mount target inside the container.
    pub container_path: PathBuf,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            container_path: "/workspace".into(),
        }
    }
}

/// Optional host integrations and container confinement settings.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Capabilities {
    /// Pass through graphics devices.
    pub gpu: bool,
    /// Connect X11 and Wayland.
    pub gui: bool,
    /// Use a private, headless graphical session in place of host graphics.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub virtual_gui: bool,
    /// Connect PipeWire and PulseAudio.
    pub audio: bool,
    /// Bind the raw USB bus so libusb can see newly connected devices.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub usb_bus: bool,
    /// Select the container network namespace.
    pub network: NetworkMode,
    /// Loopback-only host TCP ports mapped to guest ports in isolated mode.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub ports: BTreeMap<u16, u16>,
    /// Select the container IPC namespace.
    pub ipc: IpcMode,
    /// Inherit host supplementary groups (automatically enabled when GPU/devices/USB bus are requested).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keep_groups: bool,
    /// Keep SELinux container labeling active instead of passing `--security-opt label=disable`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub selinux_confinement: bool,
    /// Drop all Linux capabilities (`--cap-drop=ALL`, retaining only minimal bootstrap caps unless `no_root` is enabled).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub drop_capabilities: bool,
    /// Block privilege escalation (`--security-opt=no-new-privileges`) and omit container `NOPASSWD` sudo setup.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_root: bool,
}

/// Network namespace selection.
#[derive(
    Debug, Default, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    /// Share the host network namespace.
    Host,
    /// Use Podman's isolated rootless network.
    #[default]
    Isolated,
}

/// IPC namespace selection.
#[derive(
    Debug, Default, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum IpcMode {
    /// Share the host IPC namespace.
    Host,
    /// Provision a separate IPC namespace.
    #[default]
    Private,
}

/// Network and desktop access for a new workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Access {
    /// Share the host network, IPC, GPU, display, audio and supplementary groups.
    Host,
    /// Isolate networking and IPC and disable desktop and device forwarding.
    Isolated,
    /// Isolate host access and enable a private graphical session.
    PrivateGui,
}

/// Partial security and capability update applied to an existing workspace configuration.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SecurityPatch {
    /// Optional base preset applied before any explicit field overrides.
    pub access: Option<Access>,
    /// Override the container network namespace.
    pub network: Option<NetworkMode>,
    /// Override the container IPC namespace.
    pub ipc: Option<IpcMode>,
    /// Override host graphics device passthrough.
    pub gpu: Option<bool>,
    /// Override host X11 and Wayland socket forwarding.
    pub gui: Option<bool>,
    /// Override private headless GUI enablement.
    pub virtual_gui: Option<bool>,
    /// Override host PipeWire and PulseAudio socket forwarding.
    pub audio: Option<bool>,
    /// Override raw `/dev/bus/usb` binding.
    pub usb_bus: Option<bool>,
    /// Override `--group-add=keep-groups`.
    pub keep_groups: Option<bool>,
    /// Override SELinux container labeling confinement (`--security-opt label=disable` when false).
    pub selinux_confinement: Option<bool>,
    /// Override `--cap-drop=ALL` capability dropping.
    pub drop_capabilities: Option<bool>,
    /// Override `no-new-privileges` / disabling `NOPASSWD` sudo in container bootstrap.
    pub no_root: Option<bool>,
}

impl Access {
    /// Expand an access preset into concrete capabilities.
    pub fn capabilities(self) -> Capabilities {
        match self {
            Self::Isolated => Capabilities::default(),
            Self::PrivateGui => Capabilities {
                virtual_gui: true,
                ..Capabilities::default()
            },
            Self::Host => Capabilities {
                gpu: true,
                gui: true,
                audio: true,
                network: NetworkMode::Host,
                ipc: IpcMode::Host,
                keep_groups: true,
                ..Capabilities::default()
            },
        }
    }
}

impl Capabilities {
    /// Apply a partial security update, preserving configured ports.
    pub fn apply_patch(&mut self, patch: &SecurityPatch) {
        if let Some(access) = patch.access {
            let ports = std::mem::take(&mut self.ports);
            *self = access.capabilities();
            self.ports = ports;
        }
        if let Some(network) = patch.network {
            self.network = network;
        }
        if let Some(ipc) = patch.ipc {
            self.ipc = ipc;
        }
        if let Some(gpu) = patch.gpu {
            self.gpu = gpu;
        }
        if let Some(gui) = patch.gui {
            self.gui = gui;
        }
        if let Some(virtual_gui) = patch.virtual_gui {
            self.virtual_gui = virtual_gui;
        }
        if let Some(audio) = patch.audio {
            self.audio = audio;
        }
        if let Some(usb_bus) = patch.usb_bus {
            self.usb_bus = usb_bus;
        }
        if let Some(keep_groups) = patch.keep_groups {
            self.keep_groups = keep_groups;
        }
        if let Some(selinux_confinement) = patch.selinux_confinement {
            self.selinux_confinement = selinux_confinement;
        }
        if let Some(drop_capabilities) = patch.drop_capabilities {
            self.drop_capabilities = drop_capabilities;
        }
        if let Some(no_root) = patch.no_root {
            self.no_root = no_root;
        }
    }

    /// Return `true` when transitioning from `current` to `self` widens any host access or weakens confinement.
    pub fn is_escalation_from(&self, current: &Self) -> bool {
        (current.network == NetworkMode::Isolated && self.network == NetworkMode::Host)
            || (current.ipc == IpcMode::Private && self.ipc == IpcMode::Host)
            || (!current.gpu && self.gpu)
            || (!current.gui && self.gui)
            || (!current.virtual_gui && self.virtual_gui)
            || (!current.audio && self.audio)
            || (!current.usb_bus && self.usb_bus)
            || (!current.keep_groups && self.keep_groups)
            || (current.selinux_confinement && !self.selinux_confinement)
            || (current.drop_capabilities && !self.drop_capabilities)
            || (current.no_root && !self.no_root)
            || self
                .ports
                .iter()
                .any(|(host, guest)| current.ports.get(host) != Some(guest))
    }

    /// Return the preset name matching these capabilities (ignoring `ports`), or `"custom"`.
    pub fn preset_label(&self) -> &'static str {
        let mut normalized = self.clone();
        normalized.ports.clear();
        if normalized == Access::Isolated.capabilities() {
            "isolated"
        } else if normalized == Access::PrivateGui.capabilities() {
            "private-gui"
        } else if normalized == Access::Host.capabilities() {
            "host"
        } else {
            "custom"
        }
    }

    pub(crate) fn sync_to_yaml(&self, mapping: &yaml_edit::Mapping) -> Result<(), CoreError> {
        if mapping.get("capabilities").is_none() {
            mapping.set("capabilities", yaml_edit::YamlValue::mapping());
        }
        let capabilities = mapping
            .get_mapping("capabilities")
            .ok_or_else(|| invalid("capabilities must be an editable mapping"))?;
        capabilities.set("gpu", self.gpu);
        capabilities.set("gui", self.gui);
        if self.virtual_gui {
            capabilities.set("virtual_gui", true);
        } else {
            let _ = capabilities.remove("virtual_gui");
        }
        capabilities.set("audio", self.audio);
        if self.usb_bus {
            capabilities.set("usb_bus", true);
        } else {
            let _ = capabilities.remove("usb_bus");
        }
        capabilities.set(
            "network",
            match self.network {
                NetworkMode::Host => "host",
                NetworkMode::Isolated => "isolated",
            },
        );
        capabilities.set(
            "ipc",
            match self.ipc {
                IpcMode::Host => "host",
                IpcMode::Private => "private",
            },
        );
        if self.keep_groups {
            capabilities.set("keep_groups", true);
        } else {
            let _ = capabilities.remove("keep_groups");
        }
        if self.selinux_confinement {
            capabilities.set("selinux_confinement", true);
        } else {
            let _ = capabilities.remove("selinux_confinement");
        }
        if self.drop_capabilities {
            capabilities.set("drop_capabilities", true);
        } else {
            let _ = capabilities.remove("drop_capabilities");
        }
        if self.no_root {
            capabilities.set("no_root", true);
        } else {
            let _ = capabilities.remove("no_root");
        }
        Ok(())
    }
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            gpu: false,
            gui: false,
            virtual_gui: false,
            audio: false,
            usb_bus: false,
            network: NetworkMode::Isolated,
            ports: BTreeMap::new(),
            ipc: IpcMode::Private,
            keep_groups: false,
            selinux_confinement: false,
            drop_capabilities: false,
            no_root: false,
        }
    }
}

impl ProjectConfig {
    /// Load and validate the configuration in a workspace.
    ///
    /// # Errors
    /// Returns the underlying read, parse or validation error.
    pub fn load(workspace: &Path) -> Result<Self, CoreError> {
        let path = workspace.join(CONFIG_FILE);
        let text = fs::read_to_string(&path).map_err(|err| io_error("Read", &path, err))?;
        let config: Self =
            serde_yaml_ng::from_str(&text).map_err(|source| CoreError::Yaml { path, source })?;
        config.validate()?;
        Ok(config)
    }

    /// Write a new configuration without replacing an existing file.
    pub(crate) fn write_new(&self, workspace: &Path) -> Result<(), CoreError> {
        self.validate()?;
        let path = workspace.join(CONFIG_FILE);
        let text = serde_yaml_ng::to_string(self).map_err(|source| CoreError::Yaml {
            path: path.clone(),
            source,
        })?;
        let mut file = tempfile::NamedTempFile::new_in(workspace)
            .map_err(|err| io_error("Create temporary configuration for", &path, err))?;
        file.write_all(text.as_bytes())
            .and_then(|()| {
                file.as_file()
                    .set_permissions(fs::Permissions::from_mode(0o644))
            })
            .and_then(|()| file.as_file().sync_all())
            .map_err(|err| io_error("Write", &path, err))?;
        file.persist_noclobber(&path)
            .map_err(|err| io_error("Install configuration at", &path, err.error))?;
        crate::registry::sync_parent(&path)?;
        Ok(())
    }

    /// Check the schema version, names, paths and reserved environment keys.
    ///
    /// # Errors
    /// Returns an invalid-configuration error when a value falls outside the supported schema.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.version != 1 {
            return Err(invalid(format!(
                "Unsupported projecthub.yaml version {} (expected 1)",
                self.version
            )));
        }
        validate_name(&self.name)?;
        tasks::validate(&self.tasks)?;
        if self.capabilities.virtual_gui && self.capabilities.network != NetworkMode::Isolated {
            return Err(invalid(
                "capabilities.virtual_gui requires network: isolated for a private X11 socket namespace",
            ));
        }
        if !self.capabilities.ports.is_empty() && self.capabilities.network != NetworkMode::Isolated
        {
            return Err(invalid("capabilities.ports requires network: isolated"));
        }
        if self
            .capabilities
            .ports
            .iter()
            .any(|(&host, &guest)| host == 0 || guest == 0)
        {
            return Err(invalid("Published ports must be between 1 and 65535"));
        }
        if let Some(provision) = &self.provision {
            provision.validate(self.image.as_deref())?;
        }
        match (&self.image, &self.build) {
            (Some(image), None) => validate_image(image)?,
            (None, Some(build)) => {
                validate_build_path(&build.context)?;
                validate_build_path(&build.containerfile)?;
                validate_variables(&build.args)?;
            }
            _ => return Err(invalid("Specify exactly one of image or build")),
        }
        for (name, service) in &self.services {
            validate_name(name)?;
            match (&service.image, &service.build) {
                (Some(image), None) => validate_image(image)?,
                (None, Some(build)) => {
                    validate_build_path(&build.context)?;
                    validate_build_path(&build.containerfile)?;
                    validate_variables(&build.args)?;
                }
                _ => {
                    return Err(invalid(format!(
                        "Service {name} must specify exactly one of image or build"
                    )));
                }
            }
            validate_variables(&service.env)?;
            if service.command.iter().any(|arg| arg.contains('\0'))
                || service.entrypoint.as_ref().is_some_and(|args| {
                    args.first().is_none_or(String::is_empty)
                        || args.iter().any(|arg| arg.contains('\0'))
                })
            {
                return Err(invalid(format!(
                    "Invalid command or entrypoint for service {name}"
                )));
            }
            if let Some(path) = &service.data_path
                && (!service.data_volume || !valid_data_path(path))
            {
                return Err(invalid(format!("Invalid services.{name}.data_path")));
            }
        }
        let target = &self.workspace.container_path;
        let Some(value) = target.to_str() else {
            return Err(invalid("workspace.container_path must be UTF-8"));
        };
        if !target.is_absolute()
            || value.contains([':', '\0'])
            || value[1..]
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            || [
                "/home",
                "/root",
                "/opt/ros",
                "/etc",
                "/dev",
                "/proc",
                "/sys",
                "/run",
                "/bin",
                "/sbin",
                "/usr",
                "/lib",
                "/lib64",
                "/var/lib",
                "/var/cache",
                "/var/run",
                "/tmp/.X11-unix",
            ]
            .iter()
            .any(|reserved| target.starts_with(reserved) || Path::new(reserved).starts_with(target))
        {
            return Err(invalid(format!(
                "workspace.container_path {value:?} must be absolute, normalized and outside system mounts. Set it to /workspace to use the default mount."
            )));
        }
        for entry in &self.devices {
            let device = entry.path();
            let valid = device.is_absolute()
                && device.to_str().is_some_and(|p| {
                    let rest = &p[1..];
                    !p.contains([':', '\0'])
                        && !rest.is_empty()
                        && !rest.split('/').any(|part| matches!(part, "" | "." | ".."))
                })
                && !device
                    .components()
                    .any(|part| matches!(part, Component::ParentDir | Component::CurDir));
            if !valid {
                return Err(invalid(format!(
                    "Invalid device path: {}",
                    device.display()
                )));
            }
        }
        for (key, value) in &self.env {
            if !is_valid_variable_name(key)
                || value.contains('\0')
                || matches!(key.as_str(), "HOME" | "USER" | "LOGNAME" | "PHUB_PROJECT")
            {
                return Err(invalid(format!(
                    "Invalid or reserved environment key: {key:?}"
                )));
            }
        }
        if self.setup.iter().any(|command| command.contains('\0')) {
            return Err(invalid("setup commands cannot contain NUL"));
        }
        Ok(())
    }

    pub(crate) fn digest(&self) -> Result<String, CoreError> {
        let phase_one_fields = (
            &self.capabilities,
            &self.devices,
            &self.image,
            &self.workspace,
            &self.env,
            &self.setup,
        );
        // Retain the original hash for existing environments with the original schema.
        let bytes = if let Some(template) = &self.template {
            serde_json::to_vec(&(
                phase_one_fields,
                &self.build,
                &self.services,
                &self.provision,
                &self.tasks,
                template,
            ))
        } else if !self.tasks.is_empty() {
            serde_json::to_vec(&(
                phase_one_fields,
                &self.build,
                &self.services,
                &self.provision,
                &self.tasks,
            ))
        } else if let Some(provision) = &self.provision {
            serde_json::to_vec(&(phase_one_fields, &self.build, &self.services, provision))
        } else if self.build.is_none() && self.services.is_empty() {
            serde_json::to_vec(&phase_one_fields)
        } else {
            serde_json::to_vec(&(phase_one_fields, &self.build, &self.services))
        }
        .map_err(|source| CoreError::Json {
            path: CONFIG_FILE.into(),
            source,
        })?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }
}

pub(crate) fn validate_image(image: &str) -> Result<(), CoreError> {
    if image.is_empty()
        || image.starts_with('-')
        || image.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid(
            "image must be a nonempty OCI image reference without whitespace",
        ));
    }
    Ok(())
}

pub(crate) fn is_valid_variable_name(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn validate_variables(variables: &BTreeMap<String, String>) -> Result<(), CoreError> {
    for (key, value) in variables {
        if !is_valid_variable_name(key) || value.contains('\0') {
            return Err(invalid(format!("Invalid variable {key:?}")));
        }
    }
    Ok(())
}

fn validate_build_path(path: &Path) -> Result<(), CoreError> {
    use std::path::Component;

    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(invalid(format!(
            "Build path must stay in the workspace: {}",
            path.display()
        )));
    }
    crate::podman_spec::mount_path(path)?;
    Ok(())
}

pub(crate) fn valid_data_path(path: &Path) -> bool {
    path.to_str().is_some_and(|path| {
        path.strip_prefix('/').is_some_and(|relative| {
            !path.contains([':', '\0'])
                && !relative
                    .split('/')
                    .any(|part| matches!(part, "" | "." | ".."))
                && !matches!(
                    relative.split('/').next(),
                    Some("proc" | "sys" | "dev" | "etc")
                )
        })
    })
}

/// Check that a project name is usable in the registry and Podman.
pub fn validate_name(name: &str) -> Result<(), CoreError> {
    let mut bytes = name.bytes();
    let starts_correctly = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if starts_correctly
        && name.len() <= 48
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        Ok(())
    } else {
        Err(invalid(format!(
            "Invalid project name {name:?}; use 1–48 lowercase ASCII letters, digits, hyphens or underscores, starting with a letter or digit"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_defaults_optional_fields_and_keeps_explicit_settings() {
        let config: ProjectConfig = serde_yaml_ng::from_str(
            "version: 1\nname: drone\nimage: ubuntu\ncapabilities: {gui: true}\n",
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.workspace.container_path, Path::new("/workspace"));
        assert!(!config.capabilities.gpu);
        assert!(config.capabilities.gui && !config.capabilities.audio);
        assert_eq!(config.capabilities.network, NetworkMode::Isolated);
        assert_eq!(config.capabilities.ipc, IpcMode::Private);
        assert!(!config.capabilities.keep_groups && !config.capabilities.selinux_confinement);
        assert!(!config.capabilities.drop_capabilities && !config.capabilities.no_root);
        assert!(config.env.is_empty() && config.setup.is_empty() && config.devices.is_empty());
    }

    #[test]
    fn capabilities_escalation_checks_every_privilege_direction() {
        let base = Capabilities::default();
        assert!(!base.is_escalation_from(&base));

        // Tightening is never an escalation.
        let stricter = Capabilities {
            selinux_confinement: true,
            drop_capabilities: true,
            no_root: true,
            ..base.clone()
        };
        assert!(!stricter.is_escalation_from(&base));
        // Weakening confinement IS an escalation.
        assert!(base.is_escalation_from(&stricter));

        // Widening network/ipc/flags/ports is an escalation.
        for wider in [
            Capabilities {
                network: NetworkMode::Host,
                ..base.clone()
            },
            Capabilities {
                ipc: IpcMode::Host,
                ..base.clone()
            },
            Capabilities {
                gpu: true,
                ..base.clone()
            },
            Capabilities {
                gui: true,
                ..base.clone()
            },
            Capabilities {
                virtual_gui: true,
                ..base.clone()
            },
            Capabilities {
                audio: true,
                ..base.clone()
            },
            Capabilities {
                usb_bus: true,
                ..base.clone()
            },
            Capabilities {
                keep_groups: true,
                ..base.clone()
            },
            Capabilities {
                ports: BTreeMap::from([(8080, 80)]),
                ..base.clone()
            },
        ] {
            assert!(wider.is_escalation_from(&base), "{wider:?}");
            // Moving back to tighter from wider is NOT an escalation.
            assert!(!base.is_escalation_from(&wider), "{wider:?}");
        }
    }

    #[test]
    fn security_patch_and_presets_preserve_ports_and_labels() {
        let mut cap = Capabilities::default();
        assert_eq!(cap.preset_label(), "isolated");
        cap.ports.insert(18080, 80);
        cap.apply_patch(&SecurityPatch {
            access: Some(Access::PrivateGui),
            selinux_confinement: Some(true),
            ..SecurityPatch::default()
        });
        assert!(cap.virtual_gui);
        assert!(cap.selinux_confinement);
        assert_eq!(cap.ports.get(&18080), Some(&80));
        assert_eq!(cap.preset_label(), "custom");

        cap.apply_patch(&SecurityPatch {
            access: Some(Access::Host),
            ..SecurityPatch::default()
        });
        assert_eq!(cap.network, NetworkMode::Host);
        assert!(cap.keep_groups && cap.gpu && cap.gui && cap.audio);
        assert_eq!(cap.preset_label(), "host");
    }

    #[test]
    fn task_edits_change_digest_and_removal_restores_legacy_digest() {
        let mut config: ProjectConfig =
            serde_yaml_ng::from_str("version: 1\nname: drone\nimage: ubuntu\n").unwrap();
        let legacy_bytes = serde_json::to_vec(&(
            &config.capabilities,
            &config.devices,
            &config.image,
            &config.workspace,
            &config.env,
            &config.setup,
        ))
        .unwrap();
        let legacy_digest = format!("{:x}", Sha256::digest(legacy_bytes));
        assert_eq!(config.digest().unwrap(), legacy_digest);

        for time in ["13:00", "14:00"] {
            let before = config.digest().unwrap();
            config.tasks.insert(
                "backup".into(),
                crate::tasks::Task::Daily {
                    at: time.into(),
                    timezone: "Europe/Istanbul".into(),
                    command: "./backup.sh".into(),
                },
            );
            assert_ne!(config.digest().unwrap(), before);
        }
        config.tasks.clear();
        assert_eq!(config.digest().unwrap(), legacy_digest);
    }

    #[test]
    fn rejects_missing_and_unknown_fields() {
        let missing: ProjectConfig = serde_yaml_ng::from_str("version: 1\nname: drone\n").unwrap();
        assert!(missing.validate().is_err());
        assert!(
            serde_yaml_ng::from_str::<ProjectConfig>(
                "version: 1\nname: drone\nimage: ubuntu\ncapabilities: {gup: true}\n"
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_invalid_inputs() {
        let mut config = crate::templates::configure("drone", None, None).unwrap();
        assert!(
            validate_name("").is_err()
                && validate_name("-bad").is_err()
                && validate_name("Drone").is_err()
        );
        assert!(validate_name(&"a".repeat(49)).is_err());
        for path in [
            "/",
            "/home",
            "/home/anyone",
            "/root",
            "/root/.config",
            "/opt",
            "/opt/ros",
            "/opt/ros/jazzy",
            "/var",
            "/var/lib/dpkg",
            "/var/cache/pacman",
            "/var/run",
            "/var/run/projecthub-state",
            "/other/../home",
            "relative",
        ] {
            config.workspace.container_path = path.into();
            assert!(config.validate().is_err(), "{path}");
        }
        for path in [
            "/rooted",
            "/opt/projects",
            "/opt/ros-project",
            "/var/workspace",
        ] {
            config.workspace.container_path = path.into();
            assert!(config.validate().is_ok(), "{path}");
        }
        config.workspace = Workspace::default();
        config.version = 2;
        assert!(config.validate().is_err());
        config.version = 1;
        config.image = Some("ubuntu bad".into());
        assert!(config.validate().is_err());
    }

    #[test]
    fn validates_build_source_and_service_storage() {
        let schema = "version: 1\nname: test\nbuild: {context: ., containerfile: Containerfile}\nservices: {redis: {image: redis, data_volume: true, data_path: /data}}\n";
        let config: ProjectConfig = serde_yaml_ng::from_str(schema).unwrap();
        config.validate().unwrap();
        for invalid_yaml in [
            format!("{schema}image: ubuntu\n"),
            schema.replace(
                "containerfile: Containerfile",
                "containerfile: ../Containerfile",
            ),
            schema.replace("data_path: /data", "data_path: /proc"),
        ] {
            assert!(
                serde_yaml_ng::from_str::<ProjectConfig>(&invalid_yaml)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
    }

    #[test]
    fn rejects_invalid_and_reserved_env_keys() {
        let mut config = crate::templates::configure("drone", None, None).unwrap();
        for bad_key in [
            "",
            "1BAD",
            "FOO-BAR",
            "FOO=BAR",
            "FOO BAR",
            "FOO.BAR",
            "HOME",
            "USER",
            "LOGNAME",
            "PHUB_PROJECT",
        ] {
            config.env.clear();
            config.env.insert(bad_key.into(), "value".into());
            let err = config.validate().unwrap_err().to_string();
            assert!(
                err.contains("Invalid or reserved environment key"),
                "unexpected error for {bad_key:?}: {err}"
            );
        }

        config.env.clear();
        config.env.insert("OK".into(), "bad\0val".into());
        assert!(config.validate().is_err());

        config.env.clear();
        config.env.insert("_OK".into(), "1".into());
        config.env.insert("ROS_DOMAIN_ID".into(), "42".into());
        config.validate().unwrap();
    }

    #[test]
    fn rejects_non_normalized_or_traversal_device_paths() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};

        let mut config = crate::templates::configure("drone", None, None).unwrap();
        for bad_path in [
            PathBuf::from(""),
            PathBuf::from("dev/ttyUSB0"),
            PathBuf::from("/"),
            PathBuf::from("/dev/."),
            PathBuf::from("/dev/.."),
            PathBuf::from("/dev/./ttyUSB0"),
            PathBuf::from("/dev/../etc/passwd"),
            PathBuf::from("/dev//ttyUSB0"),
            PathBuf::from("/dev/ttyUSB0/"),
            PathBuf::from("/dev/tty:0"),
            PathBuf::from("/dev/tty\0"),
            PathBuf::from(OsString::from_vec(b"/dev/\xff".to_vec())),
        ] {
            config.devices = vec![bad_path.clone().into()];
            assert!(
                config.validate().is_err(),
                "expected device path to be rejected: {:?}",
                bad_path
            );
        }

        config.devices = vec![
            DeviceConfig::from("/dev/ttyUSB0"),
            DeviceConfig::Detailed {
                path: PathBuf::from("/dev/serial/by-id/usb-test"),
                optional: true,
            },
        ];
        config.validate().unwrap();

        let loaded: ProjectConfig = serde_yaml_ng::from_str(
            "version: 1\nname: drone\nimage: ubuntu\ndevices:\n  - /dev/video0\n  - {path: /dev/ttyUSB0, optional: true}\n",
        )
        .unwrap();
        loaded.validate().unwrap();
        assert!(!loaded.devices[0].is_optional());
        assert!(loaded.devices[1].is_optional());
        assert_eq!(loaded.devices[1].path(), Path::new("/dev/ttyUSB0"));
    }

    #[test]
    fn write_new_sets_0644_permissions_and_refuses_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::templates::configure("drone", None, None).unwrap();
        config.write_new(dir.path()).unwrap();

        let path = dir.path().join(CONFIG_FILE);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        let original = fs::read_to_string(&path).unwrap();

        let other = crate::templates::configure("other", None, None).unwrap();
        assert!(other.write_new(dir.path()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn digest_includes_template_while_preserving_none_legacy_digest() {
        let mut config: ProjectConfig =
            serde_yaml_ng::from_str("version: 1\nname: drone\nimage: ubuntu\n").unwrap();
        let legacy_bytes = serde_json::to_vec(&(
            &config.capabilities,
            &config.devices,
            &config.image,
            &config.workspace,
            &config.env,
            &config.setup,
        ))
        .unwrap();
        let legacy_digest = format!("{:x}", Sha256::digest(legacy_bytes));
        assert_eq!(config.digest().unwrap(), legacy_digest);

        config.template = Some("ubuntu".into());
        let ubuntu_digest = config.digest().unwrap();
        assert_ne!(ubuntu_digest, legacy_digest);

        config.template = Some("python".into());
        let python_digest = config.digest().unwrap();
        assert_ne!(python_digest, ubuntu_digest);
        assert_ne!(python_digest, legacy_digest);

        config.template = Some("ubuntu".into());
        config.tasks.insert(
            "check".into(),
            crate::tasks::Task::Start {
                command: "true".into(),
            },
        );
        let with_task_digest = config.digest().unwrap();
        assert_ne!(with_task_digest, ubuntu_digest);

        config.tasks.clear();
        assert_eq!(config.digest().unwrap(), ubuntu_digest);

        config.template = None;
        assert_eq!(config.digest().unwrap(), legacy_digest);
    }
}
