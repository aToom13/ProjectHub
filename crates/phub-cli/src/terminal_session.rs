//! Project shell PTYs and their terminal state.

use std::{
    collections::VecDeque,
    env,
    fs::File,
    io::{self, Read, Write},
    num::NonZeroU16,
    sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};
use projecthub_core::{config::validate_name, registry::ProjectEntry};
use rustix::process::{Pid, Signal, kill_process_group};
use zeroize::Zeroizing;

use crate::DASHBOARD_SHELL;

const MAX_PASTE: usize = 256 * 1024;
// Conmon may block teardown when a raw guest stops reading a large input buffer.
const MAX_RAW_PASTE: usize = 1024;
const MAX_PENDING: usize = 32;
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(50);

pub(crate) const CONTROL_TOKEN_ENV: &str = "PROJECTHUB_CONTROL_TOKEN";
pub(crate) const LAUNCHER_TOKEN_ENV: &str = "PROJECTHUB_LAUNCHER_TOKEN";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Dashboard,
    Switch(String),
    Close,
    Stop,
}

#[derive(Default)]
struct ShellCallbacks {
    guest_token: Option<String>,
    launcher_token: Option<String>,
    request: Option<Request>,
    responses: Vec<u8>,
    launch_failed: bool,
}

impl ShellCallbacks {
    fn with_tokens(guest_token: Option<String>, launcher_token: Option<String>) -> Self {
        Self {
            guest_token,
            launcher_token,
            ..Self::default()
        }
    }
}

impl vt100::Callbacks for ShellCallbacks {
    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        if let Some(expected) = self.launcher_token.as_deref()
            && params
                == [
                    b"777".as_slice(),
                    b"projecthub",
                    expected.as_bytes(),
                    b"launcher-error",
                ]
        {
            self.launch_failed = true;
            return;
        }
        if self.request.is_some() {
            return;
        }
        let Some(expected) = self.guest_token.as_deref() else {
            return;
        };
        let expected = expected.as_bytes();
        self.request = match params {
            [b"777", b"projecthub", token, b"tui" | b"list"] if *token == expected => {
                Some(Request::Dashboard)
            }
            [b"777", b"projecthub", token, b"close"] if *token == expected => Some(Request::Close),
            [b"777", b"projecthub", token, b"stop"] if *token == expected => Some(Request::Stop),
            [b"777", b"projecthub", token, b"switch", name] if *token == expected => {
                std::str::from_utf8(name)
                    .ok()
                    .filter(|name| validate_name(name).is_ok())
                    .map(|name| Request::Switch(name.to_owned()))
            }
            _ => None,
        };
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        prefix: Option<u8>,
        intermediate: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        if intermediate.is_some() || self.responses.len() >= 4096 {
            return;
        }
        match (prefix, params, command) {
            (None, [[5]], 'n') => self.responses.extend_from_slice(b"\x1b[0n"),
            (prefix @ (None | Some(b'?')), [[6]], 'n') => {
                let (row, column) = screen.cursor_position();
                let private = if prefix.is_some() { "?" } else { "" };
                self.responses.extend_from_slice(
                    format!("\x1b[{private}{};{}R", row + 1, column + 1).as_bytes(),
                );
            }
            (None, [[0]] | [], 'c') => self.responses.extend_from_slice(b"\x1b[?1;2c"),
            (Some(b'>'), [[0]] | [], 'c') => {
                self.responses.extend_from_slice(b"\x1b[>0;0;0c");
            }
            _ => {}
        }
    }
}

pub(crate) fn random_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .context("Open CSPRNG device")?
        .read_exact(&mut bytes)
        .context("Read random session token")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) struct Session<T = ProjectEntry> {
    pub(crate) entry: T,
    pub(crate) workspace_name: Option<String>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    input: SyncSender<Zeroizing<Vec<u8>>>,
    output: Receiver<Vec<u8>>,
    parser: vt100::Parser<ShellCallbacks>,
    dirty: bool,
    input_notice: Option<&'static str>,
    pending_input: VecDeque<Zeroizing<Vec<u8>>>,
    exited_at: Option<Instant>,
}

impl Session {
    pub(crate) fn open(entry: ProjectEntry, size: (u16, u16)) -> Result<Self> {
        let guest_token = random_token()?;
        let launcher_token = random_token()?;
        let mut cmd = CommandBuilder::new(env::current_exe().context("Find phub executable")?);
        cmd.args([DASHBOARD_SHELL, &entry.name, &entry.id]);
        cmd.env(CONTROL_TOKEN_ENV, &guest_token);
        cmd.env(LAUNCHER_TOKEN_ENV, &launcher_token);
        Self::spawn(entry, cmd, size, Some(guest_token), Some(launcher_token))
    }

    pub(crate) fn attach(
        entry: ProjectEntry,
        workspace: &crate::workspace::Workspace,
        name: String,
        size: (u16, u16),
    ) -> Result<Self> {
        let (guest_token, launcher_token) = workspace.session_tokens(&name)?;
        let mut session = Self::spawn(
            entry,
            workspace.attach(&name),
            size,
            guest_token,
            launcher_token,
        )?;
        session.workspace_name = Some(name);
        Ok(session)
    }
}

impl Session<()> {
    pub(crate) fn command(args: &[String], size: (u16, u16)) -> Result<Self> {
        let mut cmd = CommandBuilder::new(env::current_exe().context("Find phub executable")?);
        cmd.args(args);
        cmd.cwd(env::current_dir().context("Read current directory")?);
        Self::spawn((), cmd, size, None, None)
    }
}

impl<T> Session<T> {
    fn spawn(
        entry: T,
        mut cmd: CommandBuilder,
        size: (u16, u16),
        guest_token: Option<String>,
        launcher_token: Option<String>,
    ) -> Result<Self> {
        let (columns, rows) = shell_size(size);
        let pair = native_pty_system()
            .openpty(pty_size(columns, rows))
            .context("Open project terminal")?;
        // The child speaks xterm controls. Indexed colors use the host terminal's palette.
        cmd.env("TERM", "xterm-256color");
        let mut writer = pair.master.take_writer().context("Open PTY input")?;
        let mut reader = pair.master.try_clone_reader().context("Open PTY output")?;
        let (input, writes) = sync_channel::<Zeroizing<Vec<u8>>>(32);
        thread::Builder::new()
            .name("project-terminal-input".into())
            .spawn(move || {
                while let Ok(bytes) = writes.recv() {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                }
            })
            .context("Write project terminal")?;
        let (send, output) = sync_channel(32);
        thread::Builder::new()
            .name("project-terminal".into())
            .spawn(move || {
                let mut bytes = [0; 8192];
                loop {
                    match reader.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(count) => {
                            if send.send(bytes[..count].to_vec()).is_err() {
                                break;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            })
            .context("Read project terminal")?;
        let child = pair
            .slave
            .spawn_command(cmd)
            .context("Start project shell")?;
        // Ensure parent never keeps an extra slave PTY descriptor open after spawning.
        drop(pair.slave);
        Ok(Self {
            entry,
            workspace_name: None,
            child,
            input,
            master: pair.master,
            output,
            parser: vt100::Parser::new_with_callbacks(
                rows,
                columns,
                1000,
                ShellCallbacks::with_tokens(guest_token, launcher_token),
            ),
            dirty: true,
            input_notice: None,
            pending_input: VecDeque::new(),
            exited_at: None,
        })
    }

    pub(crate) fn update(&mut self, visible: bool) -> Result<Option<ExitStatus>> {
        let mut drained = self.drain_output();
        if !visible {
            self.parser.callbacks_mut().request = None;
        }
        let status = self.child.try_wait().context("Read project shell status")?;
        if status.is_none() {
            if let Err(err) = self.flush_input() {
                if err.kind() == io::ErrorKind::BrokenPipe
                    && let Some(exited) =
                        self.child.try_wait().context("Read project shell status")?
                {
                    self.show_input_notice(None);
                    self.exited_at.get_or_insert_with(Instant::now);
                    let _ = self.drain_output();
                    return Ok(Some(exited));
                }
                return Err(err).context("Write project terminal");
            }
            return Ok(None);
        }
        self.show_input_notice(None);
        let exited_at = *self.exited_at.get_or_insert_with(Instant::now);
        if !drained && exited_at.elapsed() >= EXIT_DRAIN_GRACE {
            drained = true;
            let _ = self.drain_output();
        }
        Ok(if drained { status } else { None })
    }

    fn drain_output(&mut self) -> bool {
        for _ in 0..64 {
            match self.output.try_recv() {
                Ok(bytes) => {
                    self.parser.process(&bytes);
                    self.dirty = true;
                }
                Err(error) => return error == TryRecvError::Disconnected,
            }
        }
        false
    }

    pub(crate) fn take_request(&mut self) -> Option<Request> {
        self.parser.callbacks_mut().request.take()
    }

    pub(crate) fn launcher_error(&mut self) -> Option<String> {
        if !self.parser.callbacks().launch_failed {
            return None;
        }
        let screen = self.parser.screen_mut();
        let current = screen.scrollback();
        let max = screen.scrollback_len();
        let step = (usize::from(screen.size().0.get()) / 2).max(1);
        let message = (0..=max)
            .step_by(step)
            .chain(std::iter::once(max))
            .find_map(|offset| {
                screen.set_scrollback(offset);
                let contents = screen.contents();
                let start = contents
                    .rfind("\nError: ")
                    .map(|offset| offset + 1)
                    .or_else(|| contents.starts_with("Error: ").then_some(0))?;
                Some(
                    contents[start + "Error: ".len()..]
                        .chars()
                        .take(300)
                        .collect(),
                )
            });
        screen.set_scrollback(current);
        message
    }

    pub(crate) fn resize(&mut self, size: (u16, u16)) -> Result<()> {
        let (columns, rows) = shell_size(size);
        if self.parser.screen().size() != (rows, columns) {
            self.master
                .resize(pty_size(columns, rows))
                .context("Resize project terminal")?;
            self.parser.set_size(rows, columns);
            self.dirty = true;
        }
        Ok(())
    }

    pub(crate) fn draw(&mut self, size: (u16, u16), force: bool, footer: &str) -> io::Result<()> {
        if !self.dirty && !force {
            return Ok(());
        }
        self.dirty = false;
        let screen = self.parser.screen();
        let (width, height) = size;
        let mut out = io::stdout().lock();
        // Render retained terminal cells and restore the guest cursor after drawing the status line.
        write!(out, "\x1b[0m\x1b[2J\x1b[H{}", screen.contents_formatted())?;
        if height > 1 {
            let notice = self.input_notice.map_or_else(
                || footer.to_owned(),
                |message| format!("{footer}  ·  {message}"),
            );
            let notice: String = notice.chars().take(usize::from(width)).collect();
            write!(out, "\x1b[{height};1H\x1b[0;7m\x1b[2K{notice}\x1b[0m")?;
        }
        write!(out, "{}", screen.cursor_state_formatted())?;
        if screen.scrollback() > 0 {
            write!(out, "\x1b[?25l")?;
        }
        out.flush()
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> io::Result<()> {
        let screen = self.parser.screen_mut();
        if key.modifiers == KeyModifiers::SHIFT
            && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
        {
            let lines = usize::from(screen.size().0.get());
            let offset = if key.code == KeyCode::PageUp {
                screen.scrollback().saturating_add(lines)
            } else {
                screen.scrollback().saturating_sub(lines)
            };
            screen.set_scrollback(offset);
            self.dirty = true;
            return Ok(());
        }
        if screen.scrollback() > 0 {
            screen.set_scrollback(0);
            self.dirty = true;
        }
        let data = key_bytes(key, screen.application_cursor()).into_bytes();
        self.send_input(Zeroizing::new(data))
    }

    pub(crate) fn paste(&mut self, text: String) -> io::Result<()> {
        let text = Zeroizing::new(text);
        let bracketed = self.parser.screen().bracketed_paste();
        if text.len() > MAX_PASTE {
            self.input_notice = Some("Paste exceeds 256 KiB");
            self.dirty = true;
            return Ok(());
        }
        if !bracketed && text.len() > MAX_RAW_PASTE {
            self.input_notice = Some("Large pastes require bracketed paste mode");
            self.dirty = true;
            return Ok(());
        }
        let mut data = Zeroizing::new(Vec::with_capacity(text.len() + 12));
        if bracketed {
            data.extend_from_slice(b"\x1b[200~");
            data.extend(text.bytes().filter(|&byte| byte != 0x1b));
            data.extend_from_slice(b"\x1b[201~");
        } else {
            data.extend_from_slice(text.as_bytes());
        }
        self.send_input(data)
    }

    fn send_input(&mut self, data: Zeroizing<Vec<u8>>) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if self.exited_at.is_some() || matches!(self.child.try_wait(), Ok(Some(_))) {
            self.exited_at.get_or_insert_with(Instant::now);
            return Ok(());
        }
        let data = if self.pending_input.is_empty() && self.parser.callbacks().responses.is_empty()
        {
            match self.try_write(data) {
                Ok(Some(data)) => data,
                Ok(None) => {
                    self.show_input_notice(None);
                    return Ok(());
                }
                Err(err)
                    if err.kind() == io::ErrorKind::BrokenPipe
                        && matches!(self.child.try_wait(), Ok(Some(_))) =>
                {
                    self.exited_at.get_or_insert_with(Instant::now);
                    return Ok(());
                }
                Err(err) => return Err(err),
            }
        } else {
            data
        };
        let budget = if self.parser.screen().bracketed_paste() {
            MAX_PASTE + 4096
        } else {
            MAX_RAW_PASTE
        };
        let queued: usize = self.pending_input.iter().map(|chunk| chunk.len()).sum();
        if self.pending_input.len() == MAX_PENDING || queued + data.len() > budget {
            self.show_input_notice(Some("Input queue is full"));
        } else {
            self.pending_input.push_back(data);
            self.show_input_notice(Some("Project terminal input is busy"));
        }
        Ok(())
    }

    fn flush_input(&mut self) -> io::Result<()> {
        let responses = std::mem::take(&mut self.parser.callbacks_mut().responses);
        if !responses.is_empty()
            && let Some(mut pending) = self.try_write(Zeroizing::new(responses))?
        {
            self.parser.callbacks_mut().responses = std::mem::take(&mut *pending);
            return Ok(());
        }
        while let Some(data) = self.pending_input.pop_front() {
            if let Some(data) = self.try_write(data)? {
                self.pending_input.push_front(data);
                break;
            }
        }
        if self.pending_input.is_empty()
            && matches!(
                self.input_notice,
                Some("Project terminal input is busy" | "Input queue is full")
            )
        {
            self.show_input_notice(None);
        }
        Ok(())
    }

    fn try_write(&self, data: Zeroizing<Vec<u8>>) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        match self.input.try_send(data) {
            Ok(()) => Ok(None),
            Err(TrySendError::Full(data)) => Ok(Some(data)),
            Err(TrySendError::Disconnected(_)) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "Project terminal closed",
            )),
        }
    }

    fn show_input_notice(&mut self, message: Option<&'static str>) {
        self.dirty |= self.input_notice != message;
        self.input_notice = message;
    }
}

impl<T> Drop for Session<T> {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            // Both the shell helper and its Podman client belong to this PTY process group.
            if let Some(pid) = self
                .child
                .process_id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(Pid::from_raw)
            {
                let _ = kill_process_group(pid, Signal::HUP);
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn shell_size((columns, rows): (u16, u16)) -> (NonZeroU16, NonZeroU16) {
    (
        NonZeroU16::new(columns).unwrap_or(NonZeroU16::MIN),
        NonZeroU16::new(rows.saturating_sub(1)).unwrap_or(NonZeroU16::MIN),
    )
}

fn pty_size(columns: NonZeroU16, rows: NonZeroU16) -> PtySize {
    PtySize {
        rows: rows.get(),
        cols: columns.get(),
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn key_bytes(key: KeyEvent, application_cursor: bool) -> String {
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let cursor = match key.code {
        KeyCode::Up => 'A',
        KeyCode::Down => 'B',
        KeyCode::Right => 'C',
        KeyCode::Left => 'D',
        KeyCode::Home => 'H',
        KeyCode::End => 'F',
        _ => '\0',
    };
    if cursor != '\0' {
        return if modifier != 1 {
            format!("\x1b[1;{modifier}{cursor}")
        } else if application_cursor {
            format!("\x1bO{cursor}")
        } else {
            format!("\x1b[{cursor}")
        };
    }
    let tilde = match key.code {
        KeyCode::Insert => 2,
        KeyCode::Delete => 3,
        KeyCode::PageUp => 5,
        KeyCode::PageDown => 6,
        KeyCode::F(5..=12) => match key.code {
            KeyCode::F(n) => [15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)],
            _ => 0,
        },
        _ => 0,
    };
    if tilde > 0 {
        return if modifier == 1 {
            format!("\x1b[{tilde}~")
        } else {
            format!("\x1b[{tilde};{modifier}~")
        };
    }
    let symbol = match key.code {
        KeyCode::Char(c) if ctrl => {
            let c = match c {
                '@' | ' ' | '2' => '\0',
                '3' => '\x1b',
                '4' => '\x1c',
                '5' => '\x1d',
                '6' => '\x1e',
                '7' => '\x1f',
                '8' | '?' => '\x7f',
                c if c.is_ascii_alphabetic() || ('['..='_').contains(&c) => {
                    char::from(c.to_ascii_uppercase() as u8 & 0x1f)
                }
                _ => return String::new(),
            };
            c.to_string()
        }
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "\r".into(),
        KeyCode::Tab => "\t".into(),
        KeyCode::BackTab => return "\x1b[Z".into(),
        KeyCode::Backspace => "\x7f".into(),
        KeyCode::Esc => "\x1b".into(),
        KeyCode::F(n @ 1..=4) => {
            let f = char::from(b'P' + n - 1);
            return if modifier == 1 {
                format!("\x1bO{f}")
            } else {
                format!("\x1b[1;{modifier}{f}")
            };
        }
        _ => return String::new(),
    };
    if alt { format!("\x1b{symbol}") } else { symbol }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_frames_are_project_scoped_and_handle_split_pty_reads() {
        let mut parser = vt100::Parser::new_with_callbacks(
            NonZeroU16::MIN,
            NonZeroU16::MIN,
            0,
            ShellCallbacks::with_tokens(Some("guest-secret".into()), Some("host-secret".into())),
        );
        // Unauthenticated or mismatched token is ignored.
        parser.process(b"\x1b]777;projecthub;switch;robot-2\x07");
        parser.process(b"\x1b]777;projecthub;wrong;switch;robot-2\x07");
        parser.process(b"\x1b]777;projecthub;guest-secret;launcher-error\x07");
        assert_eq!(parser.callbacks().request, None);
        assert!(!parser.callbacks().launch_failed);

        parser.process(b"\x1b]777;projecthub;guest-secret;switch;../bad\x07\x1b]777;project");
        assert_eq!(parser.callbacks().request, None);
        parser.process(b"hub;guest-secret;switch;robot-2\x07");
        assert_eq!(
            parser.callbacks().request,
            Some(Request::Switch("robot-2".into()))
        );

        parser.process(b"\x1b]777;projecthub;host-secret;launcher-error\x07");
        assert!(parser.callbacks().launch_failed);
    }

    #[test]
    fn command_sessions_reject_all_guest_control_frames() {
        let mut parser = vt100::Parser::new_with_callbacks(
            NonZeroU16::MIN,
            NonZeroU16::MIN,
            0,
            ShellCallbacks::with_tokens(None, None),
        );
        parser.process(b"\x1b]777;projecthub;any;stop\x07");
        parser.process(b"\x1b]777;projecthub;any;launcher-error\x07");
        assert_eq!(parser.callbacks().request, None);
        assert!(!parser.callbacks().launch_failed);
    }

    #[test]
    fn child_exit_with_held_slave_fd_does_not_hang_update() {
        let mut session = Session::command(
            &[
                "--help".to_owned(), // Use a fast command on the test binary.
            ],
            (80, 24),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut status = None;
        while Instant::now() < deadline {
            if let Some(exited) = session.update(false).unwrap() {
                status = Some(exited);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(status.is_some());
    }
}
