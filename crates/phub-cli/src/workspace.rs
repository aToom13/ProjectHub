//! Project-scoped tmux sessions shared by dashboard instances.

use std::{
    env,
    ffi::OsString,
    fs::OpenOptions,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use portable_pty::CommandBuilder;
use projecthub_core::registry::ProjectEntry;
use sha2::{Digest, Sha256};

use crate::{DASHBOARD_APP, DASHBOARD_SHELL};

pub(crate) struct Workspace {
    socket: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) name: String,
    pub(crate) project: String,
    pub(crate) app: Option<String>,
    pub(crate) failed: bool,
}

impl Workspace {
    pub(crate) fn open(data: &Path) -> Result<Option<Self>> {
        let digest = format!("{:x}", Sha256::digest(data.as_os_str().as_encoded_bytes()));
        let workspace = Self {
            socket: format!("phub-{}", &digest[..32]),
        };
        match workspace.command().arg("-V").output() {
            Ok(output) if output.status.success() => Ok(Some(workspace)),
            Ok(output) => bail!(
                "Check tmux: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).context("Check tmux"),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        command
            .args(["-L", &self.socket, "-f", "/dev/null"])
            .env_remove("TMUX")
            .env("TMUX_TMPDIR", "/tmp")
            .stdin(Stdio::null());
        command
    }

    fn run(&self, command: &mut Command) -> Result<String> {
        let output = command.output().context("Run tmux")?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            bail!("tmux: {}", error.trim());
        }
        String::from_utf8(output.stdout).context("Read tmux response")
    }

    pub(crate) fn list(&self) -> Result<Vec<Item>> {
        let output = self
            .command()
            .args(["list-sessions", "-F", "#{session_name} #{pane_dead}"])
            .output()
            .context("List workspace sessions")?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            if error.starts_with("no server running") || error.contains("No such file or directory")
            {
                return Ok(Vec::new());
            }
            bail!("List workspace sessions: {}", error.trim());
        }
        Ok(String::from_utf8(output.stdout)?
            .lines()
            .filter_map(Item::parse)
            .collect())
    }

    pub(crate) fn open_shell(
        &self,
        entry: &ProjectEntry,
        data: &Path,
        (columns, rows): (u16, u16),
    ) -> Result<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("Read clock")?;
        let name = format!(
            "s-{}-{:032x}-{}",
            entry.id,
            now.as_nanos(),
            std::process::id()
        );
        self.start(
            &name,
            data,
            &entry.workspace_path,
            &[DASHBOARD_SHELL, &entry.name, &entry.id],
            (columns, rows),
        )?;
        Ok(name)
    }

    pub(crate) fn open_app(&self, entry: &ProjectEntry, data: &Path, app: &str) -> Result<bool> {
        let lock = OpenOptions::new()
            .append(true)
            .create(true)
            .open(data.join("app-launch.lock"))
            .context("Open application launch lock")?;
        lock.lock().context("Lock application launch")?;
        let name = app_session(&entry.id, app);
        if let Some(item) = self.list()?.into_iter().find(|item| item.name == name) {
            if !item.failed {
                return Ok(false);
            }
            self.close(&name)?;
        }
        self.start(
            &name,
            data,
            &entry.workspace_path,
            &[DASHBOARD_APP, &entry.name, &entry.id, app],
            (100, 28),
        )?;
        Ok(true)
    }

    pub(crate) fn app_logs(&self, id: &str, app: &str) -> Result<String> {
        let name = app_session(id, app);
        let target = format!("={name}:0.0");
        let exit = self.run(self.command().args([
            "display-message",
            "-p",
            "-t",
            &target,
            "#{pane_dead_status}",
        ]))?;
        let mut log =
            self.run(
                self.command()
                    .args(["capture-pane", "-p", "-S", "-1000", "-t", &target]),
            )?;
        if !exit.trim().is_empty() {
            log.push_str(&format!("Exit status: {}\n", exit.trim()));
        }
        Ok(log)
    }

    pub(crate) fn stop_app(&self, id: &str, app: &str) -> Result<()> {
        self.close(&app_session(id, app))
    }

    pub(crate) fn shell_output(&self, session: &str) -> Result<String> {
        self.run(self.command().args([
            "capture-pane",
            "-p",
            "-S",
            "-200",
            "-t",
            &format!("={session}:0.0"),
        ]))
    }

    pub(crate) fn shell_input(
        &self,
        session: &str,
        text: Option<&str>,
        keys: &[String],
    ) -> Result<()> {
        let target = format!("={session}:0.0");
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
            let buffer = format!("phub-input-{}-{}", std::process::id(), now.as_nanos());
            let mut child = self
                .command()
                .args(["load-buffer", "-b", &buffer, "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;
            let written = child
                .stdin
                .take()
                .context("Open tmux input")?
                .write_all(text.as_bytes());
            let output = child.wait_with_output()?;
            written?;
            if !output.status.success() {
                bail!(
                    "Load tmux input: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            if let Err(error) = self.run(self.command().args([
                "paste-buffer",
                "-d",
                "-r",
                "-p",
                "-b",
                &buffer,
                "-t",
                &target,
            ])) {
                let _ = self.run(self.command().args(["delete-buffer", "-b", &buffer]));
                return Err(error);
            }
        }
        if !keys.is_empty() {
            self.run(
                self.command()
                    .args(["send-keys", "-t", &target, "--"])
                    .args(keys),
            )?;
        }
        Ok(())
    }

    pub(crate) fn resize_shell(&self, session: &str, columns: u16, rows: u16) -> Result<()> {
        self.run(self.command().args([
            "resize-window",
            "-t",
            &format!("={session}:0"),
            "-x",
            &columns.to_string(),
            "-y",
            &rows.to_string(),
        ]))?;
        Ok(())
    }

    fn start(
        &self,
        name: &str,
        data: &Path,
        cwd: &Path,
        args: &[&str],
        (columns, rows): (u16, u16),
    ) -> Result<()> {
        let mut command = self.command();
        command.args([
            "start-server",
            ";",
            "set-option",
            "-g",
            "status",
            "off",
            ";",
            "set-option",
            "-g",
            "prefix",
            "None",
            ";",
            "set-option",
            "-g",
            "allow-passthrough",
            "on",
            ";",
            "set-option",
            "-g",
            "remain-on-exit",
            "failed",
            ";",
            // The tmux exit banner scrolls the launcher error out of view.
            "set-option",
            "-g",
            "remain-on-exit-format",
            "",
            ";",
            "new-session",
            "-d",
            "-s",
            name,
        ]);
        command.args([
            "-x",
            &columns.max(1).to_string(),
            "-y",
            &rows.saturating_sub(1).max(1).to_string(),
        ]);
        command
            .arg("-c")
            .arg(cwd)
            .args(["-e", "PROJECTHUB_TMUX=1"])
            .arg("-e")
            .arg(assignment("PROJECTHUB_DATA_DIR", data.as_os_str()));
        for variable in [
            "DISPLAY",
            "XAUTHORITY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
            "PULSE_SERVER",
            "PATH",
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
        ] {
            command.arg("-e").arg(assignment(
                variable,
                &env::var_os(variable).unwrap_or_default(),
            ));
        }
        command
            .arg("--")
            .arg(env::current_exe().context("Find phub executable")?)
            .args(args);
        self.run(&mut command)?;
        Ok(())
    }

    pub(crate) fn attach(&self, name: &str) -> CommandBuilder {
        let mut command = CommandBuilder::new("tmux");
        command.args([
            "-L",
            &self.socket,
            "attach-session",
            "-t",
            &format!("={name}"),
        ]);
        command.env_remove("TMUX");
        command.env("TMUX_TMPDIR", "/tmp");
        command
    }

    pub(crate) fn close(&self, name: &str) -> Result<()> {
        let result = self.run(
            self.command()
                .args(["kill-session", "-t", &format!("={name}")]),
        );
        if let Err(error) = result
            && self.list()?.iter().any(|item| item.name == name)
        {
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn close_project(&self, id: &str) -> Result<()> {
        for item in self.list()?.into_iter().filter(|item| item.project == id) {
            self.close(&item.name)?;
        }
        Ok(())
    }
}

impl Item {
    fn parse(line: &str) -> Option<Self> {
        let (name, dead) = line.split_once(' ')?;
        let (kind, tail) = name.split_once('-')?;
        let (project, key) = tail.split_once('-')?;
        if project.len() != 8 || !project.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let app = match kind {
            "s" => None,
            "a" if key.len() % 2 == 0 => {
                let bytes = (0..key.len())
                    .step_by(2)
                    .map(|offset| u8::from_str_radix(key.get(offset..offset + 2)?, 16).ok())
                    .collect::<Option<Vec<_>>>()?;
                Some(String::from_utf8(bytes).ok()?)
            }
            _ => return None,
        };
        Some(Self {
            name: name.into(),
            project: project.into(),
            app,
            failed: dead == "1",
        })
    }
}

fn assignment(variable: &str, value: &std::ffi::OsStr) -> OsString {
    let mut assignment = OsString::from(format!("{variable}="));
    assignment.push(value);
    assignment
}

fn app_session(id: &str, app: &str) -> String {
    let app = app
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("a-{id}-{app}")
}

pub(crate) fn app_state(items: &[Item], id: &str, app: &str) -> &'static str {
    match items
        .iter()
        .find(|item| item.project == id && item.app.as_deref() == Some(app))
    {
        Some(item) if item.failed => "Failed",
        Some(_) => "Running",
        None => "Ready",
    }
}

pub(crate) fn close_project(
    hub: &projecthub_core::lifecycle::Hub,
    entry: &ProjectEntry,
) -> Result<()> {
    if let Some(workspace) = Workspace::open(hub.data_path())? {
        workspace.close_project(&entry.id)?;
    }
    Ok(())
}
