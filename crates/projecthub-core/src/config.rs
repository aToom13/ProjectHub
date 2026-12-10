//! Project configuration stored in `projecthub.yaml`.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, invalid, io_error};

/// Name of the workspace configuration file.
pub const CONFIG_FILE: &str = "projecthub.yaml";

/// Declarative environment configuration.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    /// Configuration schema version.
    pub version: u32,
    /// Local project name.
    pub name: String,
    /// Template identifier used at registration.
    pub template: Option<String>,
    /// OCI image reference.
    pub image: String,
    /// Workspace mount settings.
    #[serde(default)]
    pub workspace: Workspace,
    /// Host integration settings.
    #[serde(default)]
    pub capabilities: Capabilities,
    /// Additional host devices.
    #[serde(default)]
    pub devices: Vec<PathBuf>,
    /// Additional container environment variables.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Commands run in order on first startup.
    #[serde(default)]
    pub setup: Vec<String>,
}

/// Workspace mount options.
#[derive(Debug, Deserialize, Serialize)]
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

/// Optional host integrations.
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capabilities {
    /// Pass through graphics devices.
    pub gpu: bool,
    /// Connect X11 and Wayland.
    pub gui: bool,
    /// Connect PipeWire and PulseAudio.
    pub audio: bool,
    /// Select the container network namespace.
    pub network: NetworkMode,
    /// Select the container IPC namespace.
    pub ipc: IpcMode,
}

/// Network namespace selection.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    /// Share the host network namespace.
    #[default]
    Host,
    /// Use Podman's isolated rootless network.
    Isolated,
}

/// IPC namespace selection.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum IpcMode {
    /// Share the host IPC namespace.
    #[default]
    Host,
    /// Provision a separate IPC namespace.
    Private,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            gpu: true,
            gui: true,
            audio: true,
            network: NetworkMode::Host,
            ipc: IpcMode::Host,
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
            .and_then(|()| file.as_file().sync_all())
            .map_err(|err| io_error("Write", &path, err))?;
        file.persist_noclobber(&path)
            .map_err(|err| io_error("Install configuration at", &path, err.error))?;
        Ok(())
    }

    /// Check the schema version, names, paths and reserved environment keys.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.version != 1 {
            return Err(invalid(format!(
                "Unsupported projecthub.yaml version {} (expected 1)",
                self.version
            )));
        }
        validate_name(&self.name)?;
        if self.image.is_empty()
            || self.image.starts_with('-')
            || self
                .image
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(invalid(
                "image must be a nonempty OCI image reference without whitespace",
            ));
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
                "/tmp/.X11-unix",
            ]
            .iter()
            .any(|reserved| target.starts_with(reserved) || Path::new(reserved).starts_with(target))
        {
            return Err(invalid(
                "workspace.container_path must be an absolute, normalized path outside system mounts",
            ));
        }
        for device in &self.devices {
            if !device.is_absolute() || device.to_str().is_none_or(|p| p.contains([':', '\0'])) {
                return Err(invalid(format!(
                    "Invalid device path: {}",
                    device.display()
                )));
            }
        }
        for (key, value) in &self.env {
            if key.is_empty()
                || key.contains(['=', '\0'])
                || value.contains('\0')
                || matches!(key.as_str(), "HOME" | "USER" | "PHUB_PROJECT")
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
        let bytes = serde_json::to_vec(&(
            &self.capabilities,
            &self.devices,
            &self.image,
            &self.workspace,
            &self.env,
            &self.setup,
        ))
        .map_err(|source| CoreError::Json {
            path: CONFIG_FILE.into(),
            source,
        })?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }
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
            "version: 1\nname: drone\nimage: ubuntu\ncapabilities: {gpu: false}\n",
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.workspace.container_path, Path::new("/workspace"));
        assert!(!config.capabilities.gpu);
        assert!(config.capabilities.gui && config.capabilities.audio);
        assert_eq!(config.capabilities.network, NetworkMode::Host);
        assert_eq!(config.capabilities.ipc, IpcMode::Host);
        assert!(config.env.is_empty() && config.setup.is_empty() && config.devices.is_empty());
    }

    #[test]
    fn rejects_missing_and_unknown_fields() {
        assert!(serde_yaml_ng::from_str::<ProjectConfig>("version: 1\nname: drone\n").is_err());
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
        for path in ["/", "/home", "/home/anyone", "/other/../home", "relative"] {
            config.workspace.container_path = path.into();
            assert!(config.validate().is_err(), "{path}");
        }
        config.workspace = Workspace::default();
        config.version = 2;
        assert!(config.validate().is_err());
        config.version = 1;
        config.image = "ubuntu bad".into();
        assert!(config.validate().is_err());
    }
}
