//! Local preferences for host terminal windows and guest shells.

use std::{fs, io, path::PathBuf};

use serde::{Deserialize, Serialize};

use super::Hub;
use crate::{
    error::{CoreError, io_error},
    registry::{ProjectEntry, read_json, write_json},
    runner::CommandRunner,
};

/// Where to display new project shells opened from the dashboard.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Emulator {
    /// Show the shell in the current terminal.
    #[default]
    Integrated,
    /// Open a Foot window on Wayland.
    Foot,
    /// Open a Kitty window.
    Kitty,
}

/// Shell to run inside the project environment.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Shell {
    /// Use Bash if the image includes it, otherwise POSIX sh.
    #[default]
    Auto,
    /// GNU Bash.
    Bash,
    /// Fish.
    Fish,
    /// The image's /bin/sh.
    Sh,
}

impl Shell {
    pub(super) const fn command(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bash => "bash",
            Self::Fish => "fish",
            Self::Sh => "sh",
        }
    }
}

/// Terminal preferences stored for a local project.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalPreferences {
    /// Host terminal window for new dashboard sessions.
    pub emulator: Emulator,
    /// Interactive shell in the container.
    pub shell: Shell,
}

impl<R: CommandRunner> Hub<R> {
    /// Read local terminal preferences, using defaults for existing projects.
    pub fn terminal_preferences(
        &self,
        entry: &ProjectEntry,
    ) -> Result<TerminalPreferences, CoreError> {
        self.check_registered(entry)?;
        self.read_terminal_preferences(entry)
    }

    /// Change the selected local preferences while preserving unspecified values.
    pub fn set_terminal_preferences(
        &self,
        entry: &ProjectEntry,
        emulator: Option<Emulator>,
        shell: Option<Shell>,
    ) -> Result<TerminalPreferences, CoreError> {
        let _lock = self.lock_project(entry)?;
        let mut preferences = self.read_terminal_preferences(entry)?;
        if let Some(emulator) = emulator {
            preferences.emulator = emulator;
        }
        if let Some(shell) = shell {
            preferences.shell = shell;
        }
        write_json(&self.terminal_path(entry), &preferences)?;
        Ok(preferences)
    }

    pub(super) fn read_terminal_preferences(
        &self,
        entry: &ProjectEntry,
    ) -> Result<TerminalPreferences, CoreError> {
        Ok(read_json(&self.terminal_path(entry))?.unwrap_or_default())
    }

    pub(super) fn delete_terminal_preferences(
        &self,
        entry: &ProjectEntry,
    ) -> Result<(), CoreError> {
        let path = self.terminal_path(entry);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(io_error("Remove terminal preferences", &path, err)),
        }
    }

    fn terminal_path(&self, entry: &ProjectEntry) -> PathBuf {
        self.data.join(format!("terminal-{}.json", entry.id))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::{lifecycle::RegisterOptions, runner::SystemRunner};

    #[test]
    fn terminal_preferences_preserve_unspecified_settings() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let hub = Hub::with_runner(SystemRunner, temp.path(), &data).unwrap();
        let entry = hub
            .create(
                "dev",
                &temp.path().join("dev"),
                &RegisterOptions::default(),
                |_| {},
            )
            .unwrap();
        assert_eq!(
            hub.terminal_preferences(&entry).unwrap(),
            TerminalPreferences::default()
        );
        hub.set_terminal_preferences(&entry, Some(Emulator::Foot), None)
            .unwrap();
        hub.set_terminal_preferences(&entry, None, Some(Shell::Fish))
            .unwrap();
        let reopened = Hub::with_runner(SystemRunner, temp.path(), &data).unwrap();
        assert_eq!(
            reopened.terminal_preferences(&entry).unwrap(),
            TerminalPreferences {
                emulator: Emulator::Foot,
                shell: Shell::Fish,
            }
        );
        let metadata = fs::metadata(hub.terminal_path(&entry)).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        reopened.delete_terminal_preferences(&entry).unwrap();
        assert_eq!(
            hub.terminal_preferences(&entry).unwrap(),
            TerminalPreferences::default()
        );
    }
}
