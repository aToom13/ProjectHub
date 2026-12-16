//! Shared data types for ProjectHub project lifecycle and inspection.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    RuntimeActivity,
    activity::PortMapping,
    config::{Access, Capabilities},
    error::{CoreError, invalid},
    podman_spec::VIRTUAL_GUI_DIR,
};

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Meta {
    pub(super) digest: String,
    pub(super) setup_completed: bool,
    #[serde(default)]
    pub(super) setup_next: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) provision_completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) build_hash: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pod: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) alternate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_gate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_stop_timeout: Option<u16>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ApplyRecovery {
    pub(super) previous: Meta,
    pub(super) running: Vec<String>,
    #[serde(default)]
    pub(super) runtime_stopped: bool,
}

#[derive(Default)]
pub(super) struct PreparedImage {
    pub(super) build_hash: Option<String>,
    pub(super) catalog_image: Option<String>,
}

/// Summary of one project for CLI tables and JSON.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ProjectSummary {
    /// Registration identity used by interactive callers to reject stale selections.
    #[serde(skip)]
    pub id: String,
    /// Registered project name.
    pub name: String,
    /// Registered template.
    pub template: Option<String>,
    /// Desired image if the workspace configuration is available.
    pub image: Option<String>,
    /// Why the desired image could not be read, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// Podman state or `not-created`.
    pub state: String,
    /// Whether first-start provisioning or setup still needs to finish.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub setup_pending: bool,
    /// Configured sidecars and their current Podman states.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, String>,
    /// Live listeners and task state, when requested for this project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<RuntimeActivity>,
    /// Allocated space for the isolated home if readable.
    pub home_bytes: Option<u64>,
}

/// Detailed status for one project.
#[derive(Debug, Serialize)]
pub struct ProjectStatus {
    /// Podman state or `not-created`.
    pub state: String,
    /// Whether first-start provisioning or setup still needs to finish.
    pub setup_pending: bool,
    /// Configured OCI image.
    pub image: String,
    /// Podman container ID, if created.
    pub container_id: Option<String>,
    /// Actual Podman name of the active runtime slot.
    pub container_name: String,
    /// GPU connections currently configured in Podman.
    pub gpu: Vec<String>,
    /// GUI connections currently configured in Podman.
    pub gui: Vec<String>,
    /// Audio connections currently configured in Podman.
    pub audio: Vec<String>,
    /// Additional devices currently configured in Podman.
    pub devices: Vec<String>,
    /// Whether the YAML differs from the applied configuration.
    pub drift: bool,
}

/// Options shared by project creation and registration.
#[derive(Debug, Default)]
pub struct RegisterOptions<'a> {
    /// Optional built-in template.
    pub template: Option<&'a str>,
    /// Optional image override.
    pub image: Option<&'a str>,
    /// Whether to create and start the container immediately.
    pub start: bool,
    /// Optionally override the template's network and desktop access on creation.
    pub access: Option<Access>,
    /// Optional fine-grained capabilities applied over the template/access preset.
    pub capabilities: Option<Capabilities>,
    /// Explicitly refresh stored workspace filesystem identity for an already-registered project.
    pub refresh_identity: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct ListContainer {
    #[serde(default)]
    pub(super) id: String,
    pub(super) names: Vec<String>,
    pub(super) state: String,
    pub(super) ports: Option<Vec<PortMapping>>,
    #[serde(default)]
    pub(super) labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Container {
    pub(super) id: String,
    pub(super) image: Option<String>,
    pub(super) state: ContainerState,
    pub(super) config: ContainerConfig,
    #[serde(default)]
    pub(super) mounts: Vec<Mount>,
}

impl Container {
    pub(super) fn require_virtual_gui(&self) -> Result<(), CoreError> {
        if self
            .mounts
            .iter()
            .any(|mount| mount.destination == VIRTUAL_GUI_DIR)
        {
            Ok(())
        } else {
            Err(invalid(
                "Enable capabilities.virtual_gui and run phub apply",
            ))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct ContainerState {
    pub(super) status: String,
    pub(super) exit_code: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct ContainerConfig {
    pub(super) labels: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) create_command: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct Mount {
    pub(super) destination: String,
}
