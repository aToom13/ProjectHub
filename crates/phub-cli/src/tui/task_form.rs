//! Edit a named runtime task without leaving the dashboard.

use anyhow::{Context, Result, bail};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use projecthub_core::tasks::Task;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Paragraph, Wrap},
};

use super::{
    BACKGROUND, SECONDARY, SELECTION, SURFACE, TEXT, WARNING, form::Field, runtime::key_help,
};

const TRIGGERS: &[&str] = &["On start", "Interval", "Daily at", "Hourly at", "On stop"];
const COMMAND_LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Name,
    Trigger,
    Command,
    Time,
    Timezone,
    Save,
}

pub(super) struct TaskForm {
    name: Field,
    command: Field,
    time: Field,
    timezone: Field,
    trigger: usize,
    focus: Row,
    editing: bool,
    pub(super) error: Option<String>,
}

impl TaskForm {
    pub(super) fn open(existing: Option<(&str, Task)>) -> Self {
        let mut form = Self {
            name: Field::default(),
            command: Field::default(),
            time: Field::default(),
            timezone: Field::default(),
            trigger: 0,
            focus: Row::Name,
            editing: existing.is_some(),
            error: None,
        };
        if let Some((name, task)) = existing {
            form.name.insert(name);
            form.focus = Row::Trigger;
            form.command.value = task.command().into();
            form.command.cursor = form.command.value.len();
            let (trigger, time, timezone) = match task {
                Task::Start { .. } => (0, String::new(), String::new()),
                Task::Every { interval, .. } => (1, interval, String::new()),
                Task::Daily { at, timezone, .. } => (2, at, timezone),
                Task::Hourly {
                    minute, timezone, ..
                } => (3, format!("{minute:02}"), timezone),
                Task::Stop {
                    timeout_seconds, ..
                } => (4, timeout_seconds.to_string(), String::new()),
            };
            form.trigger = trigger;
            form.time.insert(&time);
            form.timezone.insert(&timezone);
        }
        form
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if !self.editing {
            rows.push(Row::Name);
        }
        rows.extend([Row::Trigger, Row::Command]);
        if self.trigger != 0 {
            rows.push(Row::Time);
        }
        if matches!(self.trigger, 2 | 3) {
            rows.push(Row::Timezone);
        }
        rows.push(Row::Save);
        rows
    }

    fn input(&mut self) -> Option<&mut Field> {
        match self.focus {
            Row::Name => Some(&mut self.name),
            Row::Time => Some(&mut self.time),
            Row::Timezone => Some(&mut self.timezone),
            Row::Command | Row::Trigger | Row::Save => None,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        self.error = None;
        if self.focus == Row::Command {
            let script = text.replace("\r\n", "\n").replace('\r', "\n");
            let script = shell_block(&script);
            if script
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
            {
                self.error = Some("The command contains unsupported control characters.".into());
            } else {
                self.insert_command(script);
            }
        } else if text.trim_end_matches(['\r', '\n']).contains(['\r', '\n']) {
            self.error = Some("Enter one line in this field.".into());
        } else if let Some(field) = self.input() {
            field.insert(text.trim_end_matches(['\r', '\n']));
        }
    }

    fn insert_command(&mut self, text: &str) {
        if self.command.value.len().saturating_add(text.len()) > COMMAND_LIMIT {
            self.error = Some("The command exceeds 64 KiB.".into());
            return;
        }
        self.command.value.insert_str(self.command.cursor, text);
        self.command.cursor += text.len();
    }

    fn command_key(&mut self, key: KeyEvent) {
        let field = &mut self.command;
        let (start, end) = line_bounds(field);
        match key.code {
            KeyCode::Enter => self.insert_command("\n"),
            KeyCode::Home if !key.modifiers.contains(KeyModifiers::CONTROL) => field.cursor = start,
            KeyCode::End if !key.modifiers.contains(KeyModifiers::CONTROL) => field.cursor = end,
            KeyCode::Up | KeyCode::Down => {
                let column = field.value[start..field.cursor].chars().count();
                let next = match key.code {
                    KeyCode::Up if start > 0 => {
                        let end = start - 1;
                        let start = field.value[..end].rfind('\n').map_or(0, |at| at + 1);
                        Some((start, end))
                    }
                    KeyCode::Down if end < field.value.len() => {
                        let start = end + 1;
                        let end = field.value[start..]
                            .find('\n')
                            .map_or(field.value.len(), |at| start + at);
                        Some((start, end))
                    }
                    _ => None,
                };
                if let Some((start, end)) = next {
                    field.cursor = field.value[start..end]
                        .char_indices()
                        .nth(column)
                        .map_or(end, |(at, _)| start + at);
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                field.value.drain(start..field.cursor);
                field.cursor = start;
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert_command(ch.encode_utf8(&mut [0; 4]));
            }
            _ => field.key(key),
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Result<Option<(String, Task)>> {
        self.error = None;
        if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return self.task().map(Some);
        }
        if self.focus == Row::Command && !matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            self.command_key(key);
            return Ok(None);
        }
        let rows = self.rows();
        let index = rows.iter().position(|&row| row == self.focus).unwrap_or(0);
        match key.code {
            KeyCode::Enter if self.focus == Row::Save => return self.task().map(Some),
            KeyCode::Enter | KeyCode::Down | KeyCode::Tab => {
                self.focus = rows[(index + 1) % rows.len()]
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.focus = rows[(index + rows.len() - 1) % rows.len()]
            }
            KeyCode::Left | KeyCode::Right if self.focus == Row::Trigger => {
                let direction = if key.code == KeyCode::Right {
                    1
                } else {
                    TRIGGERS.len() - 1
                };
                self.trigger = (self.trigger + direction) % TRIGGERS.len();
                self.time = Field::default();
            }
            _ => {
                if let Some(field) = self.input() {
                    field.key(key);
                }
            }
        }
        Ok(None)
    }

    fn task(&self) -> Result<(String, Task)> {
        let command = self.command.value.clone();
        validate_shell_syntax(&command)?;
        let time = self.time.value.trim();
        let timezone = if self.timezone.value.trim().is_empty() {
            "UTC".into()
        } else {
            self.timezone.value.trim().into()
        };
        let task = match self.trigger {
            0 => Task::Start { command },
            1 => Task::Every {
                command,
                interval: time.into(),
            },
            2 => Task::Daily {
                command,
                timezone,
                at: time.into(),
            },
            3 => Task::Hourly {
                command,
                timezone,
                minute: if time.is_empty() {
                    0
                } else {
                    time.parse().context("Enter a minute from 0 to 59")?
                },
            },
            _ => Task::Stop {
                command,
                timeout_seconds: if time.is_empty() {
                    15
                } else {
                    time.parse().context("Enter a timeout in seconds")?
                },
            },
        };
        Ok((self.name.value.trim().to_owned(), task))
    }

    pub(super) fn render(&self, frame: &mut Frame<'_>, area: Rect, project: &str) {
        let base = Style::default().fg(TEXT).bg(BACKGROUND);
        let heading = base.add_modifier(Modifier::BOLD);
        let muted = base.fg(SECONDARY);
        let inset = u16::from(area.width >= 42) * 2;
        let area = area.inner(Margin::new(inset, 0));
        if area.is_empty() {
            return;
        }
        let body_width = area.width.min(92);
        let rows = self.rows();
        let note = Paragraph::new(self.error.as_deref().unwrap_or(match self.trigger {
            0 => "Starts in the background after setup.",
            1 => "Runs at a fixed interval while the container is running.",
            2 => "Runs at a local time each day. Enter the time as HH:MM.",
            3 => "Runs at this minute of every hour. Enter 00–59.",
            _ => "Runs during graceful shutdown. Set a timeout in seconds.",
        }))
        .style(if self.error.is_some() {
            base.fg(WARNING)
        } else {
            muted
        })
        .wrap(Wrap { trim: true });
        let keys: &[(&str, &str)] = match self.focus {
            Row::Trigger => &[
                ("←→", "Trigger"),
                ("Tab", "Next field"),
                ("Ctrl+S", "Save"),
                ("Esc", "Back"),
            ],
            Row::Command => &[
                ("Enter", "New line"),
                ("Tab", "Next field"),
                ("Ctrl+S", "Save"),
                ("Esc", "Back"),
            ],
            _ => &[("Tab", "Next field"), ("Ctrl+S", "Save"), ("Esc", "Back")],
        };
        let footer = Paragraph::new(key_help(keys)).wrap(Wrap { trim: true });
        let footer_rows =
            (footer.line_count(area.width).min(3) as u16).min(area.height.saturating_sub(3));
        let note_rows = (note.line_count(body_width).min(3) as u16)
            .min(area.height.saturating_sub(3 + footer_rows));
        let gap = u16::from(area.height >= 15);
        let available = area
            .height
            .saturating_sub(2 + gap + note_rows + footer_rows);
        let command_height = if self.focus == Row::Command {
            available
                .saturating_sub(rows.len().saturating_sub(1) as u16)
                .clamp(1, 8)
        } else {
            1
        };
        let [title, _, body, hint, _, help] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(gap),
            Constraint::Length(available.min(rows.len().saturating_sub(1) as u16 + command_height)),
            Constraint::Length(note_rows),
            Constraint::Min(0),
            Constraint::Length(footer_rows),
        ])
        .areas(area);
        let title_text = if self.editing {
            format!("Edit task / {}", self.name.value)
        } else {
            "New task".into()
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(project, muted.bg(SURFACE)),
                Line::styled(title_text, heading.bg(SURFACE)),
            ])
            .style(base.bg(SURFACE)),
            title,
        );
        let selected = rows.iter().position(|&row| row == self.focus).unwrap_or(0);
        let first = (selected + 1).saturating_sub(usize::from(body.height));
        let mut y = body.y;
        for &row in rows.iter().skip(first) {
            if y >= body.bottom() {
                break;
            }
            let remaining = body.bottom().saturating_sub(y);
            let row_area = Rect::new(body.x, y, body_width, 1);
            let cmd_rows = command_height.min(remaining);
            y += if row == Row::Command { cmd_rows } else { 1 };
            let focused = row == self.focus;
            let [marker, title, input] = Layout::horizontal([
                Constraint::Length(2),
                Constraint::Length(12.min(body_width.saturating_sub(2))),
                Constraint::Min(1),
            ])
            .areas(row_area);
            if focused && !marker.is_empty() {
                frame.render_widget(Line::styled("▌ ", heading.fg(SELECTION)), marker);
            }
            let label_style = if focused { heading } else { muted };
            let style = base.bg(SURFACE);
            let (label, field, hint) = match row {
                Row::Name => ("Task name", &self.name, "e.g. router"),
                Row::Command => {
                    frame.render_widget(Line::styled("Command", label_style), title);
                    self.render_command(
                        frame,
                        Rect::new(input.x, input.y, input.width, cmd_rows),
                        style,
                    );
                    continue;
                }
                Row::Time => match self.trigger {
                    1 => ("Interval", &self.time, "15m"),
                    2 => ("Time", &self.time, "13:00"),
                    3 => ("Minute", &self.time, "00"),
                    _ => ("Timeout (s)", &self.time, "15"),
                },
                Row::Timezone => ("Time zone", &self.timezone, "UTC"),
                Row::Trigger => {
                    frame.render_widget(Line::styled("Trigger", label_style), title);
                    frame.render_widget(
                        Paragraph::new(format!("‹ {} ›", TRIGGERS[self.trigger])).style(style),
                        input,
                    );
                    continue;
                }
                Row::Save => {
                    let button = Rect::new(
                        title.x,
                        title.y,
                        row_area.width.saturating_sub(2).min(16),
                        1,
                    );
                    let style = if focused {
                        heading.fg(BACKGROUND).bg(SELECTION)
                    } else {
                        style
                    };
                    frame.render_widget(Paragraph::new(" Save task ↵ ").style(style), button);
                    continue;
                }
            };
            frame.render_widget(Paragraph::new(label).style(label_style), title);
            if input.is_empty() {
                continue;
            }
            let shown: String = field
                .value
                .chars()
                .map(|c| if c.is_control() { '␤' } else { c })
                .collect();
            let cursor = Line::raw(
                field.value[..field.cursor]
                    .chars()
                    .map(|c| if c.is_control() { '␤' } else { c })
                    .collect::<String>(),
            )
            .width();
            let offset = if focused {
                cursor.saturating_sub(usize::from(input.width.saturating_sub(1)))
            } else {
                0
            };
            let (text, style) = if shown.is_empty() {
                (hint, style.fg(SECONDARY))
            } else {
                (shown.as_str(), style)
            };
            frame.render_widget(
                Paragraph::new(text)
                    .style(style)
                    .scroll((0, u16::try_from(offset).unwrap_or(u16::MAX))),
                input,
            );
            if focused && input.width > 0 && input.height > 0 {
                let cursor_x = (input.x
                    + u16::try_from(cursor.saturating_sub(offset)).unwrap_or(u16::MAX))
                .min(input.right().saturating_sub(1));
                frame.set_cursor_position(Position::new(cursor_x, input.y));
            }
        }
        frame.render_widget(note, Rect::new(hint.x, hint.y, body_width, hint.height));
        frame.render_widget(footer, help);
    }

    fn render_command(&self, frame: &mut Frame<'_>, area: Rect, style: Style) {
        if area.is_empty() {
            return;
        }
        let (start, _) = line_bounds(&self.command);
        let prefix = &self.command.value[..self.command.cursor];
        let cursor_line = prefix.bytes().filter(|&byte| byte == b'\n').count();
        let cursor_column = Line::raw(display_shell_line(
            &self.command.value[start..self.command.cursor],
        ))
        .width();
        let focused = self.focus == Row::Command;
        let first = if focused {
            cursor_line.saturating_sub(usize::from(area.height.saturating_sub(1)))
        } else {
            0
        };
        frame.render_widget(Paragraph::new("").style(style), area);
        for (index, line) in self
            .command
            .value
            .split('\n')
            .enumerate()
            .skip(first)
            .take(usize::from(area.height))
        {
            let y = area.y + (index - first) as u16;
            let row = Rect::new(area.x, y, area.width, 1);
            let at_cursor = focused && index == cursor_line;
            let offset = if at_cursor {
                cursor_column.saturating_sub(usize::from(area.width.saturating_sub(1)))
            } else {
                0
            };
            let text = if self.command.value.is_empty() {
                Paragraph::new("Shell command").style(style.fg(SECONDARY))
            } else {
                Paragraph::new(display_shell_line(line)).style(style)
            };
            frame.render_widget(
                text.scroll((0, u16::try_from(offset).unwrap_or(u16::MAX))),
                row,
            );
            if at_cursor && area.width > 0 {
                let cursor_x = (area.x
                    + u16::try_from(cursor_column.saturating_sub(offset)).unwrap_or(u16::MAX))
                .min(area.right().saturating_sub(1));
                frame.set_cursor_position(Position::new(cursor_x, y));
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellFrame {
    DoubleQuote,
    CommandSubst { paren_depth: usize },
    Backtick,
    BraceExpand,
}

/// Validate POSIX shell quoting, expansions, and heredocs without spawning `/bin/sh`.
pub(super) fn validate_shell_syntax(command: &str) -> Result<()> {
    if command.trim().is_empty() {
        bail!("Enter a command.");
    }
    if command.contains('\0') {
        bail!("The command contains NUL bytes.");
    }

    let bytes = command.as_bytes();
    let mut i = 0usize;
    let mut stack = Vec::<ShellFrame>::new();
    let mut pending_heredocs = Vec::<(String, bool)>::new();
    let mut word_start = true;

    while i < bytes.len() {
        let in_double_quote = stack.last() == Some(&ShellFrame::DoubleQuote);
        let in_backtick = stack.last() == Some(&ShellFrame::Backtick);
        let in_brace = stack.last() == Some(&ShellFrame::BraceExpand);

        if in_double_quote {
            match bytes[i] {
                b'\\' => {
                    i = (i + 2).min(bytes.len());
                }
                b'"' => {
                    stack.pop();
                    i += 1;
                }
                b'$' if bytes.get(i + 1) == Some(&b'(') => {
                    stack.push(ShellFrame::CommandSubst { paren_depth: 0 });
                    word_start = true;
                    i += 2;
                }
                b'$' if bytes.get(i + 1) == Some(&b'{') => {
                    stack.push(ShellFrame::BraceExpand);
                    word_start = false;
                    i += 2;
                }
                b'`' => {
                    stack.push(ShellFrame::Backtick);
                    word_start = true;
                    i += 1;
                }
                _ => i += 1,
            }
            continue;
        }

        if in_backtick {
            match bytes[i] {
                b'\\' => i = (i + 2).min(bytes.len()),
                b'`' => {
                    stack.pop();
                    i += 1;
                    word_start = false;
                }
                _ => i += 1,
            }
            continue;
        }

        match bytes[i] {
            b'\\' => {
                i = (i + 2).min(bytes.len());
                word_start = false;
            }
            b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                if i >= bytes.len() {
                    bail!("Unclosed single quote in command.");
                }
                i += 1;
                word_start = false;
            }
            b'"' => {
                stack.push(ShellFrame::DoubleQuote);
                i += 1;
                word_start = false;
            }
            b'`' => {
                stack.push(ShellFrame::Backtick);
                i += 1;
                word_start = true;
            }
            b'#' if word_start && !in_brace => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'$' if bytes.get(i + 1) == Some(&b'(') => {
                stack.push(ShellFrame::CommandSubst { paren_depth: 0 });
                i += 2;
                word_start = true;
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                stack.push(ShellFrame::BraceExpand);
                i += 2;
                word_start = false;
            }
            b'(' => {
                if let Some(ShellFrame::CommandSubst { paren_depth }) = stack.last_mut() {
                    *paren_depth += 1;
                }
                i += 1;
                word_start = true;
            }
            b')' => {
                if let Some(ShellFrame::CommandSubst { paren_depth }) = stack.last_mut() {
                    if *paren_depth > 0 {
                        *paren_depth -= 1;
                    } else {
                        stack.pop();
                    }
                }
                i += 1;
                word_start = false;
            }
            b'}' if in_brace => {
                stack.pop();
                i += 1;
                word_start = false;
            }
            b'<' if bytes.get(i + 1) == Some(&b'<') => {
                if bytes.get(i + 2) == Some(&b'<') {
                    i += 3;
                    word_start = true;
                    continue;
                }
                i += 2;
                let strip_tabs = bytes.get(i) == Some(&b'-');
                if strip_tabs {
                    i += 1;
                }
                while matches!(bytes.get(i), Some(b' ' | b'\t')) {
                    i += 1;
                }
                let (delim, next_i) = parse_heredoc_delim(command, i)?;
                if !delim.is_empty() {
                    pending_heredocs.push((delim, strip_tabs));
                }
                i = next_i;
                word_start = false;
            }
            b'\n' => {
                i += 1;
                word_start = true;
                if !pending_heredocs.is_empty() {
                    for (delim, strip_tabs) in pending_heredocs.drain(..) {
                        i = consume_heredoc(command, i, &delim, strip_tabs)?;
                    }
                }
            }
            b' ' | b'\t' | b';' | b'|' | b'&' | b'{' | b'>' | b'<' => {
                i += 1;
                word_start = true;
            }
            _ => {
                i += 1;
                word_start = false;
            }
        }
    }

    if !pending_heredocs.is_empty() {
        let delim = &pending_heredocs[0].0;
        bail!("Unterminated heredoc (expected '{delim}').");
    }

    match stack.last() {
        Some(ShellFrame::DoubleQuote) => bail!("Unclosed double quote in command."),
        Some(ShellFrame::CommandSubst { .. }) => {
            bail!("Unclosed $(...) command substitution in command.")
        }
        Some(ShellFrame::Backtick) => bail!("Unclosed backtick command substitution in command."),
        Some(ShellFrame::BraceExpand) => {
            bail!("Unclosed ${{...}} parameter expansion in command.")
        }
        None => Ok(()),
    }
}

fn parse_heredoc_delim(command: &str, mut i: usize) -> Result<(String, usize)> {
    let bytes = command.as_bytes();
    let mut delim = String::new();
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')' => break,
            b'\'' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1;
                }
                if i >= bytes.len() {
                    bail!("Unclosed single quote in heredoc delimiter.");
                }
                delim.push_str(&command[start..i]);
                i += 1;
            }
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 1;
                    }
                    let ch = command[i..].chars().next().context("Invalid UTF-8")?;
                    delim.push(ch);
                    i += ch.len_utf8();
                }
                if i >= bytes.len() {
                    bail!("Unclosed double quote in heredoc delimiter.");
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i < bytes.len() {
                    let ch = command[i..].chars().next().context("Invalid UTF-8")?;
                    delim.push(ch);
                    i += ch.len_utf8();
                }
            }
            _ => {
                let ch = command[i..].chars().next().context("Invalid UTF-8")?;
                delim.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    Ok((delim, i))
}

fn consume_heredoc(command: &str, mut i: usize, delim: &str, strip_tabs: bool) -> Result<usize> {
    let rest = &command[i..];
    for line in rest.split_inclusive('\n') {
        i += line.len();
        let trimmed = line.strip_suffix('\n').unwrap_or(line);
        let candidate = if strip_tabs {
            trimmed.trim_start_matches('\t')
        } else {
            trimmed
        };
        if candidate == delim {
            return Ok(i);
        }
    }
    bail!("Unterminated heredoc (expected '{delim}').");
}

fn line_bounds(field: &Field) -> (usize, usize) {
    let start = field.value[..field.cursor]
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let end = field.value[field.cursor..]
        .find('\n')
        .map_or(field.value.len(), |at| field.cursor + at);
    (start, end)
}

fn display_shell_line(line: &str) -> String {
    let mut result = String::with_capacity(line.len());
    for ch in line.chars() {
        match ch {
            '\t' => result.push_str("    "),
            c if c.is_control() => result.push('\u{fffd}'),
            c => result.push(c),
        }
    }
    result
}

fn shell_block(text: &str) -> &str {
    let trimmed = text.trim_matches([' ', '\t', '\n']);
    if let Some((header, body)) = trimmed.split_once('\n')
        && matches!(
            header.trim_end(),
            "```" | "```sh" | "```shell" | "```bash" | "```zsh"
        )
        && let Some(body) = body.strip_suffix("```")
        && (body.is_empty() || body.ends_with('\n'))
    {
        body
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn pasting_shell_blocks_preserves_heredoc_tabs_and_line_endings() {
        let mut form = TaskForm::open(None);
        form.focus = Row::Command;
        form.paste("```sh\r\ncat <<-'EOF'\r\n\tTürkçe\r\n\tEOF\r\n```\r\n");
        form.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        form.paste("true\r\n");
        let (_, task) = form.task().unwrap();
        assert_eq!(task.command(), "cat <<-'EOF'\n\tTürkçe\n\tEOF\n\ntrue\n");
    }

    #[test]
    fn shell_syntax_validation_handles_complex_valid_and_invalid_scripts() {
        for valid in [
            "echo \"hello 'world'\" # don't break on comments",
            "printf '%s\n' \"$(echo \"nested\" && printf '%s' 'ok')\"",
            "val=${FOO:-'default'}\necho \"$((1 + (2 * 3)))\"",
            "case \"$1\" in\n  start) echo 'ok' ;;\n  *) exit 1 ;;\nesac",
            "cat <<EOF\nit's fine inside heredoc\nEOF\necho done",
            "cat <<< \"here-string\"",
        ] {
            assert!(
                validate_shell_syntax(valid).is_ok(),
                "expected valid: {valid}"
            );
        }

        for invalid in [
            "   ",
            "echo 'unclosed",
            "echo \"unclosed",
            "echo \"$(unclosed\"",
            "echo ${UNCLOSED",
            "echo `unclosed",
            "cat <<EOF\nmissing terminator",
        ] {
            assert!(
                validate_shell_syntax(invalid).is_err(),
                "expected invalid: {invalid}"
            );
        }
    }

    #[test]
    fn task_form_renders_at_minimum_size_without_panicking() {
        let mut form = TaskForm::open(None);
        form.focus = Row::Command;
        form.command.insert("echo hello\necho world\necho third");
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), "demo"))
            .unwrap();
    }
}
