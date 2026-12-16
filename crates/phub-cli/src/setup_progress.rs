//! Setup display inside the dashboard's shell PTY.

use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    io::{self, Stderr, Write},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use projecthub_core::{
    error::CoreError,
    runner::{CommandOutput, CommandRunner, SystemRunner},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Position},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Gauge, Paragraph},
};

type Screen = Terminal<CrosstermBackend<Stderr>>;

pub(crate) struct SetupScreen(Mutex<Display>);

struct Display {
    terminal: Option<Screen>,
    project: String,
    phase: String,
    progress: Progress,
    warnings: Vec<String>,
    drawn_at: Option<Instant>,
}

#[derive(Default)]
struct Progress {
    metric: Option<(&'static str, u16)>,
    activity: String,
    completed: HashSet<String>,
    recent: VecDeque<String>,
    pending: Option<String>,
}

impl SetupScreen {
    pub(crate) fn open(project: &str) -> Option<Self> {
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stderr())).ok()?;
        terminal.hide_cursor().ok()?;
        Some(Self(Mutex::new(Display {
            terminal: Some(terminal),
            project: project.into(),
            phase: String::new(),
            progress: Progress::default(),
            warnings: Vec::new(),
            drawn_at: None,
        })))
    }

    pub(crate) fn phase(&self, phase: &str) {
        let mut display = self.display();
        let phase = safe_text(phase);
        if [
            "Fastfetch unavailable:",
            "Project configuration or build context changed.",
            "Could not ",
            "Install sudo in ",
        ]
        .iter()
        .any(|prefix| phase.starts_with(prefix))
        {
            display.warnings.push(phase.clone());
        }
        display.phase = phase;
        display.progress.metric = None;
        display.progress.activity.clear();
        display.draw();
    }

    fn line(&self, line: &str) {
        let mut display = self.display();
        let relevant = display.progress.update(line);
        if relevant
            && display
                .drawn_at
                .is_none_or(|last| last.elapsed() >= Duration::from_millis(80))
        {
            display.draw();
        }
    }

    fn display(&self) -> MutexGuard<'_, Display> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for SetupScreen {
    fn drop(&mut self) {
        self.display().finish();
    }
}

impl CommandRunner for &SetupScreen {
    fn run_capture(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
        SystemRunner.run_capture(program, args)
    }

    fn run_capture_os(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
    ) -> Result<CommandOutput, CoreError> {
        SystemRunner.run_capture_os(program, args)
    }

    fn run_capture_with_file(
        &self,
        program: &str,
        args: &[String],
        input: &File,
    ) -> Result<CommandOutput, CoreError> {
        SystemRunner.run_capture_with_file(program, args, input)
    }

    fn run_capture_with_directory(
        &self,
        program: &str,
        args: &[String],
        directory: &File,
    ) -> Result<CommandOutput, CoreError> {
        SystemRunner.run_capture_with_directory(program, args, directory)
    }

    fn run_capture_reporting(
        &self,
        program: &str,
        args: &[String],
        input: Option<&File>,
        report: &dyn Fn(&str),
    ) -> Result<CommandOutput, CoreError> {
        SystemRunner
            .run_capture_reporting(program, args, input, &|line| {
                report(line);
                if !line.starts_with("phub: ") {
                    self.line(line);
                }
            })
            .map(clean_diagnostics)
    }

    fn run_progress(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError> {
        let output = SystemRunner
            .run_progress_reporting(program, args, &|line| self.line(line))
            .map(clean_diagnostics)?;
        if output.exit_code == 0 {
            self.display().progress.complete_pending();
        }
        Ok(output)
    }

    fn run_streaming(&self, program: &str, args: &[String]) -> Result<i32, CoreError> {
        self.display().finish();
        SystemRunner.run_streaming(program, args)
    }
}

impl Display {
    fn draw(&mut self) {
        let Some(terminal) = &mut self.terminal else {
            return;
        };
        self.drawn_at = Some(Instant::now());
        let progress = &self.progress;
        let _ = terminal.draw(|frame| {
            let [title, phase, metric, activity, completed] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .areas(frame.area());
            let accent = Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD);
            frame.render_widget(
                Paragraph::new(format!("Project setup · {}", self.project)).style(accent),
                title,
            );
            frame.render_widget(Paragraph::new(self.phase.as_str()), phase);
            if let Some((label, percent)) = progress.metric {
                frame.render_widget(
                    Gauge::default()
                        .gauge_style(accent)
                        .percent(percent)
                        .label(format!("{label} {percent}%")),
                    metric,
                );
            }
            frame.render_widget(Paragraph::new(progress.activity.as_str()), activity);
            if !progress.completed.is_empty() {
                let heading = Line::styled(
                    format!("Packages completed · {}", progress.completed.len()),
                    accent,
                );
                let lines = std::iter::once(heading)
                    .chain(
                        progress
                            .recent
                            .iter()
                            .rev()
                            .map(|name| Line::raw(name.as_str())),
                    )
                    .collect::<Vec<_>>();
                frame.render_widget(Paragraph::new(lines), completed);
            }
        });
    }

    fn finish(&mut self) {
        if let Some(mut terminal) = self.terminal.take() {
            let _ = terminal.clear();
            let _ = terminal.set_cursor_position(Position::ORIGIN);
            let _ = terminal.show_cursor();
            let mut stderr = io::stderr().lock();
            for warning in &self.warnings {
                let _ = writeln!(stderr, "{warning}");
            }
        }
    }
}

impl Progress {
    fn update(&mut self, line: &str) -> bool {
        if let Some((kind, fields)) = line.split_once(':') {
            match kind {
                "dlstatus" | "pmstatus" => return self.apt(kind, fields),
                "Get" => {
                    let fields = fields.split_once(" [").map_or(fields, |(items, _)| items);
                    let items = fields.split_whitespace().collect::<Vec<_>>();
                    let name = match items.as_slice() {
                        [_, _, _, _, package, _, _] => package,
                        [_, _, index, ..] => index,
                        _ => return false,
                    };
                    self.activity = format!("Downloading {}", safe_text(name));
                    return true;
                }
                _ => {}
            }
        }
        if let Some((position, rest)) = line.strip_prefix('(').and_then(|s| s.split_once(')'))
            && let Some((current, total)) = position.split_once('/')
            && let (Ok(current), Ok(total)) = (current.parse::<u32>(), total.parse::<u32>())
            && (1..=total).contains(&current)
            && let Some((action, name)) = rest.trim_start().split_once(' ')
            && ["installing", "upgrading", "reinstalling"]
                .iter()
                .any(|verb| action.eq_ignore_ascii_case(verb))
            && let Some(package) = name.split_whitespace().next()
        {
            self.installing(
                "Installing",
                package,
                Some((100 * u64::from(current - 1) / u64::from(total)) as u16),
            );
            return true;
        }
        if line.starts_with("OK: ") {
            if self.pending.is_some() {
                self.complete_pending();
                self.metric = Some(("Installing", 100));
                self.activity.clear();
                return true;
            }
        } else if line.starts_with("COMMIT ") {
            self.complete_pending();
            self.metric = None;
            self.activity = "Saving image".into();
            return true;
        } else if line.starts_with("Fetched ") {
            self.activity = "Download complete".into();
            return true;
        }
        self.pacman(line.trim())
    }

    fn pacman(&mut self, line: &str) -> bool {
        // Pacman emits plain verbs without a progress bar when piped from Podman.
        if let Some(package) = line.strip_suffix(" downloading...") {
            self.metric = None;
            self.activity = format!("Downloading {}", safe_text(package));
        } else if let Some((action, package)) = line
            .strip_suffix("...")
            .and_then(|line| line.split_once(' '))
            && matches!(action, "installing" | "upgrading" | "reinstalling")
        {
            let activity = match action {
                "upgrading" => "Upgrading",
                "reinstalling" => "Reinstalling",
                _ => "Installing",
            };
            self.installing(activity, package, None);
        } else if let Some(step) = line.strip_prefix(":: ")
            && matches!(
                step,
                "Synchronizing package databases..."
                    | "Starting full system upgrade..."
                    | "Retrieving packages..."
                    | "Processing package changes..."
                    | "Running post-transaction hooks..."
            )
        {
            self.complete_pending();
            self.metric = None;
            self.activity = step.into();
        } else if matches!(
            line,
            "resolving dependencies..."
                | "checking keyring..."
                | "checking package integrity..."
                | "loading package files..."
                | "checking for file conflicts..."
                | "checking available disk space..."
        ) {
            self.metric = None;
            self.activity = line.into();
        } else {
            return false;
        }
        true
    }

    fn installing(&mut self, activity: &str, package: &str, percent: Option<u16>) {
        self.complete_pending();
        let package = safe_text(package);
        self.activity = format!("{activity} {package}");
        self.pending = Some(package);
        self.metric = percent.map(|percent| ("Installing", percent));
    }

    fn apt(&mut self, kind: &str, fields: &str) -> bool {
        let Some((package, fields)) = fields.split_once(':') else {
            return false;
        };
        let Some((mut percent, mut message)) = fields.split_once(':') else {
            return false;
        };
        // Some APT versions qualify package names with an architecture.
        if percent.parse::<f32>().is_err() {
            let Some(parts) = message.split_once(':') else {
                return false;
            };
            (percent, message) = parts;
        }
        let Ok(percent) = percent.parse::<f32>() else {
            return false;
        };
        if !(0.0..=100.0).contains(&percent) {
            return false;
        }
        let label = if kind == "dlstatus" {
            "Downloading"
        } else {
            "Installing"
        };
        self.metric = Some((label, percent as u16));
        if kind == "pmstatus" {
            if message.starts_with("Installed ") {
                self.complete(safe_text(package));
            }
            self.activity = safe_text(message);
        } else if !self.activity.starts_with("Downloading ") {
            self.activity = safe_text(message);
        }
        true
    }

    fn complete_pending(&mut self) {
        if let Some(name) = self.pending.take() {
            self.complete(name);
        }
    }

    fn complete(&mut self, name: String) {
        if self.completed.insert(name.clone()) {
            if self.recent.len() == 12 {
                self.recent.pop_front();
            }
            self.recent.push_back(name);
        }
    }
}

fn safe_text(line: &str) -> String {
    let mut cleaned = String::with_capacity(line.len().min(256));
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if !ch.is_control() {
            cleaned.push(ch);
            if cleaned.chars().count() >= 256 {
                break;
            }
        }
    }
    cleaned
}

fn clean_diagnostics(mut output: CommandOutput) -> CommandOutput {
    if output.exit_code != 0 {
        output.stderr = output
            .stderr
            .lines()
            .map(safe_text)
            .collect::<Vec<_>>()
            .join("\n");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_tracks_downloads_and_package_completion() {
        let mut progress = Progress::default();
        assert!(progress.update(
            "Get:1 http://archive.ubuntu.com/ubuntu noble/main amd64 nano amd64 7.2 [282 kB]"
        ));
        assert!(progress.update("dlstatus:1:39.0308:Retrieving file 1 of 2"));
        assert_eq!(progress.metric, Some(("Downloading", 39)));
        assert_eq!(progress.activity, "Downloading nano");

        assert!(progress.update("pmstatus:nano:58.8235:Configuring nano (amd64)"));
        assert!(progress.completed.is_empty());
        assert!(progress.update("pmstatus:nano:amd64:70.5882:Installed nano (amd64)"));
        assert_eq!(progress.metric, Some(("Installing", 70)));
        assert_eq!(progress.recent, ["nano"]);

        assert!(progress.update("(1/2) Installing jq (1.8.1-r0)"));
        assert!(progress.update("(2/2) Installing curl (8.17.0-r1)"));
        assert_eq!(progress.metric, Some(("Installing", 50)));
        assert_eq!(progress.recent, ["nano", "jq"]);
        assert!(progress.update("OK: 12 MiB in 22 packages"));
        assert_eq!(progress.recent, ["nano", "jq", "curl"]);
        assert!(progress.update("COMMIT localhost/phub-catalog"));
        assert_eq!(progress.metric, None);
    }

    #[test]
    fn pacman_reports_progress_without_a_tty() {
        let mut progress = Progress::default();
        assert!(progress.update(":: Synchronizing package databases..."));
        assert_eq!(progress.activity, "Synchronizing package databases...");
        assert!(progress.update(" git-2.56.1-1-x86_64 downloading..."));
        assert_eq!(progress.activity, "Downloading git-2.56.1-1-x86_64");
        assert_eq!(progress.metric, None);
        assert!(progress.update("checking keyring..."));
        assert!(progress.update("upgrading glibc..."));
        assert_eq!(progress.activity, "Upgrading glibc");
        assert!(progress.update("installing git..."));
        assert_eq!(progress.recent, ["glibc"]);
        assert!(progress.update(":: Running post-transaction hooks..."));
        assert_eq!(progress.recent, ["glibc", "git"]);
    }

    #[test]
    fn safe_text_strips_ansi_csi_and_osc_sequences() {
        assert_eq!(
            safe_text("\x1b[32mInstalling\x1b[0m \x1b]0;title\x07pkg\x1b]7;x\x1b\\"),
            "Installing pkg"
        );
    }
}
