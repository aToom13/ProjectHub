//! Commands tied to a project runtime's lifecycle and clock.

use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    config::validate_name,
    error::{CoreError, invalid},
};

pub(crate) const STATE_DIR: &str = "/run/phub-tasks";
pub(crate) const TIME_ZONE_DIR: &str = "/run/phub-zoneinfo";
pub(crate) const SYSTEM_ZONEINFO: &str = "/usr/share/zoneinfo";

pub(crate) fn new_gate(config: &crate::config::ProjectConfig) -> Option<String> {
    (!config.tasks.is_empty()).then(|| format!("/etc/.phub-tasks-{}", uuid::Uuid::new_v4()))
}

/// A named command executed as the normal project user.
#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "trigger", rename_all = "lowercase", deny_unknown_fields)]
pub enum Task {
    /// Launch on each container start after first-start setup.
    Start {
        /// POSIX shell command.
        command: String,
    },
    /// Run repeatedly while the container is running.
    Every {
        /// Delay between executions, such as `15m` or `1h`.
        interval: String,
        /// POSIX shell command.
        command: String,
    },
    /// Run once per local day at the specified time.
    Daily {
        /// Time in 24-hour HH:MM format.
        at: String,
        /// IANA time zone, defaulting to UTC.
        #[serde(default = "utc")]
        timezone: String,
        /// POSIX shell command.
        command: String,
    },
    /// Run at the selected minute of each local hour.
    Hourly {
        /// Minute of the hour, from 0 through 59.
        #[serde(default)]
        minute: u8,
        /// IANA time zone, defaulting to UTC.
        #[serde(default = "utc")]
        timezone: String,
        /// POSIX shell command.
        command: String,
    },
    /// Run during graceful container shutdown.
    Stop {
        /// POSIX shell command.
        command: String,
        /// Maximum time to wait for this command.
        #[serde(default = "default_stop_timeout")]
        timeout_seconds: u16,
    },
}

fn utc() -> String {
    "UTC".into()
}

fn default_stop_timeout() -> u16 {
    15
}

pub(crate) fn interval_seconds(interval: &str) -> Option<u64> {
    let (amount, multiplier) = if let Some(value) = interval.strip_suffix('s') {
        (value, 1)
    } else if let Some(value) = interval.strip_suffix('m') {
        (value, 60)
    } else {
        (interval.strip_suffix('h')?, 3600)
    };
    let seconds = amount.parse::<u64>().ok()?.checked_mul(multiplier)?;
    (1..=604_800).contains(&seconds).then_some(seconds)
}

pub(crate) fn valid_clock(value: &str) -> bool {
    let Some((hour, minute)) = value.split_once(':') else {
        return false;
    };
    [hour, minute]
        .iter()
        .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
        && hour.parse::<u8>().is_ok_and(|value| value < 24)
        && minute.parse::<u8>().is_ok_and(|value| value < 60)
}

impl Task {
    /// The shell command attached to this trigger.
    pub fn command(&self) -> &str {
        match self {
            Self::Start { command }
            | Self::Every { command, .. }
            | Self::Daily { command, .. }
            | Self::Hourly { command, .. }
            | Self::Stop { command, .. } => command,
        }
    }

    /// A short description of when the command runs.
    pub fn schedule(&self) -> String {
        match self {
            Self::Start { .. } => "On start".into(),
            Self::Every { interval, .. } => format!("Every {interval}"),
            Self::Daily { at, timezone, .. } => format!("Daily {at} {timezone}"),
            Self::Hourly {
                minute, timezone, ..
            } => format!("Hourly at :{minute:02} {timezone}"),
            Self::Stop {
                timeout_seconds, ..
            } => format!("On stop ({timeout_seconds}s)"),
        }
    }

    pub(crate) fn timezone(&self) -> Option<&str> {
        match self {
            Self::Daily { timezone, .. } | Self::Hourly { timezone, .. } => Some(timezone),
            _ => None,
        }
    }

    pub(crate) fn guest_args(&self, name: &str) -> Result<[String; 6], CoreError> {
        let (trigger, schedule) = match self {
            Self::Start { .. } => ("start", String::new()),
            Self::Every { interval, .. } => (
                "every",
                interval_seconds(interval)
                    .ok_or_else(|| invalid("Task interval must use s, m or h, up to seven days"))?
                    .to_string(),
            ),
            Self::Daily { at, .. } => ("daily", at.clone()),
            Self::Hourly { minute, .. } => ("hourly", format!("{minute:02}")),
            Self::Stop {
                timeout_seconds, ..
            } => ("stop", timeout_seconds.to_string()),
        };
        let mut digest = Sha256::new();
        for field in [
            name,
            trigger,
            schedule.as_str(),
            self.timezone().unwrap_or(""),
            self.command(),
        ] {
            digest.update(field.as_bytes());
            digest.update([0]);
        }
        Ok([
            name.into(),
            trigger.into(),
            schedule,
            self.timezone().unwrap_or("").into(),
            self.command().into(),
            format!("{:x}", digest.finalize()),
        ])
    }
}

pub(crate) fn stop_timeout(tasks: &BTreeMap<String, Task>) -> Option<u16> {
    let total = tasks
        .values()
        .filter_map(|task| match task {
            Task::Stop {
                timeout_seconds, ..
            } => Some(timeout_seconds.saturating_add(2)),
            _ => None,
        })
        .fold(0u16, u16::saturating_add);
    (total > 0).then_some(total.saturating_add(3).max(10))
}

pub(crate) fn shutdown_script(tasks: &BTreeMap<String, Task>) -> String {
    use std::fmt::Write as _;

    let mut script = String::new();
    for (name, task) in tasks {
        if let Task::Stop {
            command,
            timeout_seconds,
        } = task
        {
            let name = shell_words::quote(name);
            let command = shell_words::quote(command);
            // The command is one literal argument to the task shell.
            let _ = writeln!(
                script,
                "printf 'ProjectHub shutdown task %s started\\n' {name} >&2\n\
                 timeout -k 1 {timeout_seconds} /bin/sh -c \"$1\" phub /bin/sh -c {command}\n\
                 printf 'ProjectHub shutdown task %s exited with %s\\n' {name} \"$?\" >&2"
            );
        }
    }
    script
}

pub(crate) fn validate(tasks: &BTreeMap<String, Task>) -> Result<(), CoreError> {
    for (name, task) in tasks {
        validate_name(name)?;
        if task.command().trim().is_empty() || task.command().contains('\0') {
            return Err(invalid(format!("Task {name} requires a shell command")));
        }
        match task {
            Task::Every { interval, .. } if interval_seconds(interval).is_none() => {
                return Err(invalid(format!(
                    "Task {name}: interval must use s, m or h, up to seven days"
                )));
            }
            Task::Daily { at, .. } if !valid_clock(at) => {
                return Err(invalid(format!("Task {name}: use a 24-hour HH:MM time")));
            }
            Task::Hourly { minute, .. } if *minute >= 60 => {
                return Err(invalid(format!(
                    "Task {name}: minute must be between 0 and 59"
                )));
            }
            Task::Stop {
                timeout_seconds, ..
            } if !(1..=300).contains(timeout_seconds) => {
                return Err(invalid(format!(
                    "Task {name}: timeout must be between 1 and 300 seconds"
                )));
            }
            _ => {}
        }
        if let Some(zone) = task.timezone()
            && (zone.is_empty()
                || zone.split('/').any(|part| {
                    part.is_empty()
                        || !part.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'-')
                        })
                }))
        {
            return Err(invalid(format!(
                "Task {name}: enter an IANA time zone such as Europe/Istanbul"
            )));
        }
    }
    if stop_timeout(tasks).is_some_and(|seconds| seconds > 600) {
        return Err(invalid("Total shutdown task timeout exceeds ten minutes"));
    }
    Ok(())
}

pub(crate) fn check_timezones(tasks: &BTreeMap<String, Task>) -> Result<(), CoreError> {
    for (name, task) in tasks {
        if let Some(zone) = task.timezone()
            && !Path::new(SYSTEM_ZONEINFO).join(zone).is_file()
        {
            return Err(invalid(format!(
                "Task {name}: time zone {zone} is unavailable in {SYSTEM_ZONEINFO}"
            )));
        }
    }
    Ok(())
}
