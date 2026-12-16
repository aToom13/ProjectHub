//! Injectable subprocess execution for Podman and diagnostic probes.

use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::process::ExitStatusExt,
    process::{Command, ExitStatus, Stdio},
    thread,
};

use crate::error::CoreError;

const PROGRESS_LINE_LIMIT: usize = 8192;
const CAPTURE_STDERR_LIMIT: usize = 8 * 1024 * 1024;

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

    /// Capture output with operating-system arguments.
    ///
    /// # Errors
    /// The default adapter rejects non-UTF-8 arguments. Implementations that support
    /// additional native bytes must override it, as `SystemRunner` does.
    fn run_capture_os(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, CoreError> {
        let args = args
            .iter()
            .map(|arg| {
                arg.to_str().map(str::to_owned).ok_or_else(|| {
                    crate::error::invalid(format!(
                        "{program} runner cannot pass non-UTF-8 arguments"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.run_capture(program, &args)
    }

    /// Capture output while supplying an open directory as file descriptor zero.
    fn run_capture_with_directory(
        &self,
        program: &str,
        args: &[String],
        directory: &File,
    ) -> Result<CommandOutput, CoreError> {
        self.run_capture_with_file(program, args, directory)
    }

    /// Capture output with an open file as stdin.
    fn run_capture_with_file(
        &self,
        program: &str,
        _args: &[String],
        _input: &File,
    ) -> Result<CommandOutput, CoreError> {
        Err(crate::error::invalid(format!(
            "{program} runner cannot pass a file descriptor"
        )))
    }

    /// Capture stdout and stderr and report stderr lines.
    ///
    /// The default adapter reports after capture finishes. `SystemRunner` reports
    /// while the subprocess is running.
    fn run_capture_reporting(
        &self,
        program: &str,
        args: &[String],
        input: Option<&File>,
        report: &dyn Fn(&str),
    ) -> Result<CommandOutput, CoreError> {
        let output = match input {
            Some(input) => self.run_capture_with_file(program, args, input),
            None => self.run_capture(program, args),
        }?;
        output.stderr.lines().for_each(report);
        Ok(output)
    }

    /// Run with the caller's stdin, stdout and stderr.
    fn run_streaming(&self, program: &str, args: &[String]) -> Result<i32, CoreError>;

    /// Run unattended and forward progress to the caller's stderr.
    fn run_progress(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
        self.run_capture(program, args)
    }
}

/// Execute commands using the operating system.
#[derive(Debug, Default)]
pub struct SystemRunner;

impl SystemRunner {
    /// Report merged progress lines as they arrive and retain a short diagnostic tail.
    pub fn run_progress_reporting(
        &self,
        program: &str,
        args: &[String],
        report: &dyn Fn(&str),
    ) -> Result<CommandOutput, CoreError> {
        let execute = |source| CoreError::Execute {
            program: program.into(),
            source,
        };
        let (reader, writer) = io::pipe().map_err(execute)?;
        let mut child = host_command(program, args)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(writer.try_clone().map_err(execute)?))
            .stderr(Stdio::from(writer))
            .spawn()
            .map_err(execute)?;
        let mut tail = VecDeque::new();
        let received = {
            let mut reader = BufReader::new(reader);
            let mut buffer = Vec::new();
            let mut carry = Vec::new();
            loop {
                buffer.clear();
                buffer.extend_from_slice(&carry);
                carry.clear();
                let limit = PROGRESS_LINE_LIMIT.saturating_sub(buffer.len()).max(1);
                match (&mut reader)
                    .take(limit as u64)
                    .read_until(b'\n', &mut buffer)
                {
                    Ok(0) => {
                        if !buffer.is_empty() {
                            let text = String::from_utf8_lossy(&buffer);
                            let line = text.trim_end_matches(['\r', '\n']);
                            report(line);
                            push_tail(&mut tail, line);
                        }
                        break Ok(());
                    }
                    Ok(_) => {
                        let valid_len = utf8_complete_prefix(&buffer);
                        if !buffer.ends_with(b"\n") && valid_len < buffer.len() {
                            carry.extend_from_slice(&buffer[valid_len..]);
                            buffer.truncate(valid_len);
                        }
                        let text = String::from_utf8_lossy(&buffer);
                        let line = text.trim_end_matches(['\r', '\n']);
                        report(line);
                        push_tail(&mut tail, line);
                    }
                    Err(err) => break Err(err),
                }
            }
        };
        let status = child.wait().map_err(execute)?;
        received.map_err(execute)?;
        Ok(CommandOutput {
            exit_code: exit_code(status),
            stdout: String::new(),
            stderr: if status.success() {
                String::new()
            } else {
                tail.make_contiguous().join("\n")
            },
        })
    }
}

fn push_tail(tail: &mut VecDeque<String>, line: &str) {
    if !apt_progress_line(line) && !line.is_empty() {
        if tail.len() == 24 {
            tail.pop_front();
        }
        tail.push_back(line.chars().take(1024).collect::<String>());
    }
}

fn utf8_complete_prefix(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(err) if err.error_len().is_none() => err.valid_up_to(),
        Err(_) => bytes.len(),
    }
}

fn apt_progress_line(line: &str) -> bool {
    line.starts_with("dlstatus:") || line.starts_with("pmstatus:")
}

impl CommandRunner for SystemRunner {
    fn run_capture(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
        capture(program, args, Stdio::null())
    }

    fn run_capture_os(&self, program: &str, args: &[OsString]) -> Result<CommandOutput, CoreError> {
        capture(program, args, Stdio::null())
    }

    fn run_capture_with_file(
        &self,
        program: &str,
        args: &[String],
        input: &File,
    ) -> Result<CommandOutput, CoreError> {
        let stdin = input.try_clone().map_err(|source| CoreError::Execute {
            program: program.into(),
            source,
        })?;
        capture(program, args, Stdio::from(stdin))
    }

    fn run_capture_reporting(
        &self,
        program: &str,
        args: &[String],
        input: Option<&File>,
        report: &dyn Fn(&str),
    ) -> Result<CommandOutput, CoreError> {
        let execute = |source| CoreError::Execute {
            program: program.into(),
            source,
        };
        let stdin = match input {
            Some(input) => Stdio::from(input.try_clone().map_err(execute)?),
            None => Stdio::null(),
        };
        let mut child = host_command(program, args)
            .args(args)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(execute)?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| execute(io::Error::other("Missing command stderr pipe")))?;
        let (output, stderr) = thread::scope(|scope| {
            let wait = scope.spawn(move || child.wait_with_output());
            let received = collect_progress(BufReader::new(stderr), report);
            let output = wait
                .join()
                .map_err(|_| io::Error::other("Wait for command panicked"))
                .and_then(|output| output);
            (output, received)
        });
        let output = output.map_err(execute)?;
        Ok(CommandOutput {
            exit_code: exit_code(output.status),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr.map_err(execute)?).into_owned(),
        })
    }

    fn run_streaming(&self, program: &str, args: &[String]) -> Result<i32, CoreError> {
        host_command(program, args)
            .args(args)
            .status()
            .map(exit_code)
            .map_err(|source| CoreError::Execute {
                program: program.into(),
                source,
            })
    }

    fn run_progress(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
        self.run_progress_reporting(program, args, &|line| {
            if !apt_progress_line(line) {
                let _ = writeln!(io::stderr().lock(), "{line}");
            }
        })
    }
}

fn collect_progress(mut reader: impl BufRead, report: &dyn Fn(&str)) -> io::Result<Vec<u8>> {
    let mut stderr = Vec::new();
    let mut line = Vec::new();
    let mut truncated = false;
    loop {
        line.clear();
        let read = (&mut reader)
            .take(PROGRESS_LINE_LIMIT as u64)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(stderr);
        }
        report(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']));
        if !truncated {
            let remaining = CAPTURE_STDERR_LIMIT.saturating_sub(stderr.len());
            if line.len() <= remaining {
                stderr.extend_from_slice(&line);
            } else {
                let prefix = utf8_complete_prefix(&line[..remaining]);
                stderr.extend_from_slice(&line[..prefix]);
                stderr.extend_from_slice(b"\n... [stderr truncated]\n");
                truncated = true;
            }
        }
    }
}

fn capture(
    program: &str,
    args: &[impl AsRef<OsStr>],
    stdin: Stdio,
) -> Result<CommandOutput, CoreError> {
    let output = host_command(program, args)
        .args(args)
        .stdin(stdin)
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

fn host_command(program: &str, args: &[impl AsRef<OsStr>]) -> Command {
    let mut command = Command::new(program);
    if program == "podman" {
        command.arg("--remote=false");
        // runc ignores the annotation used by keep-groups.
        if args.first().is_some_and(|arg| arg.as_ref() == "create") {
            command.arg("--runtime=crun");
        }
    }
    command
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, Write};

    use super::*;

    #[test]
    fn capture_reads_a_file_from_stdin() {
        let mut input = tempfile::tempfile().unwrap();
        input.write_all(b"fixture payload\n").unwrap();
        input.rewind().unwrap();
        let output = SystemRunner
            .run_capture_with_file("cat", &[], &input)
            .unwrap();
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "fixture payload\n");
        assert!(output.stderr.is_empty());
    }

    #[test]
    fn reports_stderr_before_exit_and_keeps_stdout_private() {
        let dir = tempfile::tempdir().unwrap();
        let gate = dir.path().join("continue");
        let mut input = tempfile::tempfile().unwrap();
        input.write_all(b"fixture payload\n").unwrap();
        input.rewind().unwrap();
        let output = SystemRunner
            .run_capture_reporting(
                "sh",
                &[
                    "-c".into(),
                    "cat; printf 'Preparing\n' >&2; for n in 1 2 3 4 5; do
                         test ! -f \"$1\" || exit 0
                         sleep 1
                     done; exit 1"
                        .into(),
                    "sh".into(),
                    gate.to_str().unwrap().into(),
                ],
                Some(&input),
                &|line| {
                    assert_eq!(line, "Preparing");
                    File::create(&gate).unwrap();
                },
            )
            .unwrap();
        assert_eq!(output.exit_code, 0);
        assert_eq!(output.stdout, "fixture payload\n");
        assert_eq!(output.stderr, "Preparing\n");
    }

    #[test]
    fn utf8_complete_prefix_holds_incomplete_multibyte_tail() {
        let s = "helloğ";
        let bytes = s.as_bytes();
        // Cut 'ğ' (0xC4 0x9F) after first byte.
        let cut = &bytes[..bytes.len() - 1];
        assert_eq!(utf8_complete_prefix(cut), 5);
        assert_eq!(utf8_complete_prefix(bytes), bytes.len());
    }
}
