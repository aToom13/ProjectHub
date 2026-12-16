//! Reusable text fields, searchable pickers, and form rendering widgets.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};

use super::super::{SECONDARY, SELECTION, SURFACE, TEXT, WARNING, state::clamp_list_state};

#[derive(Default)]
pub(in crate::tui) struct Field {
    pub(in crate::tui) value: String,
    pub(in crate::tui) cursor: usize,
}

impl Field {
    pub(in crate::tui) fn insert(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if self.value.len().saturating_add(text.len()) <= 4096 {
            self.value.insert_str(self.cursor, &text);
            self.cursor += text.len();
        }
    }

    pub(in crate::tui) fn key(&mut self, key: KeyEvent) {
        let before = self.value[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        let after = self.cursor
            + self.value[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        match key.code {
            KeyCode::Left => self.cursor = before,
            KeyCode::Right => self.cursor = after,
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.value.len(),
            KeyCode::Backspace => {
                self.value.drain(before..self.cursor);
                self.cursor = before;
            }
            KeyCode::Delete => {
                self.value.drain(self.cursor..after);
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.value.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert(c.encode_utf8(&mut [0; 4]));
            }
            _ => {}
        }
    }
}

#[derive(Default)]
pub(super) struct Picker {
    pub(super) filter: usize,
    pub(super) search: Field,
    pub(super) searching: bool,
    pub(super) list: ListState,
}

impl Picker {
    pub(super) fn selected(&self) -> usize {
        self.list.selected().unwrap_or(0)
    }

    pub(super) fn select(&mut self, index: usize) {
        self.list.select(Some(index));
    }

    pub(super) fn reset(&mut self) {
        self.list = ListState::default().with_selected(Some(0));
    }

    pub(super) fn clamp(&mut self, count: usize) {
        clamp_list_state(&mut self.list, count);
    }

    pub(super) fn key(&mut self, key: KeyEvent, count: usize, filters: usize) -> bool {
        if self.searching {
            match key.code {
                KeyCode::Enter | KeyCode::Tab => self.searching = false,
                _ => {
                    self.search.key(key);
                    self.reset();
                }
            }
            return true;
        }
        let index = self.selected();
        let last = count.saturating_sub(1);
        match key.code {
            KeyCode::Char('/') => self.searching = true,
            KeyCode::Char('x') => {
                self.search = Field::default();
                self.reset();
            }
            KeyCode::Left | KeyCode::Right => {
                let direction = if key.code == KeyCode::Right {
                    1
                } else {
                    filters - 1
                };
                self.filter = (self.filter + direction) % filters;
                self.reset();
            }
            KeyCode::Up => {
                if count == 0 {
                    self.list.select(None);
                } else {
                    self.select(index.min(last).saturating_sub(1));
                }
            }
            KeyCode::Down => {
                if count == 0 {
                    self.list.select(None);
                } else {
                    self.select((index + 1).min(last));
                }
            }
            KeyCode::PageUp => {
                if count == 0 {
                    self.list.select(None);
                } else {
                    self.select(index.min(last).saturating_sub(5));
                }
            }
            KeyCode::PageDown => {
                if count == 0 {
                    self.list.select(None);
                } else {
                    self.select((index + 5).min(last));
                }
            }
            KeyCode::Home => {
                self.list.select((count > 0).then_some(0));
            }
            KeyCode::End => {
                self.list.select(count.checked_sub(1));
            }
            _ => return false,
        }
        true
    }
}

pub(in crate::tui) fn base() -> Style {
    Style::default().fg(TEXT)
}

pub(in crate::tui) fn muted() -> Style {
    base().fg(SECONDARY)
}

pub(in crate::tui) fn active() -> Style {
    base().fg(SELECTION).add_modifier(Modifier::BOLD)
}

pub(super) fn render_field(
    frame: &mut Frame<'_>,
    area: Rect,
    label: &str,
    field: &Field,
    focused: bool,
    placeholder: &str,
) {
    if area.is_empty() {
        return;
    }
    let label_width = (label.len() as u16).min(area.width);
    let [title, input] =
        Layout::horizontal([Constraint::Length(label_width), Constraint::Min(0)]).areas(area);
    let style = if focused { base().bg(SURFACE) } else { base() };
    frame.render_widget(
        Paragraph::new(label).style(if focused {
            active().bg(SURFACE)
        } else {
            muted()
        }),
        title,
    );
    if input.is_empty() {
        return;
    }
    let width = Line::raw(&field.value[..field.cursor]).width();
    let offset = if focused {
        width.saturating_sub(usize::from(input.width.saturating_sub(1)))
    } else {
        0
    };
    let (value, style) = if field.value.is_empty() {
        (placeholder, style.fg(SECONDARY))
    } else {
        (field.value.as_str(), style)
    };
    frame.render_widget(
        Paragraph::new(value)
            .style(style)
            .scroll((0, u16::try_from(offset).unwrap_or(u16::MAX))),
        input,
    );
    if focused && input.width > 0 && input.height > 0 {
        let cursor_x = (input.x + u16::try_from(width.saturating_sub(offset)).unwrap_or(u16::MAX))
            .min(input.right().saturating_sub(1));
        frame.set_cursor_position(Position::new(cursor_x, input.y));
    }
}

pub(super) fn picker_header(
    frame: &mut Frame<'_>,
    filters: Rect,
    search: Rect,
    picker: &Picker,
    labels: &[&str],
    count: &str,
) {
    let tabs = labels
        .iter()
        .enumerate()
        .flat_map(|(index, label)| {
            [
                if index == picker.filter {
                    Span::styled(format!("[{label}]"), active())
                } else {
                    Span::styled(format!(" {label} "), muted())
                },
                Span::raw(" "),
            ]
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(Line::from(tabs)), filters);
    let count_width = if search.width >= 47 {
        count.len() as u16
    } else {
        0
    };
    let [input, status] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(count_width)]).areas(search);
    render_field(
        frame,
        input,
        "Search ",
        &picker.search,
        picker.searching,
        "/ to search  ·  x clear",
    );
    frame.render_widget(Paragraph::new(count).style(muted()), status);
}

pub(in crate::tui) fn picker_body(body: Rect) -> [Rect; 2] {
    if body.width >= 80 {
        let [list, _, detail] = Layout::horizontal([
            Constraint::Percentage(53),
            Constraint::Length(2),
            Constraint::Min(1),
        ])
        .areas(body);
        [list, detail]
    } else {
        let detail_height = if body.height <= 2 {
            0
        } else {
            (body.height / 2).min(3)
        };
        Layout::vertical([Constraint::Min(1), Constraint::Length(detail_height)]).areas(body)
    }
}

pub(super) fn render_picker<'a>(
    frame: &mut Frame<'_>,
    area: Rect,
    items: impl IntoIterator<Item = ListItem<'a>>,
    picker: &mut Picker,
    focused: bool,
) {
    let items = items.into_iter().collect::<Vec<_>>();
    picker.clamp(items.len());
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new("No matches. Change the search or filter.")
                .style(muted())
                .wrap(Wrap { trim: true }),
            area,
        );
    } else {
        frame.render_stateful_widget(
            List::new(items)
                .style(base())
                .highlight_symbol("› ")
                .highlight_style(if focused {
                    base().bg(SURFACE).add_modifier(Modifier::BOLD)
                } else {
                    base().add_modifier(Modifier::BOLD)
                }),
            area,
            &mut picker.list,
        );
    }
}

pub(in crate::tui) fn picker_detail<'a>(
    frame: &mut Frame<'_>,
    area: Rect,
    mut lines: Vec<Line<'a>>,
    error: Option<&'a str>,
) {
    if area.is_empty() {
        return;
    }
    if let Some(error) = error {
        lines.insert(0, Line::styled(error, base().fg(WARNING)));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
}

pub(in crate::tui) fn footer(frame: &mut Frame<'_>, area: Rect, action: &str, hint: &str) {
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(action, active()),
            Span::styled(format!("  {hint}"), muted()),
        ]))
        .wrap(Wrap { trim: true }),
        area,
    );
}
