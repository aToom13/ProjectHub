//! Injectable subprocess execution for Podman and diagnostic probes.

use std::{
    os::unix::process::ExitStatusExt,
    process::{Command, ExitStatus, Stdio},
};

use crate::error::CoreError;

/// A subprocess result with captured output.
#[derive(Debug)]
pub struct CommandOutput {
    /// Exit status, or 128 plus the terminating signal.
    pub exit_code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

/// Execute host commands using captured or inherited streams.
pub trait CommandRunner: Send + Sync {
    /// Run without stdin and capture the output.
    fn run_capture(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError>;

    /// Run with the caller's stdin, stdout and stderr.
    fn run_streaming(&self, program: &str, args: &[String]) -> Result<i32, CoreError>;
}

/// Execute commands using the operating system.
#[derive(Debug, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run_capture(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
        let output = host_command(program)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|source| CoreError::Execute {
                program: program.into(),
                source,
            })?;
        Ok(CommandOutput {
            exit_code: exit_code(output.status),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn run_streaming(&self, program: &str, args: &[String]) -> Result<i32, CoreError> {
        host_command(program)
            .args(args)
            .status()
            .map(exit_code)
            .map_err(|source| CoreError::Execute {
                program: program.into(),
                source,
            })
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}

impl CommandOutput {
    pub(crate) fn checked(self, operation: &'static str) -> Result<Self, CoreError> {
        if self.exit_code == 0 {
            return Ok(self);
        }
        let detail = if self.stderr.trim().is_empty() {
            self.stdout.trim()
        } else {
            self.stderr.trim()
        };
        Err(CoreError::Command {
            operation,
            code: self.exit_code,
            detail: if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            },
        })
    }
}

fn host_command(program: &str) -> Command {
    let mut command = Command::new(program);
    if program == "podman" {
        command.arg("--remote=false");
    }
    command
}
