//! Project registration, software selection, and terminal preferences.

use std::{fs, path::Path};

use anyhow::{Context, Result, bail};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use projecthub_core::{
    config::{Access, CONFIG_FILE, validate_name},
    lifecycle::{Hub, RegisterOptions},
    provisioning::{Base, Package, Provisioning},
    registry::ProjectEntry,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};
use zeroize::Zeroizing;

use super::{
    BACKGROUND, SECONDARY, SELECTION, SURFACE, TEXT, WARNING, terminal_form::TerminalForm,
};

#[derive(Clone, Copy)]
enum Page {
    Source,
    Packages,
    Terminal,
}

pub(super) struct Form {
    register: bool,
    name: Field,
    path: Field,
    image: Field,
    sources: Vec<Source>,
    source: usize,
    access: usize,
    focus: Row,
    page: Page,
    software: Vec<Package>,
    package_list: ListState,
    terminal: Option<TerminalForm>,
    saved: Option<ProjectEntry>,
    expected_entry: Option<String>,
    error: Option<String>,
}

enum Source {
    Default,
    System(Base),
    Template {
        name: String,
        image: String,
        description: String,
    },
    Local(String),
    Custom,
}

impl Source {
    fn display(&self) -> &str {
        match self {
            Self::Default => "Existing YAML or Ubuntu",
            Self::System(base) => base.label(),
            Self::Template { name, .. } | Self::Local(name) => name,
            Self::Custom => "Custom OCI image",
        }
    }

    fn asks_for_image(&self) -> bool {
        matches!(self, Self::Custom) || matches!(self, Self::System(base) if base.image().is_none())
    }

    fn description(&self) -> Option<&str> {
        match self {
            Self::System(base) => Some(
                base.unavailable_reason()
                    .unwrap_or_else(|| base.description()),
            ),
            Self::Template { description, .. } => Some(description),
            Self::Custom => Some("Enter the full OCI image reference, including its tag."),
            _ => None,
        }
    }

    fn base(&self) -> Option<Base> {
        match self {
            Self::System(base) => Some(*base),
            _ => None,
        }
    }

    fn software_base(&self) -> Option<Base> {
        match self {
            Self::Template { image, .. } | Self::Local(image) => Base::for_image(image),
            _ => self.base(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Name,
    Folder,
    Source,
    Image,
    Access,
    Next,
}

#[derive(Default)]
pub(super) struct Field {
    pub(super) value: String,
    pub(super) cursor: usize,
}

impl Field {
    pub(super) fn insert(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if self.value.len().saturating_add(text.len()) <= 4096 {
            self.value.insert_str(self.cursor, &text);
            self.cursor += text.len();
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) {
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

impl Form {
    pub(super) fn new(hub: &Hub, register: bool, selected: Option<&ProjectEntry>) -> Self {
        let templates = hub.templates();
        let local = hub.local_images();
        let error = templates
            .as_ref()
            .err()
            .or(local.as_ref().err())
            .map(ToString::to_string);
        let mut sources = Vec::new();
        if register {
            sources.push(Source::Default);
        }
        sources.extend(Base::ALL.iter().copied().map(Source::System));
        sources.push(Source::Custom);
        sources.extend(
            templates
                .unwrap_or_default()
                .into_iter()
                .filter(|template| template.error.is_none())
                .map(|template| Source::Template {
                    name: template.name,
                    description: format!("{} · {}", template.description, template.source),
                    image: template.source,
                }),
        );
        sources.extend(local.unwrap_or_default().into_iter().map(Source::Local));
        let mut path = Field::default();
        if let Some(entry) = selected {
            path.insert(&entry.workspace_path.to_string_lossy());
        }
        Self {
            register,
            path,
            name: Field::default(),
            image: Field::default(),
            sources,
            source: 0,
            access: 0,
            focus: if register { Row::Folder } else { Row::Name },
            page: Page::Source,
            software: Vec::new(),
            package_list: ListState::default().with_selected(Some(0)),
            terminal: None,
            saved: None,
            expected_entry: None,
            error,
        }
    }

    pub(super) fn report(&mut self, error: anyhow::Error) {
        self.error = Some(match &self.saved {
            Some(entry) => format!(
                "Registered {}. Retry saving its settings. {error:#}",
                entry.name
            ),
            None => format!("{error:#}"),
        });
    }

    pub(super) fn back(&mut self) -> bool {
        self.error = None;
        match self.page {
            Page::Source => true,
            Page::Packages => {
                self.page = Page::Source;
                false
            }
            Page::Terminal if self.saved.is_some() => true,
            Page::Terminal => {
                self.terminal = None;
                self.page = if self.source().software_base().is_some() {
                    Page::Packages
                } else {
                    Page::Source
                };
                false
            }
        }
    }

    pub(super) fn paste(&mut self, text: String) {
        let text = Zeroizing::new(text);
        match self.page {
            Page::Source => {
                if let Some(field) = self.field_mut() {
                    field.insert(&text);
                }
            }
            Page::Terminal => {
                if let Some(terminal) = &mut self.terminal {
                    terminal.paste(text);
                }
            }
            Page::Packages => {}
        }
    }

    pub(super) fn key(&mut self, hub: &Hub, key: KeyEvent) -> Result<bool> {
        match self.page {
            Page::Source if key.code == KeyCode::Enter && self.focus == Row::Next => {
                self.validate_source()?;
                if self.source().software_base().is_some() {
                    self.page = Page::Packages;
                } else {
                    self.open_terminal(hub)?;
                }
                self.error = None;
            }
            Page::Source => self.source_key(key),
            Page::Packages if key.code == KeyCode::Enter => {
                self.open_terminal(hub)?;
                self.error = None;
            }
            Page::Packages => self.package_key(key.code),
            Page::Terminal => {
                if self
                    .terminal
                    .as_mut()
                    .is_some_and(|terminal| terminal.key(key))
                {
                    self.terminal
                        .as_ref()
                        .context("Terminal settings are missing")?
                        .validate()?;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn source(&self) -> &Source {
        &self.sources[self.source]
    }

    fn source_rows(&self) -> &[Row] {
        if !self.register {
            return if self.source().asks_for_image() {
                &[
                    Row::Name,
                    Row::Folder,
                    Row::Source,
                    Row::Image,
                    Row::Access,
                    Row::Next,
                ]
            } else {
                &[Row::Name, Row::Folder, Row::Source, Row::Access, Row::Next]
            };
        }
        if self.source().asks_for_image() {
            &[Row::Name, Row::Folder, Row::Source, Row::Image, Row::Next]
        } else {
            &[Row::Name, Row::Folder, Row::Source, Row::Next]
        }
    }

    fn field_mut(&mut self) -> Option<&mut Field> {
        match self.focus {
            Row::Name => Some(&mut self.name),
            Row::Folder => Some(&mut self.path),
            Row::Image => Some(&mut self.image),
            Row::Source | Row::Access | Row::Next => None,
        }
    }

    fn source_key(&mut self, key: KeyEvent) {
        let rows = self.source_rows();
        let index = rows.iter().position(|&row| row == self.focus).unwrap_or(0);
        match key.code {
            KeyCode::Tab | KeyCode::Enter | KeyCode::Down => {
                self.focus = rows[(index + 1) % rows.len()]
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.focus = rows[(index + rows.len() - 1) % rows.len()]
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
                if self.focus == Row::Source =>
            {
                let count = self.sources.len();
                let previous = self.source;
                self.source = match key.code {
                    KeyCode::Left => (self.source + count - 1) % count,
                    KeyCode::Right => (self.source + 1) % count,
                    KeyCode::Home => 0,
                    _ => count - 1,
                };
                if self.source != previous {
                    self.software.clear();
                    self.error = None;
                }
            }
            KeyCode::Left if self.focus == Row::Access => self.access = (self.access + 2) % 3,
            KeyCode::Right if self.focus == Row::Access => self.access = (self.access + 1) % 3,
            _ => {
                if let Some(field) = self.field_mut() {
                    field.key(key);
                }
            }
        }
    }

    fn package_key(&mut self, key: KeyCode) {
        let packages = Package::ALL;
        let index = self
            .package_list
            .selected()
            .unwrap_or(0)
            .min(packages.len().saturating_sub(1));
        match key {
            KeyCode::Down | KeyCode::Tab if index + 1 < packages.len() => {
                self.package_list.select(Some(index + 1))
            }
            KeyCode::Up | KeyCode::BackTab => {
                self.package_list.select(Some(index.saturating_sub(1)))
            }
            KeyCode::PageDown => self
                .package_list
                .select(Some((index + 5).min(packages.len().saturating_sub(1)))),
            KeyCode::PageUp => self.package_list.select(Some(index.saturating_sub(5))),
            KeyCode::Home => self.package_list.select(Some(0)),
            KeyCode::End => self
                .package_list
                .select(Some(packages.len().saturating_sub(1))),
            KeyCode::Char(' ') => {
                if let Some(&package) = packages.get(index) {
                    if let Some(selected) = self.software.iter().position(|&value| value == package)
                    {
                        self.software.remove(selected);
                    } else if let Some(reason) =
                        package.unavailable_reason(self.source().software_base(), &self.software)
                    {
                        self.error = Some(reason);
                        return;
                    } else {
                        self.software.push(package);
                    }
                }
            }
            _ => return,
        }
        self.error = None;
    }

    fn workspace(&self) -> &Path {
        let fallback = if self.register {
            "."
        } else {
            self.name.value.trim()
        };
        Path::new(if self.path.value.is_empty() {
            fallback
        } else {
            &self.path.value
        })
    }

    fn validate_source(&self) -> Result<()> {
        let name = self.name.value.trim();
        if !self.register || !name.is_empty() {
            validate_name(name)?;
        }
        if let Some(reason) = self.source().base().and_then(Base::unavailable_reason) {
            bail!("{reason}");
        }
        if self.source().asks_for_image() && self.image.value.trim().is_empty() {
            bail!("Enter the OCI image reference.");
        }
        if self.register {
            let workspace = self.workspace();
            if !workspace.is_dir() {
                bail!("Choose an existing directory.");
            }
            if workspace.join(CONFIG_FILE).exists() && !matches!(self.source(), Source::Default) {
                bail!(
                    "Choose Existing YAML to register a folder that already has projecthub.yaml."
                );
            }
        }
        Ok(())
    }

    fn open_terminal(&mut self, hub: &Hub) -> Result<()> {
        let entry = if self.register {
            let path = fs::canonicalize(self.workspace()).context("Resolve project folder")?;
            hub.resolve(None, &path)
                .ok()
                .filter(|entry| entry.workspace_path == path)
        } else {
            None
        };
        self.terminal = Some(TerminalForm::open(hub, entry.as_ref())?);
        self.expected_entry = entry.map(|entry| entry.id);
        self.page = Page::Terminal;
        Ok(())
    }

    fn save_project(&self, hub: &Hub) -> Result<ProjectEntry> {
        self.validate_source()?;
        let name = self.name.value.trim();
        let mut options = RegisterOptions {
            access: [None, Some(Access::Isolated), Some(Access::PrivateGui)][self.access],
            ..RegisterOptions::default()
        };
        match self.source() {
            Source::Default => {}
            Source::Template { name, .. } => options.template = Some(name),
            Source::Local(image) => options.image = Some(image),
            source if source.asks_for_image() => options.image = Some(self.image.value.trim()),
            Source::System(_) | Source::Custom => {}
        }
        let provisioning = Provisioning {
            base: self.source().base(),
            packages: &self.software,
        };
        let path = self.workspace();
        if self.register {
            Ok(hub.init_provisioned(
                path,
                (!name.is_empty()).then_some(name),
                &options,
                &provisioning,
                |_| {},
            )?)
        } else {
            Ok(hub.create_provisioned(name, path, &options, &provisioning, |_| {})?)
        }
    }

    pub(super) fn save(&mut self, hub: &Hub) -> Result<ProjectEntry> {
        self.terminal
            .as_ref()
            .context("Terminal settings are missing")?
            .validate()?;
        // Registration and local settings are separate writes. Retry settings on the same entry.
        if self.saved.is_none() {
            if let Some(expected) = &self.expected_entry {
                let path = fs::canonicalize(self.workspace()).context("Resolve project folder")?;
                if !hub
                    .resolve(None, &path)
                    .is_ok_and(|entry| &entry.id == expected)
                {
                    bail!("The registration changed. Return to the project list and try again.");
                }
            }
            let entry = self.save_project(hub)?;
            if self
                .expected_entry
                .as_ref()
                .is_some_and(|expected| expected != &entry.id)
            {
                bail!("The registration changed. Return to the project list and try again.");
            }
            self.saved = Some(entry);
        }
        let entry = self
            .saved
            .as_ref()
            .context("Project registration is missing")?;
        self.terminal
            .as_mut()
            .context("Terminal settings are missing")?
            .persist(hub, entry)?;
        self.saved.take().context("Project registration is missing")
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let title = if self.register {
            "Register project"
        } else {
            "New project"
        };
        match self.page {
            Page::Source => self.render_source(frame, area, title),
            Page::Packages => self.render_packages(frame, area),
            Page::Terminal => {
                if let Some(terminal) = &self.terminal {
                    terminal.render(
                        frame,
                        area,
                        &format!("{title} / Terminal and root"),
                        self.error.as_deref(),
                    );
                }
            }
        }
    }

    fn render_source(&self, frame: &mut Frame<'_>, area: Rect, title: &str) {
        let style = Style::default().fg(TEXT).bg(BACKGROUND);
        let secondary = style.fg(SECONDARY);
        let active = style.fg(SELECTION).add_modifier(Modifier::BOLD);
        let hints = if area.width >= 45 {
            "Tab Next  ←→ Edit / choose  Esc Cancel"
        } else {
            "Tab Next  Esc Cancel"
        };
        let rows = self.source_rows();
        let details = self
            .error
            .as_deref()
            .map(|error| (error, style.fg(WARNING)))
            .or_else(|| {
                self.source()
                    .description()
                    .map(|detail| (detail, secondary))
            });
        let note = details.map(|(message, style)| {
            Paragraph::new(message)
                .style(style)
                .wrap(Wrap { trim: false })
        });
        let note_rows = note.as_ref().map_or(0, |note| {
            let reserved = if self.error.is_some() {
                4
            } else {
                2 + rows.len() as u16
            };
            u16::try_from(note.line_count(area.width))
                .unwrap_or(u16::MAX)
                .min(area.height.saturating_sub(reserved))
        });
        let [title_area, body, status, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(note_rows),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(title).style(active.bg(SURFACE)), title_area);

        let visible = usize::from(body.height);
        let focused = rows.iter().position(|&row| row == self.focus).unwrap_or(0);
        let first = (focused + 1).saturating_sub(visible);
        for (slot, &row) in rows.iter().skip(first).take(visible).enumerate() {
            let rect = Rect::new(body.x, body.y + slot as u16, body.width, 1);
            let chosen = row == self.focus;
            let label_style = if chosen { active } else { secondary };
            let (label, field, placeholder) = match row {
                Row::Name => (
                    "Name   ",
                    &self.name,
                    if self.register {
                        "From folder or YAML"
                    } else {
                        ""
                    },
                ),
                Row::Folder => (
                    "Folder ",
                    &self.path,
                    if self.register {
                        "Current directory"
                    } else {
                        "./<name>"
                    },
                ),
                Row::Image => ("Image  ", &self.image, "Registry/name:tag"),
                Row::Source | Row::Access => {
                    let (label, value) = if row == Row::Source {
                        ("OS     ", self.source().display())
                    } else {
                        (
                            "Access ",
                            [
                                "Default (usually host network and desktop)",
                                "Isolated network",
                                "Private GUI and isolated network",
                            ][self.access],
                        )
                    };
                    let line = Line::from(vec![
                        Span::styled(label, label_style),
                        Span::raw(format!("‹ {value} ›")),
                    ]);
                    frame.render_widget(Paragraph::new(line).style(style), rect);
                    continue;
                }
                Row::Next => {
                    frame
                        .render_widget(Paragraph::new("[Enter] Continue").style(label_style), rect);
                    continue;
                }
            };
            frame.render_widget(Paragraph::new(label).style(label_style), rect);
            let input = Rect::new(rect.x + 7, rect.y, rect.width.saturating_sub(7), 1);
            if field.value.is_empty() {
                frame.render_widget(Paragraph::new(placeholder).style(secondary), input);
                if chosen {
                    frame.set_cursor_position(Position::new(input.x, input.y));
                }
            } else {
                let display_width = Line::raw(&field.value[..field.cursor]).width();
                let offset = if chosen {
                    display_width.saturating_sub(usize::from(input.width.saturating_sub(1)))
                } else {
                    0
                };
                frame.render_widget(
                    Paragraph::new(field.value.as_str())
                        .style(style)
                        .scroll((0, offset as u16)),
                    input,
                );
                if chosen && input.width > 0 {
                    frame.set_cursor_position(Position::new(
                        input.x + (display_width - offset) as u16,
                        input.y,
                    ));
                }
            }
        }
        if let Some(note) = note {
            frame.render_widget(note, status);
        }
        frame.render_widget(Paragraph::new(hints).style(secondary), footer);
    }

    fn render_packages(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let style = Style::default().fg(TEXT).bg(BACKGROUND);
        let secondary = style.fg(SECONDARY);
        let active = style.fg(SELECTION).add_modifier(Modifier::BOLD);
        let [heading, body, summary, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(2),
            Constraint::Length(2),
        ])
        .areas(area);
        let title = format!("Software / {} selected", self.software.len());
        frame.render_widget(Paragraph::new(title).style(active.bg(SURFACE)), heading);
        let base = self.source().software_base();
        let rows = Package::ALL.iter().map(|&package| {
            let selected = self.software.contains(&package);
            let available = selected || package.unavailable_reason(base, &self.software).is_none();
            let mark = if selected { "[x]" } else { "[ ]" };
            let row_style = if selected {
                active
            } else if available {
                style
            } else {
                secondary
            };
            ListItem::new(Line::styled(
                format!("{mark} {}", package.label()),
                row_style,
            ))
        });
        frame.render_stateful_widget(
            List::new(rows)
                .highlight_symbol("› ")
                .highlight_style(style.bg(SURFACE).add_modifier(Modifier::BOLD)),
            body,
            &mut self.package_list,
        );
        if let Some(package) = self
            .package_list
            .selected()
            .and_then(|index| Package::ALL.get(index))
        {
            let unavailable = (!self.software.contains(package))
                .then(|| package.unavailable_reason(base, &self.software))
                .flatten();
            let reason = self.error.as_deref().or(unavailable.as_deref());
            frame.render_widget(
                Paragraph::new(reason.unwrap_or_else(|| package.description()))
                    .style(if reason.is_some() {
                        style.fg(WARNING)
                    } else {
                        secondary
                    })
                    .wrap(Wrap { trim: true }),
                summary,
            );
        }
        frame.render_widget(
            Paragraph::new("Space Toggle  Enter Next  Esc Back")
                .style(secondary)
                .wrap(Wrap { trim: true }),
            footer,
        );
    }
}
