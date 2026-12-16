//! Project registration, software selection, and terminal preferences.

mod sources;
pub(super) mod widgets;

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use anyhow::{Context, Result, bail};
use crossterm::event::{KeyCode, KeyEvent};
use projecthub_core::{
    config::{CONFIG_FILE, Capabilities, ProjectConfig, validate_name},
    import_config::{
        detect_compose_file, detect_devcontainer_file, import_compose, import_devcontainer,
    },
    lifecycle::{Hub, RegisterOptions},
    provisioning::{Base, Package, Provisioning},
    registry::ProjectEntry,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{ListItem, Paragraph, Wrap},
};
use zeroize::Zeroizing;

pub(super) use self::widgets::Field;
use self::{
    sources::{IMAGE_FILTERS, PACKAGE_FILTERS, Source, selectable_local_image},
    widgets::{
        Picker, active, base, footer, muted, picker_body, picker_detail, picker_header,
        render_field, render_picker,
    },
};
use super::{SURFACE, WARNING, security_form::SecurityForm, terminal_form::TerminalForm};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Workspace,
    Image,
    Packages,
    Security,
    Terminal,
}

impl Page {
    fn label(self) -> &'static str {
        match self {
            Self::Workspace => "Workspace",
            Self::Image => "Image",
            Self::Packages => "Software",
            Self::Security => "Security",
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageFocus {
    List,
    Reference,
}

pub(super) struct Form {
    register_only: bool,
    kind: WorkspaceKind,
    name: Field,
    path: Field,
    image: Field,
    sources: Vec<Source>,
    local_images_rx: Option<Receiver<Result<Vec<String>>>>,
    source: usize,
    security: SecurityForm,
    import_warnings: Vec<String>,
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

impl Form {
    pub(super) fn new(hub: &Hub, register: bool, selected: Option<&ProjectEntry>) -> Self {
        let templates = hub.templates();
        let error = templates.as_ref().err().map(ToString::to_string);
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
        // Load local Podman images off the UI event loop so opening the form never blocks.
        let local_images_rx = spawn_local_images_loader();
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
            local_images_rx,
            source: 0,
            security: SecurityForm::new(Capabilities::default()),
            import_warnings: Vec::new(),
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

    pub(super) fn poll_sources(&mut self) -> bool {
        let Some(rx) = &self.local_images_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(images)) => {
                self.local_images_rx = None;
                let before = self.sources.len();
                self.sources.extend(
                    images
                        .into_iter()
                        .filter(|image| selectable_local_image(image))
                        .map(Source::Local),
                );
                self.sources.len() != before
            }
            Ok(Err(err)) => {
                self.local_images_rx = None;
                if self.error.is_none() {
                    self.error = Some(err.to_string());
                    true
                } else {
                    false
                }
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.local_images_rx = None;
                false
            }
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
            Page::Security => {
                if self.source().software_base().is_some() {
                    Page::Packages
                } else {
                    Page::Image
                }
            }
            Page::Terminal if self.saved.is_some() => return true,
            Page::Terminal => {
                self.terminal = None;
                if self.kind == WorkspaceKind::Configured {
                    Page::Workspace
                } else {
                    Page::Security
                }
            }
        };
        false
    }

    pub(super) fn paste(&mut self, text: String) {
        let text = Zeroizing::new(text);
        match self.page {
            Page::Workspace => {
                self.error = None;
                self.workspace_field().insert(&text);
            }
            Page::Image if self.image_picker.searching => {
                self.error = None;
                self.image_picker.search.insert(&text);
                self.image_picker.reset();
            }
            Page::Image if self.image_focus == ImageFocus::Reference => {
                self.error = None;
                self.image.insert(&text);
            }
            Page::Packages if self.package_picker.searching => {
                self.error = None;
                self.package_picker.search.insert(&text);
                self.package_picker.reset();
            }
            Page::Terminal => {
                if let Some(terminal) = &mut self.terminal {
                    self.error = terminal.paste(text).err().map(|err| format!("{err:#}"));
                }
            }
            _ => {}
        }
    }

    pub(super) fn key(&mut self, hub: &Hub, key: KeyEvent) -> Result<bool> {
        let _ = self.poll_sources();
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
            Page::Image => self.image_key(key)?,
            Page::Packages => self.package_key(key)?,
            Page::Security => {
                self.error = None;
                if self.security.key(key) {
                    self.open_terminal(hub)?;
                }
            }
            Page::Terminal => {
                self.error = None;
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
        self.refresh_detected_imports(&path);
        Ok(())
    }

    fn refresh_detected_imports(&mut self, path: &Path) {
        self.sources.retain(|source| {
            !matches!(
                source,
                Source::ImportCompose { .. } | Source::ImportDevContainer { .. }
            )
        });
        self.source = 0;
        if self.kind != WorkspaceKind::Existing {
            return;
        }
        let mut detected = Vec::new();
        if let Some(compose) = detect_compose_file(path) {
            let file_name = compose
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("compose.yaml");
            detected.push(Source::ImportCompose {
                label: format!("Import Compose ({file_name})"),
                path: compose,
            });
        }
        if let Some(devcontainer) = detect_devcontainer_file(path) {
            let file_name = devcontainer
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("devcontainer.json");
            detected.push(Source::ImportDevContainer {
                label: format!("Import Dev Container ({file_name})"),
                path: devcontainer,
            });
        }
        if !detected.is_empty() {
            for (offset, item) in detected.into_iter().enumerate() {
                self.sources.insert(offset, item);
            }
            self.image_picker.filter = 0;
            self.image_picker.select(0);
        }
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

    fn image_key(&mut self, key: KeyEvent) -> Result<()> {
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
            KeyCode::Tab | KeyCode::BackTab if needs_reference => {
                self.image_focus = match self.image_focus {
                    ImageFocus::List => ImageFocus::Reference,
                    ImageFocus::Reference => ImageFocus::List,
                };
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
                    self.import_warnings.clear();
                    self.package_picker = Picker::default();
                }
                let default_caps = default_caps_for_source(self.source());
                match self.source() {
                    Source::ImportCompose { path: file, .. } => {
                        let ws = self.workspace();
                        let name = self.name.value.trim();
                        let report = import_compose(
                            &ws,
                            Some(file.as_path()),
                            (!name.is_empty()).then_some(name),
                            None,
                        )?;
                        self.import_warnings = report.warnings;
                        self.security = SecurityForm::new(report.config.capabilities);
                        self.page = Page::Security;
                    }
                    Source::ImportDevContainer { path: file, .. } => {
                        let ws = self.workspace();
                        let name = self.name.value.trim();
                        let report = import_devcontainer(
                            &ws,
                            Some(file.as_path()),
                            (!name.is_empty()).then_some(name),
                        )?;
                        self.import_warnings = report.warnings;
                        self.security = SecurityForm::new(report.config.capabilities);
                        self.page = Page::Security;
                    }
                    _ if self.source().software_base().is_some() => {
                        self.import_warnings.clear();
                        self.security = SecurityForm::new(default_caps);
                        self.page = Page::Packages;
                    }
                    _ => {
                        self.import_warnings.clear();
                        self.security = SecurityForm::new(default_caps);
                        self.page = Page::Security;
                    }
                }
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

    fn package_key(&mut self, key: KeyEvent) -> Result<()> {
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
            KeyCode::Enter => self.page = Page::Security,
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

    fn save_project(&self, hub: &Hub, notify: &dyn Fn(&str)) -> Result<ProjectEntry> {
        let path = self.workspace();
        if workspace_kind(&path)? != self.kind {
            bail!("The workspace changed. Go back to Workspace and check the folder.");
        }
        if self.kind == WorkspaceKind::Configured {
            return Ok(hub.init(&path, None, &RegisterOptions::default(), notify)?);
        }
        let name = self.name.value.trim();
        let mut options = RegisterOptions {
            capabilities: Some(self.security.capabilities().clone()),
            ..RegisterOptions::default()
        };
        match self.source() {
            Source::ImportCompose { path: file, .. } => {
                let report = import_compose(
                    &path,
                    Some(file.as_path()),
                    (!name.is_empty()).then_some(name),
                    None,
                )?;
                return Ok(hub.init_imported(&path, &report, &options, notify)?);
            }
            Source::ImportDevContainer { path: file, .. } => {
                let report = import_devcontainer(
                    &path,
                    Some(file.as_path()),
                    (!name.is_empty()).then_some(name),
                )?;
                return Ok(hub.init_imported(&path, &report, &options, notify)?);
            }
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
                notify,
            )?)
        } else {
            Ok(hub.create_provisioned(name, &path, &options, &provisioning, notify)?)
        }
    }

    pub(super) fn save(&mut self, hub: &Hub, notify: &dyn Fn(&str)) -> Result<ProjectEntry> {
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
            let entry = self.save_project(hub, notify)?;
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
        let _ = self.poll_sources();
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
        } else if self.source().software_base().is_none()
            && !matches!(self.page, Page::Workspace | Page::Image)
        {
            &[Page::Workspace, Page::Image, Page::Security, Page::Terminal]
        } else {
            &[
                Page::Workspace,
                Page::Image,
                Page::Packages,
                Page::Security,
                Page::Terminal,
            ]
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
            Page::Security => {
                self.security.render_with_warnings(
                    frame,
                    body,
                    "Enter Continue",
                    self.error.as_deref(),
                    &self.import_warnings,
                );
            }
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
        self.image_picker.clamp(rows.len());
        let source = rows
            .get(self.image_picker.selected())
            .map(|&index| &self.sources[index]);
        let custom = source.is_some_and(Source::asks_for_image);
        let [filters, search, body, reference, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(u16::from(custom)),
            Constraint::Length(if area.width >= 70 || area.height <= 6 {
                1
            } else {
                2
            }),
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
        if let Some(source) = source {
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
        self.package_picker.clamp(rows.len());
        let [filters, search, body, controls] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(if area.width >= 72 || area.height <= 6 {
                1
            } else {
                2
            }),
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

fn default_caps_for_source(source: &Source) -> Capabilities {
    if let Source::Template { name, .. } = source
        && let Some(template) = projecthub_core::templates::TEMPLATES
            .iter()
            .find(|t| t.name == name)
    {
        return template.access.capabilities();
    }
    Capabilities::default()
}

fn spawn_local_images_loader() -> Option<Receiver<Result<Vec<String>>>> {
    let (send, recv) = mpsc::channel();
    thread::Builder::new()
        .name("project-local-images".into())
        .spawn(move || {
            let result = Hub::open()
                .map_err(anyhow::Error::from)
                .and_then(|hub| Ok(hub.local_images()?));
            let _ = send.send(result);
        })
        .ok()?;
    Some(recv)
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

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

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

    #[test]
    fn picker_clamps_navigation_on_empty_and_non_empty_lists() {
        let mut picker = Picker::default();
        assert!(picker.key(KeyCode::End.into(), 3, 4));
        assert_eq!(picker.selected(), 2);
        assert!(picker.key(KeyCode::Down.into(), 3, 4));
        assert_eq!(picker.selected(), 2);
        assert!(picker.key(KeyCode::Down.into(), 0, 4));
        assert_eq!(picker.list.selected(), None);
        assert!(picker.key(KeyCode::Up.into(), 0, 4));
        assert_eq!(picker.list.selected(), None);
    }

    #[test]
    fn form_pages_render_at_minimum_size_without_panicking() {
        let dir = crate::tui::tests::TestDir::new("form-render");
        let hub = Hub::with_runner(
            projecthub_core::runner::SystemRunner,
            dir.path(),
            &dir.path().join("data"),
        )
        .unwrap();
        let mut form = Form::new(&hub, false, None);
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        for page in [Page::Workspace, Page::Image, Page::Packages, Page::Security] {
            form.page = page;
            terminal
                .draw(|frame| form.render(frame, frame.area()))
                .unwrap();
        }
    }

    #[test]
    fn wizard_defaults_to_isolated_and_detects_compose_and_devcontainer() {
        let dir = crate::tui::tests::TestDir::new("wizard-import");
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join(".devcontainer")).unwrap();
        fs::write(
            ws.join("compose.yaml"),
            "services:\n  app:\n    image: alpine\n",
        )
        .unwrap();
        fs::write(
            ws.join(".devcontainer/devcontainer.json"),
            "{ \"image\": \"ubuntu:24.04\" }\n",
        )
        .unwrap();

        let hub = Hub::with_runner(
            projecthub_core::runner::SystemRunner,
            dir.path(),
            &dir.path().join("data"),
        )
        .unwrap();
        let mut form = Form::new(&hub, true, None);
        assert_eq!(form.security.capabilities().preset_label(), "isolated");
        form.path.insert(&ws.to_string_lossy());
        form.prepare_workspace().unwrap();
        assert!(matches!(form.sources[0], Source::ImportCompose { .. }));
        assert!(matches!(form.sources[1], Source::ImportDevContainer { .. }));
    }
}
