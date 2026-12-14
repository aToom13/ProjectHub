//! Project registration, software selection, and terminal preferences.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use projecthub_core::{
    config::{Access, CONFIG_FILE, ProjectConfig, validate_name},
    lifecycle::{Hub, RegisterOptions},
    provisioning::{Base, Package, Provisioning},
    registry::ProjectEntry,
    templates::TEMPLATES,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};
use zeroize::Zeroizing;

use super::{SECONDARY, SELECTION, SURFACE, TEXT, WARNING, terminal_form::TerminalForm};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Workspace,
    Image,
    Packages,
    Terminal,
}

impl Page {
    fn label(self) -> &'static str {
        match self {
            Self::Workspace => "Workspace",
            Self::Image => "Image",
            Self::Packages => "Software",
            Self::Terminal => "Terminal",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceKind {
    New,
    Existing,
    Configured,
}

const IMAGE_FILTERS: &[&str] = &["All", "Systems", "Templates", "Local"];
const PACKAGE_FILTERS: &[&str] = &["All", "Selected", "Defaults", "Available"];
const ACCESS: &[&str] = &["Default access", "Isolated network", "Private GUI"];

pub(super) struct Form {
    register_only: bool,
    kind: WorkspaceKind,
    name: Field,
    path: Field,
    image: Field,
    sources: Vec<Source>,
    source: usize,
    access: usize,
    folder_focused: bool,
    image_focus: ImageFocus,
    page: Page,
    software: Vec<Package>,
    excluded_defaults: Vec<Package>,
    image_picker: Picker,
    package_picker: Picker,
    terminal: Option<TerminalForm>,
    saved: Option<ProjectEntry>,
    expected_entry: Option<String>,
    error: Option<String>,
}

enum Source {
    System(Base),
    Template {
        name: String,
        image: String,
        description: String,
    },
    Local(String),
    Custom,
}

fn selectable_local_image(image: &str) -> bool {
    ![
        "localhost/phub-catalog:",
        "localhost/phub-build-",
        "localhost/phub-snapshot-",
        "localhost/phub-transfer-",
    ]
    .iter()
    .any(|prefix| image.starts_with(prefix))
}

impl Source {
    fn display(&self) -> &str {
        match self {
            Self::System(base) => base.label(),
            Self::Template { name, .. } | Self::Local(name) => name,
            Self::Custom => "Custom OCI image",
        }
    }

    fn group(&self) -> usize {
        match self {
            Self::System(_) => 1,
            Self::Template { .. } => 2,
            Self::Local(_) => 3,
            Self::Custom => 0,
        }
    }

    fn reference(&self) -> Option<&str> {
        match self {
            Self::System(base) => base.image(),
            Self::Template { image, .. } | Self::Local(image) => Some(image),
            Self::Custom => None,
        }
    }

    fn asks_for_image(&self) -> bool {
        matches!(self, Self::Custom) || matches!(self, Self::System(base) if base.image().is_none())
    }

    fn description(&self) -> &str {
        match self {
            Self::System(base) => base
                .unavailable_reason()
                .unwrap_or_else(|| base.description()),
            Self::Template { description, .. } => description,
            Self::Local(_) => "Use an OCI image already in the local Podman store.",
            Self::Custom => "Enter the full OCI image reference, including its tag.",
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

    fn includes(&self, package: Package) -> bool {
        Package::DEVELOPMENT_DEFAULTS.contains(&package)
            && match self {
                Self::System(base) => base.image().is_some(),
                Self::Template { name, image, .. } => {
                    Base::for_image(image).is_some()
                        && TEMPLATES.iter().any(|template| template.name == name)
                }
                _ => false,
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageFocus {
    List,
    Reference,
    Access,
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

#[derive(Default)]
struct Picker {
    filter: usize,
    search: Field,
    searching: bool,
    list: ListState,
}

impl Picker {
    fn selected(&self) -> usize {
        self.list.selected().unwrap_or(0)
    }

    fn select(&mut self, index: usize) {
        self.list.select(Some(index));
    }

    fn reset(&mut self) {
        self.list = ListState::default().with_selected(Some(0));
    }

    fn key(&mut self, key: KeyEvent, count: usize, filters: usize) -> bool {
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
            KeyCode::Up => self.select(index.saturating_sub(1)),
            KeyCode::Down => self.select((index + 1).min(last)),
            KeyCode::PageUp => self.select(index.saturating_sub(5)),
            KeyCode::PageDown => self.select((index + 5).min(last)),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(last),
            _ => return false,
        }
        true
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
        sources.extend(Base::ALL.iter().copied().map(Source::System));
        sources.push(Source::Custom);
        sources.extend(
            templates
                .unwrap_or_default()
                .into_iter()
                .filter(|template| template.error.is_none())
                .map(|template| Source::Template {
                    name: template.name,
                    description: template.description,
                    image: template.source,
                }),
        );
        sources.extend(
            local
                .unwrap_or_default()
                .into_iter()
                .filter(|image| selectable_local_image(image))
                .map(Source::Local),
        );
        let mut path = Field::default();
        if let Some(entry) = selected {
            path.insert(&entry.workspace_path.to_string_lossy());
        }
        Self {
            register_only: register,
            kind: WorkspaceKind::New,
            path,
            name: Field::default(),
            image: Field::default(),
            sources,
            source: 0,
            access: 0,
            folder_focused: register,
            image_focus: ImageFocus::List,
            page: Page::Workspace,
            software: Vec::new(),
            excluded_defaults: Vec::new(),
            image_picker: Picker::default(),
            package_picker: Picker::default(),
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
        let picker = match self.page {
            Page::Image => Some(&mut self.image_picker),
            Page::Packages => Some(&mut self.package_picker),
            _ => None,
        };
        if let Some(picker) = picker
            && picker.searching
        {
            picker.searching = false;
            return false;
        }
        self.page = match self.page {
            Page::Workspace => return true,
            Page::Image => Page::Workspace,
            Page::Packages => Page::Image,
            Page::Terminal if self.saved.is_some() => return true,
            Page::Terminal => {
                self.terminal = None;
                if self.kind == WorkspaceKind::Configured {
                    Page::Workspace
                } else if self.source().software_base().is_some() {
                    Page::Packages
                } else {
                    Page::Image
                }
            }
        };
        false
    }

    pub(super) fn paste(&mut self, text: String) {
        let text = Zeroizing::new(text);
        match self.page {
            Page::Workspace => self.workspace_field().insert(&text),
            Page::Image if self.image_picker.searching => {
                self.image_picker.search.insert(&text);
                self.image_picker.reset();
            }
            Page::Image if self.image_focus == ImageFocus::Reference => self.image.insert(&text),
            Page::Packages if self.package_picker.searching => {
                self.package_picker.search.insert(&text);
                self.package_picker.reset();
            }
            Page::Terminal => {
                if let Some(terminal) = &mut self.terminal {
                    terminal.paste(text);
                }
            }
            _ => {}
        }
    }

    pub(super) fn key(&mut self, hub: &Hub, key: KeyEvent) -> Result<bool> {
        match self.page {
            Page::Workspace => {
                self.error = None;
                match key.code {
                    KeyCode::Enter => {
                        self.prepare_workspace()?;
                        if self.kind == WorkspaceKind::Configured {
                            self.open_terminal(hub)?;
                        } else {
                            self.page = Page::Image;
                        }
                    }
                    KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => {
                        self.folder_focused = !self.folder_focused;
                    }
                    _ => self.workspace_field().key(key),
                }
            }
            Page::Image => self.image_key(hub, key)?,
            Page::Packages => self.package_key(hub, key)?,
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

    fn workspace_field(&mut self) -> &mut Field {
        if self.folder_focused {
            &mut self.path
        } else {
            &mut self.name
        }
    }

    fn workspace(&self) -> PathBuf {
        let value = if self.path.value.is_empty() {
            if self.register_only {
                "."
            } else {
                self.name.value.trim()
            }
        } else {
            &self.path.value
        };
        let nearest_home = value
            .strip_prefix("~/")
            .or_else(|| (value == "~").then_some(""));
        if let Some(relative) = nearest_home
            && let Some(home) = env::var_os("HOME")
        {
            return PathBuf::from(home).join(relative);
        }
        PathBuf::from(value)
    }

    fn prepare_workspace(&mut self) -> Result<()> {
        let path = self.workspace();
        self.kind = workspace_kind(&path)?;
        if self.register_only && self.kind == WorkspaceKind::New {
            self.folder_focused = true;
            bail!("Choose an existing directory.");
        }
        if self.kind == WorkspaceKind::Configured {
            ProjectConfig::load(&path)?;
            return Ok(());
        }
        let mut name = self.name.value.trim().to_owned();
        if self.kind == WorkspaceKind::Existing {
            if name.is_empty() {
                let canonical = fs::canonicalize(&path).context("Resolve project folder")?;
                name = canonical
                    .file_name()
                    .and_then(|name| name.to_str())
                    .context("Enter a name for this project")?
                    .to_owned();
            }
            name.make_ascii_lowercase();
            // Keep the original folder when deriving a lowercase name from it.
            if !self.register_only && self.path.value.is_empty() {
                self.path.insert(&path.to_string_lossy());
            }
        }
        if let Err(err) = validate_name(&name) {
            self.folder_focused = false;
            return Err(err.into());
        }
        self.name = Field::default();
        self.name.insert(&name);
        Ok(())
    }

    fn source(&self) -> &Source {
        &self.sources[self.source]
    }

    fn image_rows(&self) -> Vec<usize> {
        let query = self.image_picker.search.value.trim().to_ascii_lowercase();
        self.sources
            .iter()
            .enumerate()
            .filter(|(_, source)| {
                (self.image_picker.filter == 0 || self.image_picker.filter == source.group())
                    && (query.is_empty()
                        || source.display().to_ascii_lowercase().contains(&query)
                        || source.reference().is_some_and(|reference| {
                            reference.to_ascii_lowercase().contains(&query)
                        })
                        || source.description().to_ascii_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn image_key(&mut self, hub: &Hub, key: KeyEvent) -> Result<()> {
        self.error = None;
        let rows = self.image_rows();
        if self.image_focus == ImageFocus::List
            && self.image_picker.key(key, rows.len(), IMAGE_FILTERS.len())
        {
            return Ok(());
        }
        let candidate = rows.get(self.image_picker.selected()).copied();
        let needs_reference = candidate.is_some_and(|index| self.sources[index].asks_for_image());
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                let fields: &[ImageFocus] = if needs_reference {
                    &[ImageFocus::List, ImageFocus::Reference, ImageFocus::Access]
                } else {
                    &[ImageFocus::List, ImageFocus::Access]
                };
                let index = fields
                    .iter()
                    .position(|&field| field == self.image_focus)
                    .unwrap_or(0);
                let direction = if key.code == KeyCode::Tab {
                    1
                } else {
                    fields.len() - 1
                };
                self.image_focus = fields[(index + direction) % fields.len()];
            }
            KeyCode::Enter => {
                let index = candidate.context("Select an image or change the filter.")?;
                let source = &self.sources[index];
                if let Some(reason) = source.base().and_then(Base::unavailable_reason) {
                    self.image_focus = ImageFocus::List;
                    bail!("{reason}");
                }
                if needs_reference && self.image.value.trim().is_empty() {
                    self.image_focus = ImageFocus::Reference;
                    bail!("Enter the OCI image reference.");
                }
                if self.source != index {
                    self.source = index;
                    self.software.clear();
                    self.excluded_defaults.clear();
                    self.package_picker = Picker::default();
                }
                if self.source().software_base().is_some() {
                    self.page = Page::Packages;
                } else {
                    self.open_terminal(hub)?;
                }
            }
            KeyCode::Left if self.image_focus == ImageFocus::Access => {
                self.access = (self.access + ACCESS.len() - 1) % ACCESS.len()
            }
            KeyCode::Right if self.image_focus == ImageFocus::Access => {
                self.access = (self.access + 1) % ACCESS.len()
            }
            _ if self.image_focus == ImageFocus::Reference => self.image.key(key),
            _ => {}
        }
        Ok(())
    }

    fn package_selected(&self, package: Package) -> bool {
        self.software.contains(&package)
            || (self.source().includes(package) && !self.excluded_defaults.contains(&package))
    }

    fn package_rows(&self) -> Vec<Package> {
        let query = self.package_picker.search.value.trim().to_ascii_lowercase();
        Package::ALL
            .iter()
            .copied()
            .filter(|&package| {
                let selected = self.package_selected(package);
                (match self.package_picker.filter {
                    1 => selected,
                    2 => self.source().includes(package),
                    3 => selected || self.package_unavailable(package).is_none(),
                    _ => true,
                }) && (query.is_empty()
                    || package.label().to_ascii_lowercase().contains(&query)
                    || package.description().to_ascii_lowercase().contains(&query))
            })
            .collect()
    }

    fn package_unavailable(&self, package: Package) -> Option<String> {
        package.unavailable_reason(self.source().software_base(), &self.software)
    }

    fn package_key(&mut self, hub: &Hub, key: KeyEvent) -> Result<()> {
        self.error = None;
        let rows = self.package_rows();
        let navigation = if self.package_picker.searching {
            key
        } else {
            match key.code {
                KeyCode::Tab => KeyCode::Down.into(),
                KeyCode::BackTab => KeyCode::Up.into(),
                _ => key,
            }
        };
        if self
            .package_picker
            .key(navigation, rows.len(), PACKAGE_FILTERS.len())
        {
            return Ok(());
        }
        match key.code {
            KeyCode::Enter => self.open_terminal(hub)?,
            KeyCode::Char(' ') => {
                let index = self.package_picker.selected();
                if let Some(&package) = rows.get(index) {
                    let choices = if self.source().includes(package) {
                        &mut self.excluded_defaults
                    } else {
                        if !self.software.contains(&package)
                            && let Some(reason) = self.package_unavailable(package)
                        {
                            bail!("{reason}");
                        }
                        &mut self.software
                    };
                    if let Some(selected) = choices.iter().position(|&value| value == package) {
                        choices.remove(selected);
                    } else {
                        choices.push(package);
                    }
                    let last = self.package_rows().len().saturating_sub(1);
                    self.package_picker.select(index.min(last));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn open_terminal(&mut self, hub: &Hub) -> Result<()> {
        let entry = if self.kind != WorkspaceKind::New {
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
        let path = self.workspace();
        if workspace_kind(&path)? != self.kind {
            bail!("The workspace changed. Go back to Workspace and check the folder.");
        }
        if self.kind == WorkspaceKind::Configured {
            return Ok(hub.init(&path, None, &RegisterOptions::default(), |_| {})?);
        }
        let name = self.name.value.trim();
        let mut options = RegisterOptions {
            access: [None, Some(Access::Isolated), Some(Access::PrivateGui)][self.access],
            ..RegisterOptions::default()
        };
        match self.source() {
            Source::Template { name, .. } => options.template = Some(name),
            Source::Local(image) => options.image = Some(image),
            source if source.asks_for_image() => options.image = Some(self.image.value.trim()),
            Source::System(_) | Source::Custom => {}
        }
        let provisioning = Provisioning {
            base: self.source().base(),
            packages: &self.software,
            excluded_defaults: &self.excluded_defaults,
        };
        if self.kind == WorkspaceKind::Existing {
            Ok(hub.init_provisioned(
                &path,
                (!name.is_empty()).then_some(name),
                &options,
                &provisioning,
                |_| {},
            )?)
        } else {
            Ok(hub.create_provisioned(name, &path, &options, &provisioning, |_| {})?)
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
        let kind = if self.page == Page::Workspace {
            workspace_kind(&self.workspace()).ok()
        } else {
            Some(self.kind)
        };
        let title = if self.register_only
            || matches!(
                kind,
                Some(WorkspaceKind::Existing | WorkspaceKind::Configured)
            ) {
            "Register project"
        } else {
            "New project"
        };
        let pages: &[Page] = if kind == Some(WorkspaceKind::Configured) {
            &[Page::Workspace, Page::Terminal]
        } else if self.page == Page::Terminal && self.source().software_base().is_none() {
            &[Page::Workspace, Page::Image, Page::Terminal]
        } else {
            &[Page::Workspace, Page::Image, Page::Packages, Page::Terminal]
        };
        let [heading, steps, body] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(title).style(active().bg(SURFACE)), heading);
        let step = pages
            .iter()
            .position(|&page| page == self.page)
            .unwrap_or(0);
        let line = if area.width < 51 {
            Line::styled(
                format!("{} of {}  {}", step + 1, pages.len(), self.page.label()),
                active(),
            )
        } else {
            Line::from(
                pages
                    .iter()
                    .enumerate()
                    .flat_map(|(index, page)| {
                        let marker = if index == step {
                            "›"
                        } else if index < step {
                            "✓"
                        } else {
                            " "
                        };
                        let style = if index == step { active() } else { muted() };
                        [
                            Span::styled(format!("{marker} {}", page.label()), style),
                            Span::raw("  "),
                        ]
                    })
                    .collect::<Vec<_>>(),
            )
        };
        frame.render_widget(Paragraph::new(line), steps);
        match self.page {
            Page::Workspace => self.render_workspace(frame, body, kind),
            Page::Image => self.render_images(frame, body),
            Page::Packages => self.render_packages(frame, body),
            Page::Terminal => {
                if let Some(terminal) = &self.terminal {
                    let detail = if kind == Some(WorkspaceKind::Configured) {
                        "Existing projecthub.yaml".into()
                    } else if self.source().software_base().is_some() {
                        format!(
                            "{} · {} tools",
                            self.source().display(),
                            self.selected_count()
                        )
                    } else {
                        self.source().display().to_owned()
                    };
                    let title = if body.width >= 60 {
                        format!("Terminal and root  /  {detail}")
                    } else {
                        "Terminal and root".into()
                    };
                    terminal.render(frame, body, &title, self.error.as_deref());
                }
            }
        }
    }

    fn render_workspace(&self, frame: &mut Frame<'_>, area: Rect, kind: Option<WorkspaceKind>) {
        let [name, path, detail, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let name_hint = if self.register_only {
            "From folder or YAML"
        } else {
            ""
        };
        render_field(
            frame,
            name,
            "Name   ",
            &self.name,
            !self.folder_focused,
            name_hint,
        );
        render_field(
            frame,
            path,
            "Folder ",
            &self.path,
            self.folder_focused,
            if self.register_only {
                "Current directory"
            } else {
                "./<name>"
            },
        );
        let hint = if let Some(error) = &self.error {
            Paragraph::new(error.as_str()).style(base().fg(WARNING))
        } else {
            let message = match kind {
                Some(WorkspaceKind::Configured) => {
                    "Existing projecthub.yaml. Continue with its project name and environment settings."
                }
                Some(WorkspaceKind::Existing) => {
                    "Existing folder. ProjectHub will register the folder in place."
                }
                Some(WorkspaceKind::New) if self.register_only => {
                    "Choose an existing folder to register."
                }
                Some(WorkspaceKind::New) => "New folder. ProjectHub will create it when you save.",
                None if self.workspace().as_os_str().is_empty() => {
                    "Enter a project name or a folder."
                }
                None => "This path is unavailable. Choose a directory or a new folder path.",
            };
            Paragraph::new(message).style(muted())
        };
        frame.render_widget(hint.wrap(Wrap { trim: true }), detail);
        footer(frame, controls, "Enter Continue", "Tab Field  Esc Cancel");
    }

    fn render_images(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let rows = self.image_rows();
        let source = rows
            .get(self.image_picker.selected())
            .map(|&index| &self.sources[index]);
        let custom = source.is_some_and(Source::asks_for_image);
        let [filters, search, body, reference, access, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(u16::from(custom)),
            Constraint::Length(1),
            Constraint::Length(if area.width >= 70 { 1 } else { 2 }),
        ])
        .areas(area);
        let catalog_focused = self.image_focus == ImageFocus::List;
        picker_header(
            frame,
            filters,
            search,
            &self.image_picker,
            IMAGE_FILTERS,
            &format!("{} shown", rows.len()),
        );
        let [list, detail] = picker_body(body);
        let items = rows.into_iter().map(|index| {
            let source = &self.sources[index];
            let group = match source.group() {
                0 => "Custom",
                group => IMAGE_FILTERS[group],
            };
            ListItem::new(Line::from(vec![
                Span::raw(source.display()),
                Span::styled(format!("  {group}"), muted()),
            ]))
        });
        let mut lines = Vec::new();
        if self.image_focus == ImageFocus::Access {
            let description = [
                "Use the template's defaults. Stock images share the host network and desktop.",
                "Use private networking and IPC. Run without host desktop or device forwarding.",
                "Use private networking and a separate screen for graphical apps.",
            ][self.access];
            lines.push(Line::styled(ACCESS[self.access], active()));
            lines.push(Line::styled(description, muted()));
        } else if let Some(source) = source {
            lines.push(Line::styled(source.display(), active()));
            lines.push(Line::styled(source.description(), muted()));
            if let Some(reference) = source.reference() {
                lines.push(Line::styled(reference, muted()));
            }
        }
        render_picker(frame, list, items, &mut self.image_picker, catalog_focused);
        picker_detail(frame, detail, lines, self.error.as_deref());
        if custom {
            render_field(
                frame,
                reference,
                "Image  ",
                &self.image,
                self.image_focus == ImageFocus::Reference,
                "Registry/name:tag",
            );
        }
        frame.render_widget(
            Paragraph::new(format!("Access  ‹ {} ›", ACCESS[self.access])).style(
                if self.image_focus == ImageFocus::Access {
                    active().bg(SURFACE)
                } else {
                    base()
                },
            ),
            access,
        );
        if self.image_picker.searching {
            footer(frame, controls, "Enter Finish search", "Esc Return to list");
        } else if catalog_focused {
            footer(
                frame,
                controls,
                "Enter Continue",
                "↑↓ Browse  ←→ Filter  / Search  Tab Settings  Esc Back",
            );
        } else {
            footer(
                frame,
                controls,
                "Enter Continue",
                "←→ Edit  Tab Next field  Esc Back",
            );
        }
    }

    fn selected_count(&self) -> usize {
        Package::ALL
            .iter()
            .filter(|&&package| self.package_selected(package))
            .count()
    }

    fn render_packages(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let rows = self.package_rows();
        let [filters, search, body, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(if area.width >= 72 { 1 } else { 2 }),
        ])
        .areas(area);
        picker_header(
            frame,
            filters,
            search,
            &self.package_picker,
            PACKAGE_FILTERS,
            &format!("{} shown / {} selected", rows.len(), self.selected_count()),
        );
        let [list, detail] = picker_body(body);
        let mut lines = vec![Line::styled(self.sources[self.source].display(), muted())];
        if let Some(&package) = rows.get(self.package_picker.selected()) {
            let reason = (!self.package_selected(package))
                .then(|| self.package_unavailable(package))
                .flatten();
            let style = if reason.is_some() {
                base().fg(WARNING)
            } else {
                muted()
            };
            lines.insert(0, Line::styled(package.label(), active()));
            lines.insert(
                1,
                Line::styled(
                    reason.unwrap_or_else(|| package.description().into()),
                    style,
                ),
            );
        }
        let items = rows
            .into_iter()
            .map(|package| {
                let selected = self.package_selected(package);
                let status = if self.source().includes(package) {
                    "  Default"
                } else if !selected && self.package_unavailable(package).is_some() {
                    "  Unavailable"
                } else {
                    ""
                };
                let mark = if selected { "[x]" } else { "[ ]" };
                ListItem::new(Line::from(vec![
                    Span::raw(format!("{mark} {}", package.label())),
                    Span::styled(status, muted()),
                ]))
            })
            .collect::<Vec<_>>();
        render_picker(frame, list, items, &mut self.package_picker, true);
        picker_detail(frame, detail, lines, self.error.as_deref());
        if self.package_picker.searching {
            footer(frame, controls, "Enter Finish search", "Esc Return to list");
        } else {
            footer(
                frame,
                controls,
                "Enter Continue",
                "↑↓ Browse  ←→ Filter  / Search  Space Toggle  Esc Back",
            );
        }
    }
}

fn workspace_kind(path: &Path) -> Result<WorkspaceKind> {
    if path.as_os_str().is_empty() {
        bail!("Enter a project name or folder.");
    }
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            if path
                .join(CONFIG_FILE)
                .try_exists()
                .context("Inspect projecthub.yaml")?
            {
                Ok(WorkspaceKind::Configured)
            } else {
                Ok(WorkspaceKind::Existing)
            }
        }
        Ok(_) => bail!("The workspace path is not a directory."),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(WorkspaceKind::New),
        Err(err) => Err(err).context("Inspect workspace folder"),
    }
}

fn base() -> Style {
    Style::default().fg(TEXT)
}

fn muted() -> Style {
    base().fg(SECONDARY)
}

fn active() -> Style {
    base().fg(SELECTION).add_modifier(Modifier::BOLD)
}

fn render_field(
    frame: &mut Frame<'_>,
    area: Rect,
    label: &str,
    field: &Field,
    focused: bool,
    placeholder: &str,
) {
    let label_width = label.len() as u16;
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
            .scroll((0, offset as u16)),
        input,
    );
    if focused && input.width > 0 && input.height > 0 {
        frame.set_cursor_position(Position::new(input.x + (width - offset) as u16, input.y));
    }
}

fn picker_header(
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

fn picker_body(body: Rect) -> [Rect; 2] {
    if body.width >= 80 {
        let [list, _, detail] = Layout::horizontal([
            Constraint::Percentage(53),
            Constraint::Length(2),
            Constraint::Min(1),
        ])
        .areas(body);
        [list, detail]
    } else {
        Layout::vertical([
            Constraint::Min(1),
            Constraint::Length((body.height / 2).min(3)),
        ])
        .areas(body)
    }
}

fn render_picker<'a>(
    frame: &mut Frame<'_>,
    area: Rect,
    items: impl IntoIterator<Item = ListItem<'a>>,
    picker: &mut Picker,
    focused: bool,
) {
    let items = items.into_iter().collect::<Vec<_>>();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new("No matches. Change the search or filter.")
                .style(muted())
                .wrap(Wrap { trim: true }),
            area,
        );
    } else {
        let selected = picker.selected().min(items.len() - 1);
        picker.select(selected);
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

fn picker_detail<'a>(
    frame: &mut Frame<'_>,
    area: Rect,
    mut lines: Vec<Line<'a>>,
    error: Option<&'a str>,
) {
    if let Some(error) = error {
        lines.insert(0, Line::styled(error, base().fg(WARNING)));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
}

fn footer(frame: &mut Frame<'_>, area: Rect, action: &str, hint: &str) {
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(action, active()),
            Span::styled(format!("  {hint}"), muted()),
        ]))
        .wrap(Wrap { trim: true }),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finishing_a_search_does_not_continue_to_the_next_step() {
        let mut picker = Picker::default();
        picker.select(5);
        assert!(picker.key(KeyCode::Char('/').into(), 7, 4));
        assert!(picker.key(KeyCode::Char('g').into(), 7, 4));
        assert_eq!(picker.selected(), 0);
        assert!(picker.key(KeyCode::Enter.into(), 2, 4));
        assert!(!picker.searching);
        assert!(!picker.key(KeyCode::Enter.into(), 2, 4));
        assert!(picker.key(KeyCode::Right.into(), 2, 4));
        assert_eq!(picker.search.value, "g");
        assert_eq!(picker.filter, 1);
    }
}
