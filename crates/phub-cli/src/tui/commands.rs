//! Run the same commands exposed by the host CLI in a dashboard terminal.

use anyhow::{Context, Result, bail};
use clap::CommandFactory;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph},
};

use super::{
    BACKGROUND, SECONDARY, SELECTION, SURFACE, TEXT, WARNING,
    form::Field,
    state::{clamp_list_state, select_first_clamped, select_next_clamped, select_previous_clamped},
};
use crate::Cli;

const BLOCKED_SUBCOMMANDS: &[&str] = &[
    "tui",
    "mcp",
    "lsp-stdio",
    "dashboard-shell",
    "dashboard-app",
];

pub(super) struct Palette {
    field: Field,
    commands: clap::Command,
    selection: ListState,
    pub(super) error: Option<String>,
}

impl Palette {
    pub(super) fn new() -> Self {
        let mut commands = Cli::command();
        commands.build();
        Self {
            field: Field::default(),
            commands,
            selection: ListState::default().with_selected(Some(0)),
            error: None,
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        let text = text.replace(['\r', '\n', '\t'], " ");
        self.field.insert(&text);
        let count = self.matches().count();
        select_first_clamped(&mut self.selection, count);
        self.error = None;
    }

    pub(super) fn key(
        &mut self,
        key: KeyEvent,
        project: Option<&str>,
    ) -> Result<Option<Vec<String>>> {
        self.error = None;
        let match_count = self.matches().count();
        match key.code {
            KeyCode::Enter if !self.field.value.trim().is_empty() => {
                let mut args = shell_words::split(&self.field.value)
                    .context("Close the quote or escape before running the command")?;
                if args.first().is_some_and(|value| value == "phub") {
                    args.remove(0);
                }
                if args.is_empty() || args.first().is_some_and(|value| value.is_empty()) {
                    bail!("Enter a subcommand to run.");
                }
                if let Some(subcommand) = args
                    .iter()
                    .find(|arg| !arg.starts_with('-'))
                    .map(String::as_str)
                    && BLOCKED_SUBCOMMANDS.contains(&subcommand)
                {
                    bail!(
                        "Cannot run interactive or stdio command '{subcommand}' inside the dashboard."
                    );
                }
                return Ok(Some(args));
            }
            KeyCode::Up => select_previous_clamped(&mut self.selection, match_count),
            KeyCode::Down => select_next_clamped(&mut self.selection, match_count),
            KeyCode::Insert => {
                if let Some(project) = project {
                    if self.field.value[..self.field.cursor]
                        .chars()
                        .next_back()
                        .is_some_and(|c| !c.is_whitespace())
                    {
                        self.field.insert(" ");
                    }
                    self.field.insert(project);
                    if self.field.value[self.field.cursor..]
                        .chars()
                        .next()
                        .is_some_and(|c| !c.is_whitespace())
                    {
                        self.field.insert(" ");
                    }
                }
            }
            KeyCode::Enter | KeyCode::Tab | KeyCode::F(1) => {
                let name = self
                    .matches()
                    .nth(self.selection.selected().unwrap_or(0))
                    .map(|cmd| cmd.get_name().to_owned());
                if let Some(name) = name {
                    if key.code == KeyCode::F(1) {
                        return Ok(Some(vec![name, "--help".into()]));
                    }
                    if !self.command_text().contains(char::is_whitespace) {
                        self.field = Field::default();
                        self.field.insert(&format!("{name} "));
                        let count = self.matches().count();
                        select_first_clamped(&mut self.selection, count);
                    }
                }
            }
            _ => {
                self.field.key(key);
                let count = self.matches().count();
                select_first_clamped(&mut self.selection, count);
            }
        }
        Ok(None)
    }

    fn command_text(&self) -> &str {
        let field = self.field.value.trim_start();
        field.strip_prefix("phub ").unwrap_or(field).trim_start()
    }

    fn matches(&self) -> impl Iterator<Item = &clap::Command> {
        let prefix = self.command_text().split_whitespace().next().unwrap_or("");
        self.commands
            .get_subcommands()
            .filter(move |cmd| !cmd.is_hide_set() && cmd.get_name().starts_with(prefix))
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.is_empty() {
            return;
        }
        let base = Style::default().fg(TEXT).bg(BACKGROUND);
        let [title, input, body, error, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(u16::from(self.error.is_some())),
            Constraint::Length(2.min(area.height.saturating_sub(2))),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(" ProjectHub commands")
                .style(base.bg(SURFACE).add_modifier(Modifier::BOLD)),
            title,
        );
        frame.render_widget(Paragraph::new("phub ").style(base.fg(SELECTION)), input);
        let prefix_width = 5.min(input.width);
        let input = Rect::new(
            input.x + prefix_width,
            input.y,
            input.width.saturating_sub(prefix_width),
            input.height,
        );
        if input.width > 0 && input.height > 0 {
            let cursor = Line::raw(&self.field.value[..self.field.cursor]).width();
            let offset = cursor.saturating_sub(usize::from(input.width.saturating_sub(1)));
            frame.render_widget(
                Paragraph::new(self.field.value.as_str())
                    .style(base)
                    .scroll((0, u16::try_from(offset).unwrap_or(u16::MAX))),
                input,
            );
            let cursor_x = (input.x
                + u16::try_from(cursor.saturating_sub(offset)).unwrap_or(u16::MAX))
            .min(input.right().saturating_sub(1));
            frame.set_cursor_position(Position::new(cursor_x, input.y));
        }

        let rows: Vec<_> = self
            .matches()
            .map(|cmd| {
                let about = cmd.get_about().map(ToString::to_string).unwrap_or_default();
                ListItem::new(format!("{:<14} {about}", cmd.get_name()))
            })
            .collect();
        clamp_list_state(&mut self.selection, rows.len());
        frame.render_stateful_widget(
            List::new(rows)
                .style(base)
                .highlight_symbol("› ")
                .highlight_style(
                    base.fg(BACKGROUND)
                        .bg(SELECTION)
                        .add_modifier(Modifier::BOLD),
                ),
            body,
            &mut self.selection,
        );
        if let Some(message) = &self.error {
            frame.render_widget(
                Paragraph::new(message.as_str()).style(base.fg(WARNING)),
                error,
            );
        }
        let hints = if area.width >= 41 {
            "Tab Complete  Insert Project  F1 Help\nEnter Run  Esc Back"
        } else {
            "Tab Complete  F1 Help\nEnter Run  Esc Back"
        };
        frame.render_widget(Paragraph::new(hints).style(base.fg(SECONDARY)), footer);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn command_palette_passes_quoted_arguments_without_shell_evaluation() {
        let mut palette = Palette::new();
        palette.paste(r#"phub run demo -- printf "two words" "$(false)""#);
        let args = palette.key(KeyCode::Enter.into(), None).unwrap().unwrap();
        assert_eq!(
            args,
            ["run", "demo", "--", "printf", "two words", "$(false)"]
        );
        palette.field = Field::default();
        palette.paste(r#"status "unclosed"#);
        assert!(palette.key(KeyCode::Enter.into(), None).is_err());
    }

    #[test]
    fn command_palette_preserves_argument_boundaries_when_editing() {
        let mut palette = Palette::new();
        palette.paste("phub sta");
        palette.key(KeyCode::Tab.into(), None).unwrap();
        assert_eq!(palette.field.value, "status ");
        palette.key(KeyCode::Backspace.into(), None).unwrap();
        palette.key(KeyCode::Insert.into(), Some("demo")).unwrap();
        assert_eq!(palette.field.value, "status demo");
        palette.field = Field::default();
        palette.paste("status\r\ndemo");
        let args = palette.key(KeyCode::Enter.into(), None).unwrap().unwrap();
        assert_eq!(args, ["status", "demo"]);
    }

    #[test]
    fn command_palette_rejects_empty_args_and_nested_interactive_subcommands() {
        for empty in ["phub", "phub   ", r#"phub """#, r#""""#] {
            let mut palette = Palette::new();
            palette.paste(empty);
            assert!(
                palette.key(KeyCode::Enter.into(), None).is_err(),
                "expected empty rejection for {empty:?}"
            );
        }

        for blocked in [
            "tui",
            "phub tui --project demo",
            "mcp",
            "phub -- mcp",
            "lsp-stdio demo -- rust-analyzer",
            "dashboard-shell demo 11111111",
            "dashboard-app demo 11111111 firefox",
        ] {
            let mut palette = Palette::new();
            palette.paste(blocked);
            assert!(
                palette.key(KeyCode::Enter.into(), None).is_err(),
                "expected interactive rejection for {blocked:?}"
            );
        }

        // Non-matching or safe commands are still accepted.
        let mut palette = Palette::new();
        palette.paste("phub --version");
        assert_eq!(
            palette.key(KeyCode::Enter.into(), None).unwrap().unwrap(),
            ["--version"]
        );
    }

    #[test]
    fn command_palette_clamps_selection_during_navigation_and_filtering() {
        let mut palette = Palette::new();
        let total = palette.matches().count();
        assert!(total > 1);
        for _ in 0..=total + 5 {
            palette.key(KeyCode::Down.into(), None).unwrap();
        }
        assert_eq!(palette.selection.selected(), Some(total - 1));

        palette.paste("zzzz-nonexistent");
        assert_eq!(palette.matches().count(), 0);
        assert_eq!(palette.selection.selected(), None);
        palette.key(KeyCode::Down.into(), None).unwrap();
        palette.key(KeyCode::Up.into(), None).unwrap();
        assert_eq!(palette.selection.selected(), None);
    }

    #[test]
    fn command_palette_renders_at_minimum_size_without_panicking() {
        let mut palette = Palette::new();
        palette.error = Some("Enter a subcommand to run.".into());
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        terminal
            .draw(|frame| palette.render(frame, frame.area()))
            .unwrap();
    }
}
