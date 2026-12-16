//! Background project overview and tmux workspace refresh workers.

use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    thread,
    time::Instant,
};

use anyhow::{Context, Result};
use projecthub_core::{
    error::CoreError,
    lifecycle::{Hub, ProjectSummary},
};

use super::{REFRESH_INTERVAL, state::Dashboard};
use crate::workspace::{Item, Workspace};

type OverviewRequest = (u64, Option<String>);
type OverviewResult = (u64, Instant, Result<Vec<ProjectSummary>, CoreError>);

pub(super) struct Overview {
    requests: SyncSender<OverviewRequest>,
    results: Receiver<OverviewResult>,
    next: Instant,
    next_seq: u64,
    min_seq: u64,
    pending: bool,
}

impl Overview {
    pub(super) fn start() -> Result<Self> {
        let (requests, work) = sync_channel::<OverviewRequest>(1);
        let (send, results) = sync_channel(1);
        thread::Builder::new()
            .name("project-overview".into())
            .spawn(move || {
                let hub = Hub::open();
                while let Ok((seq, project)) = work.recv() {
                    let started = Instant::now();
                    let overview = |hub: &Hub| match project.as_deref() {
                        Some(project) => hub.overview_with_activity(project),
                        None => hub.overview(),
                    };
                    let result = match &hub {
                        Ok(hub) => overview(hub),
                        Err(_) => Hub::open().and_then(|hub| overview(&hub)),
                    };
                    if send.send((seq, started, result)).is_err() {
                        break;
                    }
                }
            })
            .context("Start dashboard refresh")?;
        Ok(Self {
            requests,
            results,
            next: Instant::now() + REFRESH_INTERVAL,
            next_seq: 1,
            min_seq: 0,
            pending: false,
        })
    }

    /// Schedule an explicit refresh that is never dropped or superseded by older in-flight polls.
    pub(super) fn request(&mut self) {
        self.pending = true;
        self.min_seq = self.next_seq;
        self.next = Instant::now();
    }

    pub(super) fn update(&mut self, state: &mut Dashboard) -> bool {
        let mut latest = None;
        while let Ok(result) = self.results.try_recv() {
            if result.0 >= self.min_seq {
                latest = Some((result.1, result.2));
            }
        }
        if self.pending || Instant::now() >= self.next {
            let project = state
                .runtime
                .as_ref()
                .map(|panel| panel.entry.id.clone())
                .or_else(|| state.selected().map(|project| project.id.clone()));
            match self.requests.try_send((self.next_seq, project)) {
                Ok(()) => {
                    self.next_seq += 1;
                    self.pending = false;
                    self.next = Instant::now() + REFRESH_INTERVAL;
                }
                Err(TrySendError::Full(_)) => {
                    // Keep pending so explicit refreshes are dispatched as soon as the worker is free.
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.pending = false;
                    self.next = Instant::now() + REFRESH_INTERVAL;
                }
            }
        }
        if let Some((started, projects)) = latest {
            return state.update(started, projects);
        }
        false
    }
}

enum WorkspaceCmd {
    List,
    Close(String),
}

pub(super) struct WorkspaceWatcher {
    commands: SyncSender<WorkspaceCmd>,
    results: Receiver<Result<Vec<Item>, String>>,
    next: Instant,
    pending_list: bool,
}

impl WorkspaceWatcher {
    pub(super) fn start(data_path: PathBuf) -> Result<Option<Self>> {
        let Some(workspace) = Workspace::open(&data_path)? else {
            return Ok(None);
        };
        let (commands, rx) = sync_channel::<WorkspaceCmd>(8);
        let (tx, results) = sync_channel(4);
        thread::Builder::new()
            .name("workspace-watcher".into())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WorkspaceCmd::List => {
                            let res = workspace.list().map_err(|err| format!("{err:#}"));
                            if tx.send(res).is_err() {
                                break;
                            }
                        }
                        WorkspaceCmd::Close(name) => {
                            if let Err(err) = workspace.close(&name)
                                && tx.send(Err(format!("{err:#}"))).is_err()
                            {
                                break;
                            }
                            let res = workspace.list().map_err(|err| format!("{err:#}"));
                            if tx.send(res).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .context("Start workspace watcher")?;
        Ok(Some(Self {
            commands,
            results,
            next: Instant::now(),
            pending_list: true,
        }))
    }

    pub(super) fn request_refresh(&mut self) {
        self.pending_list = true;
        self.next = Instant::now();
    }

    pub(super) fn close_async(&mut self, name: String) -> Result<(), String> {
        match self.commands.try_send(WorkspaceCmd::Close(name)) {
            Ok(()) => {
                self.next = Instant::now() + REFRESH_INTERVAL;
                Ok(())
            }
            Err(TrySendError::Full(WorkspaceCmd::Close(name))) => {
                // Retry blocking send only if channel is temporarily full? No, keep non-blocking.
                let _ = name;
                self.request_refresh();
                Err("Workspace worker is busy; refresh scheduled.".into())
            }
            Err(TrySendError::Full(_)) => unreachable!(),
            Err(TrySendError::Disconnected(_)) => Err("Workspace worker stopped.".into()),
        }
    }

    pub(super) fn update(&mut self, state: &mut Dashboard) -> bool {
        let mut redraw = false;
        while let Ok(result) = self.results.try_recv() {
            match result {
                Ok(items) => {
                    if items != state.workspace_items {
                        state.workspace_items = items;
                        redraw = true;
                    }
                }
                Err(err) => {
                    state.report(err);
                    redraw = true;
                }
            }
        }
        if self.pending_list || Instant::now() >= self.next {
            match self.commands.try_send(WorkspaceCmd::List) {
                Ok(()) => {
                    self.pending_list = false;
                    self.next = Instant::now() + REFRESH_INTERVAL;
                }
                Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => {
                    self.pending_list = false;
                    self.next = Instant::now() + REFRESH_INTERVAL;
                }
            }
        }
        redraw
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn explicit_overview_refresh_is_not_dropped_when_channel_is_full_and_discards_stale_results() {
        let (requests, work) = sync_channel::<OverviewRequest>(1);
        let (send, results) = sync_channel(2);
        let mut overview = Overview {
            requests,
            results,
            next: Instant::now() + Duration::from_secs(60),
            next_seq: 1,
            min_seq: 0,
            pending: false,
        };
        let mut state = Dashboard::default();

        // Fill request channel to simulate a busy worker.
        work.try_recv().ok();
        overview.requests.try_send((0, None)).unwrap();

        // Requesting an explicit refresh must stay pending while the channel is full.
        overview.request();
        assert!(overview.pending);
        assert!(!overview.update(&mut state));
        assert!(overview.pending);

        // A stale result (seq 0 < min_seq 1) must be discarded.
        send.send((0, Instant::now(), Ok(Vec::new()))).unwrap();
        assert!(!overview.update(&mut state));
        assert!(state.refreshed.is_none());

        // Drain the full request slot so the pending explicit refresh can be sent.
        let _ = work.recv().unwrap();
        assert!(!overview.update(&mut state));
        assert!(!overview.pending);
        let (seq, _) = work.try_recv().unwrap();
        assert_eq!(seq, 1);

        // Now the fresh result (seq 1) updates dashboard state.
        send.send((1, Instant::now(), Ok(Vec::new()))).unwrap();
        assert!(overview.update(&mut state));
        assert!(state.refreshed.is_some());
    }
}
