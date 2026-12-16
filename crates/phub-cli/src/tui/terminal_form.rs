//! Terminal and root access settings saved during registration.

use anyhow::{Result, bail};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use projecthub_core::{
    lifecycle::Hub,
    registry::ProjectEntry,
    terminal::{Emulator, Shell, TerminalPreferences},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use zeroize::{Zeroize, Zeroizing};

use super::{BACKGROUND, SECONDARY, SELECTION, SURFACE, TEXT, WARNING};

const MAX_PASSWORD_BYTES: usize = 255;

const EMULATORS: &[(Emulator, &str)] = &[
    (Emulator::Integrated, "Integrated"),
    (Emulator::Foot, "Foot"),
    (Emulator::Kitty, "Kitty"),
];
const SHELLS: &[(Shell, &str)] = &[
    (Shell::Auto, "Auto"),
    (Shell::Bash, "Bash"),
    (Shell::Fish, "Fish"),
    (Shell::Sh, "POSIX sh"),
];

pub(super) struct TerminalForm {
    original: TerminalPreferences,
    emulator: usize,
    shell: usize,
    initial_protected: bool,
    protected: bool,
    field: usize,
    password: Zeroizing<String>,
    confirm: Zeroizing<String>,
}

fn empty_secret() -> Zeroizing<String> {
    Zeroizing::new(String::with_capacity(MAX_PASSWORD_BYTES))
}

fn pop_secret_char(field: &mut Zeroizing<String>) {
    let Some((new_len, _)) = field.char_indices().next_back() else {
        return;
    };
    let mut updated = empty_secret();
    updated.push_str(&field[..new_len]);
    // Zeroize the entire old plaintext buffer before dropping so the popped character does not linger.
    field.zeroize();
    *field = updated;
}

impl TerminalForm {
    pub(super) fn open(hub: &Hub, entry: Option<&ProjectEntry>) -> Result<Self> {
        let (original, protected) = match entry {
            Some(entry) => (
                hub.terminal_preferences(entry)?,
                hub.has_root_password(entry)?,
            ),
            None => (TerminalPreferences::default(), false),
        };
        Ok(Self {
            original,
            emulator: EMULATORS
                .iter()
                .position(|&(value, _)| value == original.emulator)
                .unwrap_or(0),
            shell: SHELLS
                .iter()
                .position(|&(value, _)| value == original.shell)
                .unwrap_or(0),
            initial_protected: protected,
            protected,
            field: 0,
            password: empty_secret(),
            confirm: empty_secret(),
        })
    }

    fn password_field(&mut self) -> Option<&mut Zeroizing<String>> {
        match self.field {
            3 if self.protected => Some(&mut self.password),
            4 if self.protected => Some(&mut self.confirm),
            _ => None,
        }
    }

    pub(super) fn paste(&mut self, text: Zeroizing<String>) -> Result<()> {
        let Some(field) = self.password_field() else {
            if self.protected {
                bail!("Move to Password or Confirm before pasting.");
            }
            bail!("Enable Password root access before pasting a password.");
        };
        if text.chars().any(char::is_control) {
            bail!("Password paste cannot contain control characters or newlines.");
        }
        if field.len().saturating_add(text.len()) > MAX_PASSWORD_BYTES {
            bail!("Password exceeds {MAX_PASSWORD_BYTES} bytes.");
        }
        field.push_str(&text);
        Ok(())
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        let count = if self.protected { 6 } else { 4 };
        match key.code {
            KeyCode::Enter if self.field + 1 == count => return true,
            KeyCode::Tab | KeyCode::Down | KeyCode::Enter => self.field = (self.field + 1) % count,
            KeyCode::BackTab | KeyCode::Up => self.field = (self.field + count - 1) % count,
            KeyCode::Left | KeyCode::Right if self.field < 2 => {
                let (choice, count) = if self.field == 0 {
                    (&mut self.emulator, EMULATORS.len())
                } else {
                    (&mut self.shell, SHELLS.len())
                };
                let step = if key.code == KeyCode::Right {
                    1
                } else {
                    count - 1
                };
                *choice = (*choice + step) % count;
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if self.field == 2 => {
                self.protected = !self.protected;
                if !self.protected {
                    self.password.zeroize();
                    self.confirm.zeroize();
                }
            }
            other => {
                if let Some(field) = self.password_field() {
                    match other {
                        KeyCode::Backspace => pop_secret_char(field),
                        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                            field.zeroize()
                        }
                        KeyCode::Char(c)
                            if !c.is_control()
                                && !key
                                    .modifiers
                                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                                && field.len().saturating_add(c.len_utf8())
                                    <= MAX_PASSWORD_BYTES =>
                        {
                            field.push(c)
                        }
                        _ => {}
                    }
                }
            }
        }
        false
    }

    pub(super) fn validate(&self) -> Result<()> {
        if self.protected {
            if self.password.is_empty() && !self.initial_protected {
                bail!("Enter a root password.");
            }
            if *self.password != *self.confirm {
                bail!("Root passwords do not match.");
            }
        }
        Ok(())
    }

    pub(super) fn persist(&mut self, hub: &Hub, entry: &ProjectEntry) -> Result<()> {
        self.validate()?;
        if self.protected && !self.password.is_empty() {
            hub.set_root_password(entry, Some(&self.password))?;
            self.initial_protected = true;
            self.password.zeroize();
            self.confirm.zeroize();
        } else if !self.protected && self.initial_protected {
            hub.set_root_password(entry, None)?;
            self.initial_protected = false;
        }
        let (emulator, _) = EMULATORS[self.emulator];
        let (shell, _) = SHELLS[self.shell];
        let emulator = (emulator != self.original.emulator).then_some(emulator);
        let shell = (shell != self.original.shell).then_some(shell);
        if emulator.is_some() || shell.is_some() {
            self.original = hub.set_terminal_preferences(entry, emulator, shell)?;
        }
        Ok(())
    }

    pub(super) fn render(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        title: &str,
        error: Option<&str>,
    ) {
        if area.is_empty() {
            return;
        }
        let base = Style::default().bg(BACKGROUND).fg(TEXT);
        let accent = base.fg(SELECTION).add_modifier(Modifier::BOLD);
        let muted = base.fg(SECONDARY);
        let colored = |index| if index == self.field { accent } else { base };
        let root = if self.protected {
            "Password"
        } else {
            "Passwordless"
        };
        let mut fields = vec![
            Line::styled(
                format!("Terminal ‹ {} ›", EMULATORS[self.emulator].1),
                colored(0),
            ),
            Line::styled(format!("Shell    ‹ {} ›", SHELLS[self.shell].1), colored(1)),
            Line::styled(format!("Root     ‹ {root} ›"), colored(2)),
        ];
        if self.protected {
            for (index, label, secret) in [
                (3, "Password ", &self.password),
                (4, "Confirm  ", &self.confirm),
            ] {
                let value = if index == 3 && self.initial_protected && secret.is_empty() {
                    "Keep current".to_owned()
                } else {
                    "•".repeat(
                        secret
                            .chars()
                            .count()
                            .min(usize::from(area.width.saturating_sub(10))),
                    )
                };
                fields.push(Line::from(vec![
                    Span::styled(label, colored(index)),
                    Span::styled(value, base),
                ]));
            }
        }
        fields.push(Line::styled("[Enter] Save", colored(fields.len())));
        let note = error.unwrap_or("Use phub sudo inside a project shell.");
        let note_style = if error.is_some() {
            base.fg(WARNING)
        } else {
            muted
        };
        let note_widget = Paragraph::new(note)
            .style(note_style)
            .wrap(Wrap { trim: true });
        let note_rows = u16::try_from(note_widget.line_count(area.width))
            .unwrap_or(u16::MAX)
            .min(area.height.saturating_sub(3));
        let [heading, body, status, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(note_rows),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(title).style(accent.bg(SURFACE)), heading);
        let first = (self.field + 1).saturating_sub(usize::from(body.height));
        if body.height > 0
            && body.width > 9
            && self.protected
            && matches!(self.field, 3 | 4)
            && self.field >= first
            && (self.field - first) < usize::from(body.height)
        {
            let secret = if self.field == 3 {
                &self.password
            } else {
                &self.confirm
            };
            let index = secret
                .chars()
                .count()
                .min(usize::from(body.width.saturating_sub(10)));
            let cursor_x = (body.x + 9 + index as u16).min(body.right().saturating_sub(1));
            frame.set_cursor_position(Position::new(
                cursor_x,
                body.y + (self.field - first) as u16,
            ));
        }
        frame.render_widget(
            Paragraph::new(fields.into_iter().skip(first).collect::<Vec<_>>()),
            body,
        );
        frame.render_widget(note_widget, status);
        let hint = if area.width >= 36 {
            "Tab Next  ←→ Choose  Esc Back"
        } else {
            "Tab Next  Esc Back"
        };
        frame.render_widget(Paragraph::new(hint).style(muted), footer);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn open_test_form() -> (TerminalForm, crate::tui::tests::TestDir) {
        let dir = crate::tui::tests::TestDir::new("terminal-form");
        let hub = Hub::with_runner(
            projecthub_core::runner::SystemRunner,
            dir.path(),
            &dir.path().join("data"),
        )
        .unwrap();
        (TerminalForm::open(&hub, None).unwrap(), dir)
    }

    #[test]
    fn paste_gives_feedback_when_blocked_invalid_or_oversized() {
        let (mut form, _dir) = open_test_form();
        assert!(form.paste(Zeroizing::new("secret".into())).is_err());

        form.field = 2;
        form.key(KeyCode::Char(' ').into());
        assert!(form.protected);
        assert!(form.paste(Zeroizing::new("secret".into())).is_err());

        form.field = 3;
        assert!(form.paste(Zeroizing::new("bad\npass".into())).is_err());
        assert!(form.paste(Zeroizing::new("x".repeat(256))).is_err());

        form.paste(Zeroizing::new("good-pass".into())).unwrap();
        assert_eq!(&*form.password, "good-pass");
    }

    #[test]
    fn backspace_zeroizes_and_preserves_preallocated_buffer() {
        let (mut form, _dir) = open_test_form();
        form.protected = true;
        form.field = 3;
        let initial_ptr = form.password.as_ptr();
        form.paste(Zeroizing::new("abcğ".into())).unwrap();
        assert_eq!(form.password.as_ptr(), initial_ptr);
        assert_eq!(form.password.capacity(), MAX_PASSWORD_BYTES);

        form.key(KeyCode::Backspace.into());
        assert_eq!(&*form.password, "abc");
        assert_eq!(form.password.capacity(), MAX_PASSWORD_BYTES);
        assert_ne!(form.password.as_ptr(), initial_ptr);
    }

    #[test]
    fn terminal_form_renders_at_minimum_size_without_panicking() {
        let (mut form, _dir) = open_test_form();
        form.protected = true;
        form.field = 4;
        let mut terminal = Terminal::new(TestBackend::new(24, 6)).unwrap();
        terminal
            .draw(|frame| {
                form.render(
                    frame,
                    frame.area(),
                    "Terminal and root",
                    Some("Password exceeds 255 bytes."),
                )
            })
            .unwrap();
    }
}
