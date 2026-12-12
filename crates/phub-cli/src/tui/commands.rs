//! Run the same commands exposed by the host CLI in a dashboard terminal.

use anyhow::{Context, Result};
use clap::CommandFactory;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{List, ListItem, ListState, Paragraph},
};

use super::{BACKGROUND, SECONDARY, SELECTION, SURFACE, TEXT, WARNING, form::Field};
use crate::Cli;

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
        self.selection.select_first();
        self.error = None;
    }

    pub(super) fn key(
        &mut self,
        key: KeyEvent,
        project: Option<&str>,
    ) -> Result<Option<Vec<String>>> {
        self.error = None;
        match key.code {
            KeyCode::Enter if !self.field.value.trim().is_empty() => {
                let mut args = shell_words::split(&self.field.value)
                    .context("Close the quote or escape before running the command")?;
                if args.first().is_some_and(|value| value == "phub") {
                    args.remove(0);
                }
                return Ok(Some(args));
            }
            KeyCode::Up => self.selection.select_previous(),
            KeyCode::Down => self.selection.select_next(),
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
                        self.selection.select_first();
                    }
                }
            }
            _ => {
                self.field.key(key);
                self.selection.select_first();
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
        let base = Style::default().fg(TEXT).bg(BACKGROUND);
        let [title, input, body, error, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(u16::from(self.error.is_some())),
            Constraint::Length(2),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(" ProjectHub commands")
                .style(base.bg(SURFACE).add_modifier(Modifier::BOLD)),
            title,
        );
        frame.render_widget(Paragraph::new("phub ").style(base.fg(SELECTION)), input);
        let input = Rect::new(input.x + 5, input.y, input.width.saturating_sub(5), 1);
        let cursor = Line::raw(&self.field.value[..self.field.cursor]).width();
        let offset = cursor.saturating_sub(usize::from(input.width.saturating_sub(1)));
        frame.render_widget(
            Paragraph::new(self.field.value.as_str())
                .style(base)
                .scroll((0, offset as u16)),
            input,
        );
        frame.set_cursor_position(Position::new(input.x + (cursor - offset) as u16, input.y));

        let rows: Vec<_> = self
            .matches()
            .map(|cmd| {
                let about = cmd.get_about().map(ToString::to_string).unwrap_or_default();
                ListItem::new(format!("{:<14} {about}", cmd.get_name()))
            })
            .collect();
        if let Some(index) = self.selection.selected()
            && index >= rows.len()
        {
            self.selection.select(rows.len().checked_sub(1));
        }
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
}
