//! Embedded self-update and uninstall maintenance actions.

use std::{os::unix::process::ExitStatusExt, process};

use anyhow::{Context, Result, bail};

const SETUP: &str = include_str!("../../../../setup.sh");

pub(super) fn maintenance(standalone_mcp: bool, action: &str, yes: bool) -> Result<i32> {
    if standalone_mcp {
        bail!(
            "phub-mcp cannot run {action}; update or uninstall ProjectHub using phub {action} or the installer script."
        );
    }
    let mut command = process::Command::new("bash");
    // Execute the compiled-in setup.sh directly without downloading remote scripts;
    // release binary downloads remain SHA-256 verified inside setup.sh.
    command.args(["-c", SETUP, "phub setup", action]);
    if yes {
        command.arg("--yes");
    }
    let status = command.status().context("Run ProjectHub setup with Bash")?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
}
