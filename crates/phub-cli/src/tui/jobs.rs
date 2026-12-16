//! Keep project mutations and blocking runtime/tmux calls off the terminal event loop.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    thread,
};

use anyhow::{Context, Result, anyhow};
use projecthub_core::{
    config::{Capabilities, SecurityPatch},
    desktop_export::ExportedApp,
    lifecycle::Hub,
    registry::ProjectEntry,
    tasks::Task,
};

use super::{Action, form::Form, shell_pty_size};
use crate::{terminal_session::Session, workspace::Workspace};

const MAX_PROGRESS_CHARS: usize = 160;

pub(super) struct OpenedSessions {
    pub(super) sessions: Vec<Session>,
    pub(super) focus_existing: bool,
}

pub(super) enum Job {
    Runtime(Action, ProjectEntry),
    Register(Box<Form>),
    Apps(ProjectEntry),
    OpenApp(ProjectEntry, String),
    Task(ProjectEntry, String, Option<Task>),
    Security(ProjectEntry, SecurityPatch),
    OpenShell {
        entry: ProjectEntry,
        size: (u16, u16),
        new_tab: bool,
        attached_workspaces: Vec<String>,
        use_workspace: bool,
    },
}

pub(super) enum Finished {
    Runtime(Action, ProjectEntry, Result<()>),
    Register(Box<Form>, Result<ProjectEntry>),
    Apps(ProjectEntry, Result<BTreeMap<String, ExportedApp>>),
    OpenApp(String, Result<bool>),
    Task(Result<()>),
    Security(ProjectEntry, Result<(Capabilities, bool)>),
    OpenShell(ProjectEntry, Result<OpenedSessions>),
}

impl Job {
    pub(super) fn label(&self) -> String {
        match self {
            Self::Runtime(action, entry) => {
                let operation = match action {
                    Action::Start => "Starting",
                    Action::Apply => "Applying",
                    Action::Stop => "Stopping",
                    Action::Clean => "Cleaning",
                    Action::Remove => "Removing",
                };
                format!("{operation} {}", entry.name)
            }
            Self::Register(_) => "Saving project registration".into(),
            Self::Apps(entry) => format!("Loading applications for {}", entry.name),
            Self::OpenApp(_, name) => format!("Launching {name}"),
            Self::Task(..) => "Saving task settings".into(),
            Self::Security(entry, _) => format!("Updating security for {}", entry.name),
            Self::OpenShell { entry, .. } => format!("Opening shell for {}", entry.name),
        }
    }

    fn run(self, data_path: &Path, progress: &SyncSender<String>) -> Finished {
        let hub = Hub::open().map_err(anyhow::Error::from);
        let notify = |message: &str| {
            if let Some(clean) = sanitize_progress(message) {
                let _ = progress.try_send(clean);
            }
        };
        match self {
            Self::Runtime(action, entry) => {
                let result = hub.and_then(|hub| {
                    match action {
                        Action::Start => return Ok(hub.start(&entry, notify)?),
                        Action::Apply => hub.apply(&entry, notify),
                        Action::Stop => hub.stop(&entry),
                        Action::Clean => hub.clean(&entry),
                        Action::Remove => {
                            crate::workspace::close_project(&hub, &entry)?;
                            return Ok(hub.delete(&entry)?);
                        }
                    }?;
                    crate::workspace::close_project(&hub, &entry)
                });
                Finished::Runtime(action, entry, result)
            }
            Self::Apps(entry) => {
                let result = hub.and_then(|hub| Ok(hub.exported_apps(&entry)?));
                Finished::Apps(entry, result)
            }
            Self::OpenApp(entry, name) => {
                let result = Workspace::open(data_path)
                    .and_then(|ws| ws.context("Install tmux to launch background applications"))
                    .and_then(|ws| ws.open_app(&entry, data_path, &name));
                Finished::OpenApp(name, result)
            }
            Self::Task(entry, name, task) => Finished::Task(hub.and_then(|hub| {
                match task {
                    Some(task) => hub.set_task(&entry, &name, task),
                    None => hub.remove_task(&entry, &name),
                }?;
                Ok(())
            })),
            Self::Security(entry, patch) => {
                let result = hub.and_then(|hub| {
                    let caps = hub.update_security(&entry, &patch, notify)?;
                    let drift = hub.status(&entry)?.drift;
                    Ok((caps, drift))
                });
                Finished::Security(entry, result)
            }
            Self::Register(mut form) => {
                let result = hub.and_then(|hub| form.save(&hub, &notify));
                Finished::Register(form, result)
            }
            Self::OpenShell {
                entry,
                size,
                new_tab,
                attached_workspaces,
                use_workspace,
            } => {
                let result = open_shell_worker(
                    &entry,
                    data_path,
                    size,
                    new_tab,
                    &attached_workspaces,
                    use_workspace,
                );
                Finished::OpenShell(entry, result)
            }
        }
    }
}

fn open_shell_worker(
    entry: &ProjectEntry,
    data_path: &Path,
    size: (u16, u16),
    new_tab: bool,
    attached_workspaces: &[String],
    use_workspace: bool,
) -> Result<OpenedSessions> {
    if use_workspace && let Some(workspace) = Workspace::open(data_path)? {
        let items = workspace.list()?;
        let mut sessions = Vec::new();
        for item in items
            .into_iter()
            .filter(|item| item.project == entry.id && item.app.is_none())
        {
            if !attached_workspaces.iter().any(|name| name == &item.name) {
                sessions.push(Session::attach(entry.clone(), &workspace, item.name, size)?);
            }
        }
        if !new_tab && (!attached_workspaces.is_empty() || !sessions.is_empty()) {
            return Ok(OpenedSessions {
                sessions,
                focus_existing: true,
            });
        }
        let name = workspace.open_shell(entry, data_path, shell_pty_size(size))?;
        sessions.push(Session::attach(entry.clone(), &workspace, name, size)?);
        return Ok(OpenedSessions {
            sessions,
            focus_existing: false,
        });
    }
    Ok(OpenedSessions {
        sessions: vec![Session::open(entry.clone(), size)?],
        focus_existing: false,
    })
}

pub(super) struct Jobs {
    work: SyncSender<Job>,
    finished: Receiver<Finished>,
    progress: Receiver<String>,
    pub(super) busy: bool,
    pub(super) active_label: Option<String>,
    pub(super) progress_detail: Option<String>,
    pub(super) cancel_requested: bool,
}

impl Jobs {
    pub(super) fn start(data_path: PathBuf) -> Result<Self> {
        let (work, pending) = sync_channel::<Job>(1);
        let (send, finished) = sync_channel(1);
        let (progress_tx, progress) = sync_channel(32);
        thread::Builder::new()
            .name("project-operation".into())
            .spawn(move || {
                while let Ok(job) = pending.recv() {
                    let result = job.run(&data_path, &progress_tx);
                    if send.send(result).is_err() {
                        break;
                    }
                }
            })
            .context("Start project operations")?;
        Ok(Self {
            work,
            finished,
            progress,
            busy: false,
            active_label: None,
            progress_detail: None,
            cancel_requested: false,
        })
    }

    pub(super) fn submit(&mut self, job: Job) -> Option<Job> {
        let label = job.label();
        while self.progress.try_recv().is_ok() {}
        match self.work.try_send(job) {
            Ok(()) => {
                self.busy = true;
                self.active_label = Some(label);
                self.progress_detail = None;
                self.cancel_requested = false;
                None
            }
            Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) => Some(job),
        }
    }

    pub(super) fn poll_progress(&mut self) -> Option<String> {
        if !self.busy {
            return None;
        }
        let mut latest = None;
        while let Ok(message) = self.progress.try_recv() {
            latest = Some(message);
        }
        if let Some(message) = latest {
            let changed = self.progress_detail.as_deref() != Some(message.as_str());
            self.progress_detail = Some(message);
            if changed {
                return Some(self.status_message());
            }
        }
        None
    }

    pub(super) fn request_cancel(&mut self) -> String {
        if self.busy {
            self.cancel_requested = true;
        }
        self.status_message()
    }

    pub(super) fn status_message(&self) -> String {
        let label = self.active_label.as_deref().unwrap_or("Working");
        if self.cancel_requested {
            format!(
                "Cancelling {label}… waiting for current step to finish safely (Ctrl+C to quit)."
            )
        } else if let Some(detail) = &self.progress_detail {
            format!("{label}: {detail}")
        } else {
            format!("{label}…")
        }
    }

    pub(super) fn poll(&mut self) -> Result<Option<(Finished, bool)>> {
        if !self.busy {
            return Ok(None);
        }
        match self.finished.try_recv() {
            Ok(job) => {
                let _ = self.poll_progress();
                self.busy = false;
                self.active_label = None;
                self.progress_detail = None;
                let cancelled = std::mem::take(&mut self.cancel_requested);
                Ok(Some((job, cancelled)))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.busy = false;
                self.active_label = None;
                self.progress_detail = None;
                self.cancel_requested = false;
                Err(anyhow!(
                    "Project operation stopped before reporting a result"
                ))
            }
        }
    }
}

pub(super) fn sanitize_progress(raw: &str) -> Option<String> {
    let mut clean = String::with_capacity(raw.len().min(MAX_PROGRESS_CHARS));
    let mut chars = raw.chars().peekable();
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
                        if next == '\x07' || (next == '\x1b' && chars.peek() == Some(&'\\')) {
                            if next == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if ch.is_control() {
            if matches!(ch, '\r' | '\n' | '\t') && !clean.ends_with(' ') {
                clean.push(' ');
            }
            continue;
        }
        if clean.chars().count() < MAX_PROGRESS_CHARS {
            clean.push(ch);
        }
    }
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_progress_strips_ansi_and_collapses_whitespace() {
        assert_eq!(
            sanitize_progress("\x1b[32mStarting container\x1b[0m\r\n").as_deref(),
            Some("Starting container")
        );
        assert_eq!(sanitize_progress("   \n\t "), None);
    }

    #[test]
    fn jobs_tracks_progress_and_cancellation_status() {
        let (work, _pending) = sync_channel::<Job>(1);
        let (fin_tx, finished) = sync_channel(1);
        let (prog_tx, progress) = sync_channel(8);
        let mut jobs = Jobs {
            work,
            finished,
            progress,
            busy: false,
            active_label: None,
            progress_detail: None,
            cancel_requested: false,
        };
        let entry: ProjectEntry = serde_json::from_value(serde_json::json!({
            "id": "11111111",
            "name": "demo",
            "workspace_path": "/tmp/demo",
            "container_name": "phub-demo-11111111",
            "template": null,
            "created_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(
            jobs.submit(Job::Runtime(Action::Apply, entry.clone()))
                .is_none()
        );
        assert!(jobs.busy);
        assert_eq!(jobs.status_message(), "Applying demo…");

        prog_tx.send("Building Containerfile".into()).unwrap();
        assert_eq!(
            jobs.poll_progress().as_deref(),
            Some("Applying demo: Building Containerfile")
        );

        let cancel_msg = jobs.request_cancel();
        assert!(cancel_msg.contains("Cancelling Applying demo"));
        assert!(jobs.cancel_requested);

        fin_tx
            .send(Finished::Runtime(Action::Apply, entry, Ok(())))
            .unwrap();
        let (_, cancelled) = jobs.poll().unwrap().unwrap();
        assert!(cancelled);
        assert!(!jobs.busy);
    }
}
