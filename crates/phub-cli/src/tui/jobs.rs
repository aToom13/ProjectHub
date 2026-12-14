//! Keep project mutations off the terminal event loop.

use std::{
    collections::BTreeMap,
    sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    thread,
};

use anyhow::{Context, Result, anyhow};
use projecthub_core::{
    desktop_export::ExportedApp, lifecycle::Hub, registry::ProjectEntry, tasks::Task,
};

use super::{Action, form::Form};

pub(super) enum Job {
    Runtime(Action, ProjectEntry),
    Register(Box<Form>),
    Apps(ProjectEntry),
    Task(ProjectEntry, String, Option<Task>),
}

pub(super) enum Finished {
    Runtime(Action, ProjectEntry, Result<()>),
    Register(Box<Form>, Result<ProjectEntry>),
    Apps(ProjectEntry, Result<BTreeMap<String, ExportedApp>>),
    Task(Result<()>),
}

impl Job {
    fn run(self) -> Finished {
        let hub = Hub::open().map_err(anyhow::Error::from);
        match self {
            Self::Runtime(action, entry) => {
                let result = hub.and_then(|hub| {
                    match action {
                        Action::Start => return Ok(hub.start(&entry, |_| {})?),
                        Action::Apply => hub.apply(&entry, |_| {}),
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
            Self::Task(entry, name, task) => Finished::Task(hub.and_then(|hub| {
                match task {
                    Some(task) => hub.set_task(&entry, &name, task),
                    None => hub.remove_task(&entry, &name),
                }?;
                Ok(())
            })),
            Self::Register(mut form) => {
                let result = hub.and_then(|hub| form.save(&hub));
                Finished::Register(form, result)
            }
        }
    }
}

pub(super) struct Jobs {
    work: SyncSender<Job>,
    finished: Receiver<Finished>,
    pub(super) busy: bool,
}

impl Jobs {
    pub(super) fn start() -> Result<Self> {
        let (work, pending) = sync_channel::<Job>(1);
        let (send, finished) = sync_channel(1);
        thread::Builder::new()
            .name("project-operation".into())
            .spawn(move || {
                while let Ok(job) = pending.recv() {
                    if send.send(job.run()).is_err() {
                        break;
                    }
                }
            })
            .context("Start project operations")?;
        Ok(Self {
            work,
            finished,
            busy: false,
        })
    }

    pub(super) fn submit(&mut self, job: Job) -> Option<Job> {
        match self.work.try_send(job) {
            Ok(()) => {
                self.busy = true;
                None
            }
            Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) => Some(job),
        }
    }

    pub(super) fn poll(&mut self) -> Result<Option<Finished>> {
        if !self.busy {
            return Ok(None);
        }
        match self.finished.try_recv() {
            Ok(job) => {
                self.busy = false;
                Ok(Some(job))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.busy = false;
                Err(anyhow!(
                    "Project operation stopped before reporting a result"
                ))
            }
        }
    }
}
