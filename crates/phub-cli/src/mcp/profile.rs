//! Tool-profile filtering to keep MCP context overhead minimal per workflow.

use std::{collections::BTreeSet, env};

use anyhow::{Result, bail, ensure};
use clap::ValueEnum;
use rmcp::handler::server::router::tool::ToolRouter;

const PROFILE_ENV: &str = "PROJECTHUB_MCP_PROFILE";

/// Predefined MCP tool bundles controlling which tools are exposed to a client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum McpProfile {
    /// Expose every ProjectHub tool (56 tools).
    #[default]
    All,
    /// Lifecycle, inspection, command execution, config and security management (12 tools).
    Core,
    /// Core tools plus external config import and interactive shell sessions (19 tools).
    Agent,
    /// Agent tools plus port forwarding, runtime activity, apps and background tasks (29 tools).
    Web,
    /// Agent tools plus private X11/Wayland GUI inspection/control and app launching (35 tools).
    Gui,
    /// Agent tools plus USB/serial/video device discovery/attachment and GUI/port tools (29 tools).
    Robotics,
}

const CORE_TOOLS: &[&str] = &[
    "list_projects",
    "project_status",
    "doctor",
    "create_project",
    "register_project",
    "start_project",
    "stop_project",
    "apply_project",
    "run_command",
    "get_project_config",
    "get_project_security",
    "update_project_security",
];

const AGENT_EXTRA_TOOLS: &[&str] = &[
    "import_external_config",
    "open_shell_session",
    "list_shell_sessions",
    "read_shell_session",
    "send_shell_input",
    "resize_shell_session",
    "close_shell_session",
];

const WEB_EXTRA_TOOLS: &[&str] = &[
    "update_project_config",
    "open_http_port",
    "runtime_activity",
    "list_apps",
    "launch_app",
    "app_logs",
    "stop_app",
    "list_tasks",
    "set_task",
    "remove_task",
];

const GUI_EXTRA_TOOLS: &[&str] = &[
    "gui_enable",
    "gui_start",
    "gui_stop",
    "gui_view",
    "gui_list_windows",
    "gui_screenshot",
    "gui_click",
    "gui_type",
    "gui_press_key",
    "gui_focus_window",
    "export_app",
    "unexport_app",
    "list_apps",
    "launch_app",
    "app_logs",
    "stop_app",
];

const ROBOTICS_EXTRA_TOOLS: &[&str] = &[
    "scan_devices",
    "attach_device",
    "detach_device",
    "gui_enable",
    "gui_start",
    "gui_stop",
    "gui_view",
    "gui_screenshot",
    "open_http_port",
    "runtime_activity",
];

impl McpProfile {
    pub(super) fn allowed_tools(self) -> Option<BTreeSet<&'static str>> {
        let mut set = BTreeSet::new();
        match self {
            Self::All => return None,
            Self::Core => {
                set.extend(CORE_TOOLS.iter().copied());
            }
            Self::Agent => {
                set.extend(CORE_TOOLS.iter().copied());
                set.extend(AGENT_EXTRA_TOOLS.iter().copied());
            }
            Self::Web => {
                set.extend(CORE_TOOLS.iter().copied());
                set.extend(AGENT_EXTRA_TOOLS.iter().copied());
                set.extend(WEB_EXTRA_TOOLS.iter().copied());
            }
            Self::Gui => {
                set.extend(CORE_TOOLS.iter().copied());
                set.extend(AGENT_EXTRA_TOOLS.iter().copied());
                set.extend(GUI_EXTRA_TOOLS.iter().copied());
            }
            Self::Robotics => {
                set.extend(CORE_TOOLS.iter().copied());
                set.extend(AGENT_EXTRA_TOOLS.iter().copied());
                set.extend(ROBOTICS_EXTRA_TOOLS.iter().copied());
            }
        }
        Some(set)
    }
}

pub(super) fn resolve_profile(cli_profile: Option<McpProfile>) -> Result<McpProfile> {
    if let Some(profile) = cli_profile {
        return Ok(profile);
    }
    match env::var(PROFILE_ENV) {
        Ok(raw) if !raw.trim().is_empty() => {
            <McpProfile as ValueEnum>::from_str(raw.trim(), true).map_err(|_| {
                anyhow::anyhow!(
                    "Invalid {PROFILE_ENV} value {:?}; expected one of: all, core, agent, web, gui, robotics",
                    raw.trim()
                )
            })
        }
        _ => Ok(McpProfile::All),
    }
}

pub(super) fn filter_router<S: Send + Sync + 'static>(
    router: &mut ToolRouter<S>,
    profile: Option<McpProfile>,
    explicit_tools: Option<Vec<String>>,
) -> Result<()> {
    let available: Vec<String> = router
        .list_all()
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();

    if let Some(tools) = explicit_tools {
        let mut keep = BTreeSet::new();
        for name in tools {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                bail!("--tools cannot contain empty tool names");
            }
            if !router.has_route(trimmed) {
                bail!("Unknown MCP tool '{trimmed}'");
            }
            keep.insert(trimmed.to_owned());
        }
        ensure!(!keep.is_empty(), "--tools requires at least one tool name");
        for name in available {
            if !keep.contains(&name) {
                router.remove_route(&name);
            }
        }
        return Ok(());
    }

    let effective_profile = resolve_profile(profile)?;
    let Some(keep) = effective_profile.allowed_tools() else {
        return Ok(());
    };
    for name in available {
        if !keep.contains(name.as_str()) {
            router.remove_route(&name);
        }
    }
    Ok(())
}
