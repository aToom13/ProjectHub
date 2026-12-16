//! Project-scoped control of the guest's headless display.

use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use projecthub_core::{lifecycle::Hub, registry::ProjectEntry};
use rustix::{
    fs::{FileType, Mode, OFlags, fstat, open, openat},
    process::{getegid, geteuid},
};
use serde_json::{Value, json};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_pointer, wl_registry, wl_seat},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

const SCREENSHOT_LIMIT: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
const RFB_VERSION: &[u8; 12] = b"RFB 003.008\n";
const PREVIEW_SERVER: &str = r#"
set -eu
umask 077
cd /run/phub-gui
exec 9>preview.lock
flock -w 2 9 || exit 0
rm -f -- vnc wayvncctl
trap 'rm -f -- vnc wayvncctl' EXIT
wayvnc -C /dev/null -u -d -r /run/phub-gui/vnc >preview.log 2>&1
"#;

#[derive(Subcommand)]
pub(crate) enum GuiCommand {
    /// Enable a private GUI and isolated networking in projecthub.yaml
    Enable { project: String },
    /// Start the project's private graphical session
    Start { project: String },
    /// Close the graphical session and its windows
    Stop { project: String },
    /// Open a read-only live preview on Wayland or X11
    View { project: String },
    /// List the application's windows as JSON
    Windows { project: String },
    /// Save a PNG of the project's screen
    Screenshot { project: String, output: PathBuf },
    /// Left-click an (x, y) pixel from the project's screenshot
    Click { project: String, x: u16, y: u16 },
    /// Type text into the focused project window
    Type { project: String, text: String },
    /// Press an XKB key with optional modifiers in the private GUI
    PressKey {
        project: String,
        key: String,
        #[arg(long = "modifier")]
        modifiers: Vec<String>,
    },
    /// Focus a window by Sway container ID
    FocusWindow { project: String, id: u64 },
}

impl GuiCommand {
    pub(crate) fn run(self, hub: &Hub, out: &mut impl Write) -> Result<()> {
        let project = match &self {
            Self::Enable { project }
            | Self::Start { project }
            | Self::Stop { project }
            | Self::View { project }
            | Self::Windows { project }
            | Self::Screenshot { project, .. }
            | Self::Click { project, .. }
            | Self::Type { project, .. }
            | Self::PressKey { project, .. }
            | Self::FocusWindow { project, .. } => project,
        };
        let entry = hub.resolve(Some(project), Path::new(""))?;
        if matches!(self, Self::Enable { .. }) {
            hub.enable_private_gui(&entry, |message| eprintln!("{message}"))?;
            writeln!(
                out,
                "Private GUI enabled. Run phub apply {project}, then phub gui start {project}."
            )?;
            return Ok(());
        }
        if matches!(self, Self::Start { .. }) {
            start(hub, &entry)?;
            writeln!(out, "GUI ready. Run phub gui view {project} to watch.")?;
            return Ok(());
        }
        let session = Session::open(hub, &entry)?;
        match self {
            Self::Stop { .. } => session.stop()?,
            Self::View { .. } => session.view(project)?,
            Self::Windows { .. } => writeln!(out, "{}", session.windows()?)?,
            Self::Screenshot { output, .. } => {
                fs::write(&output, session.screenshot()?)
                    .with_context(|| format!("Write screenshot to {}", output.display()))?;
            }
            Self::Click { x, y, .. } => session.click(x, y)?,
            Self::Type { text, .. } => session.type_text(&text)?,
            Self::PressKey { key, modifiers, .. } => session.press_key(&key, &modifiers)?,
            Self::FocusWindow { id, .. } => session.focus_window(id)?,
            Self::Enable { .. } | Self::Start { .. } => {
                unreachable!("handled before opening the session")
            }
        }
        Ok(())
    }
}

pub(crate) struct Session {
    container: String,
    directory: PathBuf,
}

pub(crate) fn start(hub: &Hub, entry: &ProjectEntry) -> Result<()> {
    let container = hub.start_virtual_gui_container(entry, |message| eprintln!("{message}"))?;
    let session = Session::new(hub, entry, container);
    let _lock = session.transition_lock()?;
    if session.ready() {
        return Ok(());
    }
    run_checked(
        session
            .exec(true, "10")
            .args(["/bin/sh", "-c", include_str!("gui.sh")])
            .stdout(Stdio::null()),
        "Start the guest GUI supervisor",
    )?;

    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if session.ready() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    let log = capture(
        session
            .guest()
            .args(["tail", "-c", "4096", "/run/phub-gui/session.log"]),
        4096,
    )
    .unwrap_or_default();
    bail!(
        "Timed out waiting for the virtual GUI\n{}",
        String::from_utf8_lossy(&log)
    );
}

impl Session {
    fn new(hub: &Hub, entry: &ProjectEntry, container: String) -> Self {
        Self {
            container,
            directory: hub.data_path().join("envs").join(&entry.id).join("gui"),
        }
    }

    pub(crate) fn open(hub: &Hub, entry: &ProjectEntry) -> Result<Self> {
        Ok(Self::new(hub, entry, hub.virtual_gui_container(entry)?))
    }

    fn exec(&self, detached: bool, seconds: &str) -> Command {
        let mut cmd = Command::new("timeout");
        cmd.args(["-k", "1", seconds, "podman", "--remote=false", "exec"]);
        if detached {
            cmd.arg("--detach");
        }
        cmd.args([
            "--user",
            &format!("{}:{}", geteuid().as_raw(), getegid().as_raw()),
            "--env",
            "XDG_RUNTIME_DIR=/run/phub-gui",
            "--env",
            "WAYLAND_DISPLAY=wayland-1",
            &self.container,
        ])
        .stdin(Stdio::null());
        cmd
    }

    fn guest(&self) -> Command {
        self.exec(false, "10")
    }

    fn transition_lock(&self) -> Result<fs::File> {
        let lock = fs::File::from(
            open(
                self.directory.with_extension("lock"),
                OFlags::CREATE | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::RUSR | Mode::WUSR,
            )
            .context("Open the project GUI lifecycle lock")?,
        );
        lock.lock().context("Lock the project GUI lifecycle")?;
        Ok(lock)
    }

    fn socket(&self, name: &str) -> Result<OwnedFd> {
        let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let directory = open(&self.directory, flags | OFlags::DIRECTORY, Mode::empty())
            .context("Open the project's GUI directory")?;
        let socket = openat(directory, name, flags, Mode::empty())
            .context("Start the project GUI with phub gui start")?;
        ensure!(
            FileType::from_raw_mode(fstat(&socket)?.st_mode) == FileType::Socket,
            "The project GUI endpoint must be a Unix socket"
        );
        Ok(socket)
    }

    fn connect(&self, name: &str) -> Result<UnixStream> {
        let socket = self.socket(name)?;
        // Connect to the inspected inode even if the guest replaces the pathname.
        UnixStream::connect(descriptor(&socket))
            .context("Connect to the project's GUI; run phub gui start")
    }

    fn ready(&self) -> bool {
        self.has_nonempty_display() && self.connect("wayland-1").is_ok()
    }

    fn has_nonempty_display(&self) -> bool {
        let Ok(directory) = open(
            &self.directory,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            return false;
        };
        let Ok(fd) = openat(
            directory,
            "display",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            return false;
        };
        let Ok(stat) = fstat(&fd) else {
            return false;
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return false;
        }
        let mut buf = [0u8; 64];
        let Ok(read) = fs::File::from(fd).read(&mut buf) else {
            return false;
        };
        !String::from_utf8_lossy(&buf[..read]).trim().is_empty()
    }

    fn preview_socket(&self) -> Result<OwnedFd> {
        let socket = self.socket("vnc")?;
        let mut stream = UnixStream::connect(descriptor(&socket)).context("Connect to WayVNC")?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        // Consume the greeting before a readiness probe disconnects. Older WayVNC can exit on SIGPIPE.
        let mut version = [0; 12];
        stream.read_exact(&mut version)?;
        ensure!(&version == RFB_VERSION, "Expected a local RFB 3.8 server");
        Ok(socket)
    }

    pub(crate) fn stop(&self) -> Result<()> {
        let _lock = self.transition_lock()?;
        if self.connect("wayvncctl").is_ok() {
            let _ = capture(
                self.guest()
                    .args(["wayvncctl", "-S", "/run/phub-gui/wayvncctl", "exit"])
                    .stderr(Stdio::null()),
                4096,
            );
        }
        let ipc_was_up = self.connect("ipc").is_ok();
        let request = if ipc_was_up {
            // A successful Sway shutdown can close IPC before swaymsg receives a reply.
            Some(capture(
                self.guest()
                    .args(["swaymsg", "-s", "/run/phub-gui/ipc", "exit"])
                    .stderr(Stdio::null()),
                4096,
            ))
        } else {
            None
        };
        let deadline = Instant::now() + TIMEOUT;
        while self.connect("ipc").is_ok() || self.connect("vnc").is_ok() || self.ready() {
            if Instant::now() >= deadline {
                if let Some(request) = request {
                    request.context("Request the project GUI shutdown")?;
                }
                bail!("The project GUI is still shutting down");
            }
            thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    fn start_preview(&self) -> Result<OwnedFd> {
        let _lock = self.transition_lock()?;
        ensure!(self.ready(), "Start the project GUI with phub gui start");
        if let Ok(socket) = self.preview_socket() {
            return Ok(socket);
        }
        run_checked(
            self.exec(true, "10")
                .args(["/bin/sh", "-c", PREVIEW_SERVER])
                .stdout(Stdio::null()),
            "Start the guest preview server",
        )?;
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(socket) = self.preview_socket() {
                return Ok(socket);
            }
            thread::sleep(Duration::from_millis(100));
        }
        let log = capture(
            self.guest()
                .args(["tail", "-c", "4096", "/run/phub-gui/preview.log"]),
            4096,
        )
        .unwrap_or_default();
        bail!(
            "Timed out waiting for the live preview\n{}",
            String::from_utf8_lossy(&log)
        );
    }

    fn view(&self, project: &str) -> Result<()> {
        for _ in 0..2 {
            let socket = self.start_preview()?;
            let status = Command::new("python3")
                .args(["-c", include_str!("gui-view.py")])
                .arg(descriptor(&socket))
                .arg(project)
                .status()
                .context(
                    "Open the live preview (install python-gobject and gtk-vnc on the host)",
                )?;
            if status.success() {
                return Ok(());
            }
            ensure!(status.code() == Some(2), "Live preview failed ({status})");
            if !self.ready() {
                return Ok(());
            }
        }
        bail!("The live preview disconnected again; rerun phub gui view {project}");
    }

    pub(crate) fn windows(&self) -> Result<Value> {
        let tree = capture(
            self.guest()
                .args(["swaymsg", "-r", "-s", "/run/phub-gui/ipc", "-t", "get_tree"]),
            1024 * 1024,
        )
        .context("List project windows; run phub gui start")?;
        let mut windows = Vec::new();
        list_windows(&serde_json::from_slice(&tree)?, &mut windows);
        Ok(json!(windows))
    }

    pub(crate) fn screenshot(&self) -> Result<Vec<u8>> {
        let png = capture(
            self.guest()
                .args(["grim", "-o", "HEADLESS-1", "-t", "png", "-"]),
            SCREENSHOT_LIMIT,
        )
        .context("Capture the project screen; run phub gui start")?;
        ensure!(
            png.starts_with(b"\x89PNG\r\n\x1a\n"),
            "The guest did not return a PNG screenshot"
        );
        Ok(png)
    }

    pub(crate) fn type_text(&self, text: &str) -> Result<()> {
        ensure!(
            !text.is_empty() && text.len() <= 4096 && !text.chars().any(char::is_control),
            "Use 1–4096 bytes of text without control characters"
        );
        // Decode arguments as UTF-8 even in POSIX guests, then allow the keymap to reach XWayland.
        capture(
            self.exec(false, "30")
                .args(["env", "LC_ALL=C.UTF-8", "wtype", "-s", "60", "--", text]),
            4096,
        )
        .context("Type into the project; run phub gui start")?;
        Ok(())
    }

    pub(crate) fn press_key(&self, key: &str, modifiers: &[String]) -> Result<()> {
        ensure!(
            !key.is_empty()
                && key.len() <= 64
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
            "Use an XKB key name such as Return or F5"
        );
        ensure!(
            modifiers.len() <= 4
                && modifiers
                    .iter()
                    .all(|value| matches!(value.as_str(), "ctrl" | "shift" | "alt" | "logo")),
            "Use up to four modifiers from ctrl, shift, alt or logo"
        );
        let mut command = self.guest();
        // XWayland needs time to receive the new virtual keyboard's keymap.
        command.args(["env", "LC_ALL=C.UTF-8", "wtype", "-s", "60"]);
        for modifier in modifiers {
            command.args(["-M", modifier]);
        }
        command.args(["-k", key]);
        for modifier in modifiers.iter().rev() {
            command.args(["-m", modifier]);
        }
        capture(&mut command, 4096)?;
        Ok(())
    }

    pub(crate) fn focus_window(&self, id: u64) -> Result<()> {
        let output = capture(
            self.guest().args([
                "swaymsg",
                "-r",
                "-s",
                "/run/phub-gui/ipc",
                &format!("[con_id={id}] focus"),
            ]),
            16 * 1024,
        )?;
        let results: Vec<Value> = serde_json::from_slice(&output)?;
        ensure!(
            !results.is_empty() && results.iter().all(|result| result["success"] == true),
            "The private GUI could not focus window {id}"
        );
        Ok(())
    }

    pub(crate) fn click(&self, x: u16, y: u16) -> Result<()> {
        let output = capture(
            self.guest().args([
                "swaymsg",
                "-r",
                "-s",
                "/run/phub-gui/ipc",
                "-t",
                "get_outputs",
            ]),
            16 * 1024,
        )
        .context("Inspect the project screen; run phub gui start")?;
        let outputs: Vec<Value> = serde_json::from_slice(&output)?;
        let mode = &outputs
            .iter()
            .find(|output| output["name"] == "HEADLESS-1")
            .context("Project screen output HEADLESS-1 is missing")?["current_mode"];
        let dimension = |key| -> Result<u32> {
            Ok(u32::try_from(
                mode[key]
                    .as_u64()
                    .context("Project screen size is unavailable")?,
            )?)
        };
        let (width, height) = (dimension("width")?, dimension("height")?);
        let (x, y) = (u32::from(x), u32::from(y));
        ensure!(
            x < width && y < height,
            "Click is outside the {width}×{height} project screen"
        );
        click_wayland(self.connect("wayland-1")?, x, y, width, height)
    }
}

fn descriptor(fd: impl AsFd) -> PathBuf {
    PathBuf::from(format!(
        "/proc/{}/fd/{}",
        process::id(),
        fd.as_fd().as_raw_fd()
    ))
}

fn list_windows(tree: &Value, windows: &mut Vec<Value>) {
    if tree["shell"].is_string() {
        windows.push(json!({
            "id": tree["id"], "title": tree["name"], "app_id": tree["app_id"],
            "class": tree["window_properties"]["class"], "protocol": tree["shell"],
            "focused": tree["focused"], "rect": tree["rect"],
        }));
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = tree[key].as_array() {
            for child in children {
                list_windows(child, windows);
            }
        }
    }
}

fn capture(cmd: &mut Command, limit: usize) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Run the guest GUI command")?;
    let stdout = child.stdout.take().context("Read guest GUI stdout")?;
    let stderr = child.stderr.take().context("Read guest GUI stderr")?;
    let (out, err_out) = thread::scope(|scope| {
        let stderr_reader = scope.spawn(move || {
            let mut err_buf = Vec::new();
            let _ = stderr.take(4096).read_to_end(&mut err_buf);
            err_buf
        });
        let mut out = Vec::new();
        let read = stdout.take(limit as u64 + 1).read_to_end(&mut out);
        let err_buf = stderr_reader.join().unwrap_or_default();
        (read.map(|_| out), err_buf)
    });
    let status = child.wait().context("Wait for the guest GUI command")?;
    let out = out.context("Read guest GUI output")?;
    ensure!(out.len() <= limit, "Guest GUI output exceeds {limit} bytes");
    if !status.success() {
        let detail = String::from_utf8_lossy(&err_out).trim().to_owned();
        if detail.is_empty() {
            bail!("Guest GUI command failed ({status})");
        }
        bail!("Guest GUI command failed ({status}): {detail}");
    }
    Ok(out)
}

fn run_checked(cmd: &mut Command, action: &str) -> Result<()> {
    let status = cmd.status().with_context(|| action.to_owned())?;
    ensure!(status.success(), "{action} ({status})");
    Ok(())
}

struct PointerClient;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for PointerClient {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(PointerClient: ignore wl_seat::WlSeat);
delegate_noop!(PointerClient: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(PointerClient: ignore ZwlrVirtualPointerV1);

fn click_wayland(stream: UnixStream, x: u32, y: u32, width: u32, height: u32) -> Result<()> {
    const BTN_LEFT: u32 = 0x110;
    let started = Instant::now();
    let timestamp_ms = || u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
    let connection = Connection::from_socket(stream)?;
    let (globals, mut queue) = registry_queue_init::<PointerClient>(&connection)?;
    let handle = queue.handle();
    let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=1, ())?;
    let manager: ZwlrVirtualPointerManagerV1 = globals.bind(&handle, 1..=1, ())?;
    let pointer = manager.create_virtual_pointer(Some(&seat), &handle, ());
    pointer.motion_absolute(timestamp_ms(), x, y, width, height);
    pointer.frame();
    queue.roundtrip(&mut PointerClient)?;
    // Give XWayland time to process pointer focus and each button transition.
    for state in [
        wl_pointer::ButtonState::Pressed,
        wl_pointer::ButtonState::Released,
    ] {
        thread::sleep(Duration::from_millis(60));
        pointer.button(timestamp_ms(), BTN_LEFT, state);
        pointer.frame();
        queue.roundtrip(&mut PointerClient)?;
    }
    thread::sleep(Duration::from_millis(60));
    pointer.destroy();
    queue.roundtrip(&mut PointerClient)?;
    Ok(())
}
