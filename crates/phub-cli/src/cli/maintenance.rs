//! Embedded self-update and uninstall maintenance actions.

use std::{
    env, fs,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process,
};

use anyhow::{Context, Result, bail};

const SETUP: &str = include_str!("../../../../setup.sh");

fn is_system_managed_binary(exe: &Path, home: Option<&Path>) -> bool {
    let resolved = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    if let Some(home) = home
        && resolved.starts_with(home.join(".local/lib/projecthub"))
    {
        return false;
    }
    ["/usr/bin", "/usr/sbin", "/usr/local/bin", "/opt"]
        .iter()
        .any(|prefix| resolved.starts_with(prefix))
}

pub(super) fn maintenance(standalone_mcp: bool, action: &str, yes: bool) -> Result<i32> {
    if standalone_mcp {
        bail!(
            "phub-mcp cannot run {action}; update or uninstall ProjectHub using phub {action} or the installer script."
        );
    }
    let home = env::var_os("HOME").map(PathBuf::from);
    if let Ok(exe) = env::current_exe()
        && is_system_managed_binary(&exe, home.as_deref())
    {
        bail!(
            "ProjectHub at {} is managed by your system package manager; use apt, dnf, pacman, or zypper instead of phub {action}.",
            exe.display()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_system_package_managed_locations() {
        let home = Path::new("/home/alice");
        assert!(is_system_managed_binary(
            Path::new("/usr/bin/phub"),
            Some(home)
        ));
        assert!(is_system_managed_binary(
            Path::new("/usr/local/bin/phub"),
            Some(home)
        ));
        assert!(!is_system_managed_binary(
            Path::new("/home/alice/.local/lib/projecthub/phub"),
            Some(home)
        ));
    }
}
