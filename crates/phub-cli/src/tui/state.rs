//! Dashboard UI state, list selection clamping, and key state transitions.

use std::{path::Path, time::Instant};

use anyhow::{Context, Result, bail};
use crossterm::event::{self, KeyCode, KeyModifiers};
use projecthub_core::{
    config::ProjectConfig,
    desktop_export::ExportedApp,
    error::CoreError,
    lifecycle::{Hub, ProjectSummary},
    registry::ProjectEntry,
};
use ratatui::widgets::ListState;

use super::{
    commands::Palette,
    form::Form,
    jobs::{Job, Jobs},
    overview::Overview,
    runtime::RuntimePanel,
    security_form::SecurityModal,
    task_form::TaskForm,
};
use crate::{terminal_session::Session, workspace::Item};

pub(super) fn clamp_list_state(state: &mut ListState, len: usize) {
    let selected = if len == 0 {
        None
    } else {
        Some(state.selected().unwrap_or(0).min(len - 1))
    };
    state.select(selected);
}

pub(super) fn select_next_clamped(state: &mut ListState, len: usize) {
    if len == 0 {
        state.select(None);
    } else {
        let next = state.selected().map_or(0, |index| (index + 1).min(len - 1));
        state.select(Some(next));
    }
}

pub(super) fn select_previous_clamped(state: &mut ListState, len: usize) {
    if len == 0 {
        state.select(None);
    } else {
        let prev = state
            .selected()
            .map_or(0, |index| index.min(len - 1).saturating_sub(1));
        state.select(Some(prev));
    }
}

pub(super) fn select_first_clamped(state: &mut ListState, len: usize) {
    state.select((len > 0).then_some(0));
}

pub(super) fn select_last_clamped(state: &mut ListState, len: usize) {
    state.select(len.checked_sub(1));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Start,
    Apply,
    Stop,
    Clean,
    Remove,
}

pub(super) struct Confirmation {
    pub(super) action: Action,
    pub(super) entry: ProjectEntry,
    pub(super) typed: String,
    pub(super) mismatch: bool,
}

impl Confirmation {
    pub(super) fn new(action: Action, entry: ProjectEntry) -> Self {
        Self {
            action,
            entry,
            typed: String::new(),
            mismatch: false,
        }
    }

    pub(super) fn key(&mut self, key: event::KeyEvent) -> bool {
        if self.action != Action::Remove {
            return matches!(key.code, KeyCode::Char('y' | 'Y'));
        }
        if key.code == KeyCode::Enter {
            self.mismatch = self.typed != self.entry.name;
            return !self.mismatch;
        }
        match key.code {
            KeyCode::Backspace => {
                self.typed.pop();
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && (c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
                    && self.typed.len() < 48 =>
            {
                self.typed.push(c)
            }
            _ => return false,
        }
        self.mismatch = false;
        false
    }
}

#[derive(Default)]
pub(super) struct Dashboard {
    pub(super) persistent: bool,
    pub(super) apps: Option<Apps>,
    pub(super) workspace_items: Vec<Item>,
    pub(super) palette: Option<Palette>,
    pub(super) projects: Vec<ProjectSummary>,
    pub(super) selection: ListState,
    pub(super) confirm: Option<Confirmation>,
    pub(super) form: Option<Form>,
    pub(super) runtime: Option<RuntimePanel>,
    pub(super) security: Option<SecurityModal>,
    pub(super) task_form: Option<TaskForm>,
    pub(super) message: Option<(bool, String)>,
    pub(super) refresh_error: Option<String>,
    pub(super) refreshed: Option<Instant>,
    pub(super) pending_selection: Option<SelectionRequest>,
}

pub(super) struct Apps {
    pub(super) entry: ProjectEntry,
    pub(super) items: Vec<(String, ExportedApp)>,
    pub(super) selection: ListState,
}

impl Apps {
    pub(super) fn new(entry: ProjectEntry, items: Vec<(String, ExportedApp)>) -> Self {
        let mut selection = ListState::default();
        select_first_clamped(&mut selection, items.len());
        Self {
            entry,
            items,
            selection,
        }
    }

    pub(super) fn key(&mut self, code: KeyCode, jobs: &mut Jobs) -> Option<String> {
        let len = self.items.len();
        match code {
            KeyCode::Up | KeyCode::Char('k') => select_previous_clamped(&mut self.selection, len),
            KeyCode::Down | KeyCode::Char('j') => select_next_clamped(&mut self.selection, len),
            KeyCode::Home => select_first_clamped(&mut self.selection, len),
            KeyCode::End => select_last_clamped(&mut self.selection, len),
            KeyCode::Enter => {
                clamp_list_state(&mut self.selection, len);
                if let Some((name, _)) = self
                    .selection
                    .selected()
                    .and_then(|index| self.items.get(index))
                {
                    let job = Job::OpenApp(self.entry.clone(), name.clone());
                    let label = format!("{}…", job.label());
                    if jobs.submit(job).is_some() {
                        return Some("Project operations are unavailable".into());
                    }
                    return Some(label);
                }
            }
            _ => {}
        }
        None
    }
}

pub(super) enum SelectionRequest {
    Focus(String),
    Registered(String),
}

impl SelectionRequest {
    fn name(&self) -> &str {
        match self {
            Self::Focus(name) | Self::Registered(name) => name,
        }
    }
}

impl Dashboard {
    pub(super) fn selected(&self) -> Option<&ProjectSummary> {
        self.selection
            .selected()
            .and_then(|index| self.projects.get(index))
    }

    pub(super) fn clamp_selection(&mut self) {
        clamp_list_state(&mut self.selection, self.projects.len());
    }

    pub(super) fn handle_main_key(
        &mut self,
        hub: &Hub,
        jobs: &mut Jobs,
        overview: &mut Overview,
        code: KeyCode,
    ) -> MainKeyEffect {
        let len = self.projects.len();
        match code {
            KeyCode::Char(':') => self.palette = Some(Palette::new()),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cancel_selection_request();
                select_next_clamped(&mut self.selection, len);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.cancel_selection_request();
                select_previous_clamped(&mut self.selection, len);
            }
            KeyCode::Home => {
                self.cancel_selection_request();
                select_first_clamped(&mut self.selection, len);
            }
            KeyCode::End => {
                self.cancel_selection_request();
                select_last_clamped(&mut self.selection, len);
            }
            KeyCode::Char('r') => {
                overview.request();
                self.message = None;
            }
            KeyCode::Char('v' | 'b') if self.selected().is_some() => {
                match self.resolve_selected(hub) {
                    Ok(entry) if code == KeyCode::Char('v') => {
                        self.runtime = Some(RuntimePanel::new(entry));
                        self.message = None;
                        overview.request();
                    }
                    Ok(entry) => self.submit(jobs, Job::Runtime(Action::Start, entry)),
                    Err(err) => self.report(err),
                }
            }
            KeyCode::Char('n' | 'i') => {
                let register = code == KeyCode::Char('i');
                if register && self.selected().is_some() {
                    match self.resolve_selected(hub) {
                        Ok(entry) => self.form = Some(Form::new(hub, register, Some(&entry))),
                        Err(err) => self.report(err),
                    }
                } else {
                    self.form = Some(Form::new(hub, register, None));
                }
            }
            KeyCode::Char('s' | 'c' | 'd') if self.selected().is_some() => {
                match self.resolve_selected(hub) {
                    Ok(entry) => {
                        let action = match code {
                            KeyCode::Char('s') => Action::Stop,
                            KeyCode::Char('c') => Action::Clean,
                            _ => Action::Remove,
                        };
                        self.confirm = Some(Confirmation::new(action, entry));
                    }
                    Err(err) => {
                        self.report(err);
                        overview.request();
                    }
                }
            }
            KeyCode::Char('a') if self.selected().is_some() => match self.resolve_selected(hub) {
                Ok(entry) => self.submit(jobs, Job::Apps(entry)),
                Err(err) => self.report(err),
            },
            KeyCode::Char('x') if self.selected().is_some() => match self.resolve_selected(hub) {
                Ok(entry) => match ProjectConfig::load(&entry.workspace_path) {
                    Ok(config) => {
                        self.security = Some(SecurityModal::open(entry, config.capabilities));
                        self.message = None;
                    }
                    Err(err) => self.report(err),
                },
                Err(err) => self.report(err),
            },
            KeyCode::Char('t') if self.selected().is_some() => match self.resolve_selected(hub) {
                Ok(entry) => return MainKeyEffect::OpenTab(entry),
                Err(err) => self.report(err),
            },
            KeyCode::Enter if self.selected().is_some() => match self.resolve_selected(hub) {
                Ok(entry) => return MainKeyEffect::OpenProject(entry),
                Err(err) => self.report(err),
            },
            _ => {}
        }
        MainKeyEffect::None
    }

    pub(super) fn runtime_key(&mut self, hub: &Hub, jobs: &mut Jobs, code: KeyCode) {
        let Some(panel) = &mut self.runtime else {
            return;
        };
        if panel.removing.is_some() {
            if code == KeyCode::Char('y')
                && let Some(name) = panel.removing.take()
            {
                let entry = panel.entry.clone();
                self.submit(jobs, Job::Task(entry, name, None));
            }
            return;
        }
        let tasks = self
            .projects
            .iter()
            .find(|project| project.id == panel.entry.id)
            .and_then(|project| project.activity.as_ref())
            .map(|activity| activity.tasks.as_slice())
            .unwrap_or_default();
        let previous = panel.task_selection.selected().unwrap_or(0);
        let move_by = match code {
            KeyCode::Up => -1,
            KeyCode::Down => 1,
            KeyCode::PageUp => -8,
            KeyCode::PageDown => 8,
            _ => 0,
        };
        match code {
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                panel.tasks = !panel.tasks;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown if panel.tasks => {
                if tasks.is_empty() {
                    panel.task_selection.select(None);
                } else {
                    panel.task_selection.select(Some(
                        previous
                            .min(tasks.len() - 1)
                            .saturating_add_signed(move_by)
                            .min(tasks.len() - 1),
                    ));
                }
            }
            KeyCode::Home if panel.tasks => {
                select_first_clamped(&mut panel.task_selection, tasks.len());
            }
            KeyCode::End if panel.tasks => {
                select_last_clamped(&mut panel.task_selection, tasks.len());
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                panel.scroll = panel.scroll.saturating_add_signed(move_by as i16);
            }
            KeyCode::Home => panel.scroll = 0,
            KeyCode::End => panel.scroll = u16::MAX,
            KeyCode::Char('n') if panel.tasks => self.task_form = Some(TaskForm::open(None)),
            KeyCode::Enter | KeyCode::Char('e') if panel.tasks => {
                if let Some(row) = tasks.get(previous) {
                    match hub.configured_tasks(&panel.entry) {
                        Ok(mut entries) => {
                            if let Some(task) = entries.remove(&row.name) {
                                self.task_form = Some(TaskForm::open(Some((&row.name, task))));
                            }
                        }
                        Err(err) => self.report(err),
                    }
                }
            }
            KeyCode::Char('d') if panel.tasks => {
                panel.removing = tasks.get(previous).map(|task| task.name.clone())
            }
            KeyCode::Char('a') if panel.tasks => {
                self.confirm = Some(Confirmation::new(Action::Apply, panel.entry.clone()))
            }
            KeyCode::Char('b') if !panel.tasks => {
                let entry = panel.entry.clone();
                self.submit(jobs, Job::Runtime(Action::Start, entry));
            }
            KeyCode::Char('s') if !panel.tasks => {
                self.confirm = Some(Confirmation::new(Action::Stop, panel.entry.clone()))
            }
            KeyCode::Char('x') if !panel.tasks => {
                match ProjectConfig::load(&panel.entry.workspace_path) {
                    Ok(config) => {
                        self.security = Some(SecurityModal::open(
                            panel.entry.clone(),
                            config.capabilities,
                        ));
                        self.message = None;
                    }
                    Err(err) => self.report(err),
                }
            }
            _ => {}
        }
    }

    pub(super) fn select(&mut self, name: &str) -> bool {
        if let Some(index) = self
            .projects
            .iter()
            .position(|project| project.name == name)
        {
            self.cancel_selection_request();
            self.selection.select(Some(index));
            true
        } else {
            false
        }
    }

    pub(super) fn cancel_selection_request(&mut self) {
        if self.pending_selection.take().is_some() {
            self.message = None;
        }
    }

    pub(super) fn resolve_selected(&self, hub: &Hub) -> Result<ProjectEntry> {
        let project = self.selected().context("Select a project first")?;
        let entry = hub.resolve(Some(&project.name), Path::new(""))?;
        if project.id != entry.id {
            bail!(
                "{} was replaced. Refresh and select it again.",
                project.name
            );
        }
        Ok(entry)
    }

    pub(super) fn update(
        &mut self,
        started: Instant,
        projects: Result<Vec<ProjectSummary>, CoreError>,
    ) -> bool {
        if self.refreshed.is_some_and(|last| last > started) {
            return false;
        }
        let loading = self.refreshed.replace(started).is_none();
        match projects {
            Ok(mut projects) => {
                projects.sort_by(|a, b| a.name.cmp(&b.name));
                if !loading
                    && projects == self.projects
                    && self.refresh_error.is_none()
                    && self.pending_selection.is_none()
                {
                    self.clamp_selection();
                    return false;
                }
                let find = |name: &str| projects.iter().position(|project| project.name == name);
                let requested = self.pending_selection.take();
                let index = requested.as_ref().and_then(|request| find(request.name()));
                self.message = match requested {
                    Some(SelectionRequest::Registered(name)) if index.is_some() => {
                        Some((false, format!("{name} ready. Press Enter to open a shell.")))
                    }
                    Some(SelectionRequest::Registered(name)) => {
                        Some((true, format!("{name} is no longer registered.")))
                    }
                    _ => self.message.take(),
                };
                let index =
                    index.or_else(|| self.selected().and_then(|project| find(&project.name)));
                self.selection
                    .select(index.or_else(|| (!projects.is_empty()).then_some(0)));
                self.projects = projects;
                self.clamp_selection();
                self.refresh_error = None;
            }
            Err(err) => {
                let error = err.to_string();
                let message_changed =
                    self.pending_selection.is_some() && self.message.take().is_some();
                if self.refresh_error.as_deref() == Some(error.as_str()) {
                    return message_changed;
                }
                self.refresh_error = Some(error);
            }
        }
        true
    }

    pub(super) fn report(&mut self, err: impl ToString) {
        self.message = Some((true, err.to_string()));
    }

    pub(super) fn submit(&mut self, jobs: &mut Jobs, job: Job) {
        match jobs.submit(job) {
            None => self.message = Some((false, jobs.status_message())),
            Some(Job::Register(mut form)) => {
                form.report(anyhow::anyhow!("Project operations are unavailable"));
                self.form = Some(*form);
            }
            Some(_) => self.report("Project operations are unavailable"),
        }
    }

    pub(super) fn runtime_finished(
        &mut self,
        action: Action,
        entry: &ProjectEntry,
        result: Result<()>,
    ) {
        self.message = Some(match result {
            Ok(()) => match action {
                Action::Start => (false, format!("Started {}.", entry.name)),
                Action::Apply => (false, format!("Applied settings for {}.", entry.name)),
                Action::Clean => (
                    false,
                    format!("Cleaned {}. Project files kept.", entry.name),
                ),
                Action::Stop => (false, format!("Stopped {}.", entry.name)),
                Action::Remove => (false, format!("Removed {}.", entry.name)),
            },
            Err(err) => (true, format!("{err:#}")),
        });
    }
}

pub(super) enum MainKeyEffect {
    None,
    OpenProject(ProjectEntry),
    OpenTab(ProjectEntry),
}

pub(super) fn submit_runtime(
    state: &mut Dashboard,
    jobs: &mut Jobs,
    sessions: &mut Vec<Session>,
    action: Action,
    entry: ProjectEntry,
) {
    // These actions close local shells before asking Podman to stop their runtime.
    // Even a failed operation can leave the shell closed. The user can reopen it.
    sessions.retain(|shell| shell.entry.id != entry.id);
    state.submit(jobs, Job::Runtime(action, entry));
}

#[cfg(test)]
mod tests {
    use std::fs;

    use projecthub_core::{provisioning::Base, runner::SystemRunner};

    use super::*;

    #[test]
    fn removing_a_project_requires_its_exact_name() {
        let entry = serde_json::from_value(serde_json::json!({
            "id": "11111111",
            "name": "robot",
            "workspace_path": "/tmp/robot",
            "container_name": "phub-robot-11111111",
            "template": null,
            "created_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        let mut confirm = Confirmation::new(Action::Remove, entry);
        for character in "yes".chars() {
            assert!(!confirm.key(KeyCode::Char(character).into()));
        }
        assert!(!confirm.key(KeyCode::Enter.into()));
        assert!(confirm.mismatch);
        confirm.typed.clear();
        for character in "robot".chars() {
            assert!(!confirm.key(KeyCode::Char(character).into()));
        }
        assert!(confirm.key(KeyCode::Enter.into()));
        assert!(!confirm.mismatch);
    }

    #[test]
    fn refresh_errors_stay_visible_and_manual_selection_cancels_a_pending_choice() {
        let mut state = Dashboard {
            projects: vec![ProjectSummary {
                id: "11111111".into(),
                name: "alpha".into(),
                template: None,
                image: None,
                config_error: None,
                setup_pending: false,
                state: "running".into(),
                services: Default::default(),
                activity: None,
                home_bytes: None,
            }],
            message: Some((false, "Refreshing projects…".into())),
            refresh_error: Some("Podman is unavailable".into()),
            pending_selection: Some(SelectionRequest::Focus("beta".into())),
            ..Default::default()
        };
        assert!(state.update(
            Instant::now(),
            Err(CoreError::Invalid("Podman is unavailable".into()))
        ));
        assert!(state.message.is_none());
        assert_eq!(
            state.refresh_error.as_deref(),
            Some("Podman is unavailable")
        );
        assert!(state.select("alpha"));
        assert!(state.pending_selection.is_none());
    }

    #[test]
    fn list_state_clamping_prevents_out_of_bounds_on_dashboard_and_apps() {
        let mut list = ListState::default();
        select_last_clamped(&mut list, 3);
        assert_eq!(list.selected(), Some(2));
        select_next_clamped(&mut list, 3);
        assert_eq!(list.selected(), Some(2));
        select_previous_clamped(&mut list, 3);
        assert_eq!(list.selected(), Some(1));
        clamp_list_state(&mut list, 1);
        assert_eq!(list.selected(), Some(0));
        select_next_clamped(&mut list, 0);
        assert_eq!(list.selected(), None);
        select_last_clamped(&mut list, 0);
        assert_eq!(list.selected(), None);

        let entry: ProjectEntry = serde_json::from_value(serde_json::json!({
            "id": "11111111",
            "name": "alpha",
            "workspace_path": "/tmp/alpha",
            "container_name": "phub-alpha-11111111",
            "template": null,
            "created_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        let empty_apps = Apps::new(entry, Vec::new());
        assert_eq!(empty_apps.selection.selected(), None);
    }

    #[test]
    fn pressing_s_on_main_list_enters_stop_confirmation_instead_of_stopping_immediately() {
        let dir = crate::tui::tests::TestDir::new("stop-confirm");
        let home = dir.path().join("home");
        let data = dir.path().join("data");
        let ws = dir.path().join("alpha");
        fs::create_dir_all(&home).unwrap();
        let hub = Hub::with_runner(SystemRunner, &home, &data).unwrap();
        let entry = hub
            .create_provisioned(
                "alpha",
                &ws,
                &Default::default(),
                &projecthub_core::provisioning::Provisioning {
                    base: Some(Base::Ubuntu2404),
                    packages: &[],
                    excluded_defaults: &[],
                },
                |_| {},
            )
            .unwrap();

        let mut state = Dashboard {
            projects: vec![ProjectSummary {
                id: entry.id.clone(),
                name: entry.name.clone(),
                template: None,
                image: Some("ubuntu".into()),
                config_error: None,
                setup_pending: false,
                state: "running".into(),
                services: Default::default(),
                activity: None,
                home_bytes: None,
            }],
            ..Default::default()
        };
        state.selection.select(Some(0));

        let mut jobs = Jobs::start(data).unwrap();
        let mut overview = Overview::start().unwrap();

        let effect = state.handle_main_key(&hub, &mut jobs, &mut overview, KeyCode::Char('s'));
        assert!(matches!(effect, MainKeyEffect::None));
        assert!(!jobs.busy);
        let confirm = state
            .confirm
            .as_ref()
            .expect("pressing 's' should open Stop confirmation");
        assert!(confirm.action == Action::Stop);
        assert_eq!(confirm.entry.id, entry.id);
    }
}
