//! Project dashboard and isolated shell workspace.

mod commands;
mod form;
mod jobs;
mod overview;
mod render;
mod runtime;
mod security_form;
mod state;
mod task_form;
mod terminal_form;

use std::{
    env,
    io::{self, IsTerminal, Stdout},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use crossterm::{
    cursor::{MoveTo, Show},
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use projecthub_core::{lifecycle::Hub, registry::ProjectEntry, terminal::Emulator};
use ratatui::{Terminal, backend::CrosstermBackend, style::Color};

use self::{
    jobs::{Finished, Job, Jobs},
    overview::{Overview, WorkspaceWatcher},
    render::render,
    state::{
        Action, Apps, Confirmation, Dashboard, MainKeyEffect, SelectionRequest, submit_runtime,
    },
};
use crate::{
    terminal_session::{Request, Session},
    workspace::Workspace,
};

const BACKGROUND: Color = Color::Rgb(21, 32, 47);
const SURFACE: Color = Color::Rgb(31, 48, 68);
const TEXT: Color = Color::Rgb(233, 242, 253);
const SECONDARY: Color = Color::Rgb(169, 190, 213);
const SELECTION: Color = Color::Rgb(144, 233, 219);
const WARNING: Color = Color::Rgb(255, 178, 165);

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const FRAME_INTERVAL: Duration = Duration::from_millis(35);

/// Compute the PTY `(columns, rows)` excluding the TUI's 1-row footer.
pub(crate) fn shell_pty_size((columns, rows): (u16, u16)) -> (u16, u16) {
    (columns.max(1), rows.saturating_sub(1).max(1))
}

pub(crate) fn run(hub: &Hub, project: Option<&str>) -> Result<i32> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("phub tui needs a terminal; use phub list for pipelines");
    }
    let mut screen = Screen::open().context("Open ProjectHub terminal")?;
    let mut state = Dashboard::default();
    let mut overview = Overview::start()?;
    overview.request();
    let mut jobs = Jobs::start(hub.data_path().to_path_buf())?;
    let mut workspace_watcher = WorkspaceWatcher::start(hub.data_path().to_path_buf())?;
    state.persistent = workspace_watcher.is_some();
    if workspace_watcher.is_none() {
        state.message = Some((
            false,
            "Install tmux for reattachable tabs and background apps.".into(),
        ));
    }
    let mut sessions = Vec::<Session>::new();
    let mut command = None::<(Session<()>, Option<String>)>;
    let mut size = terminal::size()?;
    let mut active = if let Some(name) = project {
        state.pending_selection = Some(SelectionRequest::Focus(name.to_owned()));
        let workspace = Workspace::open(hub.data_path())?;
        Some(open_entry_initial(
            hub,
            workspace.as_ref(),
            &mut sessions,
            hub.resolve(Some(name), Path::new(""))?,
            size,
        )?)
    } else {
        None
    };
    let mut windows = Vec::<Window>::new();
    let mut redraw = true;
    let mut displayed_shell = false;

    loop {
        if let Some(watcher) = &mut workspace_watcher {
            redraw |= watcher.update(&mut state);
        }
        redraw |= overview.update(&mut state);
        if let Some(form) = &mut state.form {
            redraw |= form.poll_sources();
        }
        if jobs.busy {
            if let Some(status) = jobs.poll_progress() {
                state.message = Some((false, status));
                redraw = true;
            }
            match jobs.poll() {
                Ok(Some((Finished::Runtime(action, entry, result), _cancelled))) => {
                    if result.is_ok() && action == Action::Remove {
                        windows.retain_mut(|window| {
                            if window.id == entry.id {
                                let _ = window.child.kill();
                                let _ = window.child.wait();
                                false
                            } else {
                                true
                            }
                        });
                    }
                    state.runtime_finished(action, &entry, result);
                    overview.request();
                    if let Some(watcher) = &mut workspace_watcher {
                        watcher.request_refresh();
                    }
                    redraw = true;
                }
                Ok(Some((Finished::Apps(entry, result), cancelled))) => {
                    state.message = None;
                    if cancelled {
                        state.message = Some((false, "Cancelled loading applications.".into()));
                    } else {
                        match result {
                            Ok(apps) => {
                                state.apps = Some(Apps::new(entry, apps.into_iter().collect()))
                            }
                            Err(err) => state.report(err),
                        }
                    }
                    redraw = true;
                }
                Ok(Some((Finished::OpenApp(name, result), cancelled))) => {
                    if cancelled {
                        state.message = Some((false, format!("Cancelled opening {name}.")));
                    } else {
                        match result {
                            Ok(_) => {
                                state.message = Some((false, format!("Started {name}.")));
                                if let Some(watcher) = &mut workspace_watcher {
                                    watcher.request_refresh();
                                }
                            }
                            Err(err) => state.report(err),
                        }
                    }
                    redraw = true;
                }
                Ok(Some((Finished::Register(mut form, result), cancelled))) => {
                    state.message = None;
                    match result {
                        Ok(entry) => {
                            state.pending_selection =
                                Some(SelectionRequest::Registered(entry.name));
                            state.selection.select(None);
                            overview.request();
                            state.message = Some((false, "Refreshing projects…".into()));
                        }
                        Err(err) => {
                            if !cancelled {
                                form.report(err);
                            }
                            state.form = Some(*form);
                        }
                    }
                    redraw = true;
                }
                Ok(Some((Finished::Task(result), _cancelled))) => {
                    match result {
                        Ok(()) => {
                            state.task_form = None;
                            state.message =
                                Some((false, "Task settings saved. Press a to apply.".into()));
                            overview.request();
                        }
                        Err(err) => {
                            if let Some(form) = &mut state.task_form {
                                form.error = Some(format!("{err:#}"));
                            } else {
                                state.report(err);
                            }
                        }
                    }
                    redraw = true;
                }
                Ok(Some((Finished::Security(entry, result), _cancelled))) => {
                    match result {
                        Ok((caps, drift)) => {
                            state.security = None;
                            let preset = caps.preset_label();
                            state.message = Some((
                                false,
                                if drift {
                                    format!(
                                        "Saved {preset} security for {}. Run phub apply {} to recreate runtime.",
                                        entry.name, entry.name
                                    )
                                } else {
                                    format!("Saved {preset} security for {}.", entry.name)
                                },
                            ));
                            overview.request();
                        }
                        Err(err) => {
                            if let Some(modal) = &mut state.security {
                                modal.error = Some(format!("{err:#}"));
                            } else {
                                state.report(err);
                            }
                        }
                    }
                    redraw = true;
                }
                Ok(Some((Finished::OpenShell(entry, result), cancelled))) => {
                    state.message = None;
                    if cancelled {
                        state.message = Some((false, format!("Cancelled opening {}.", entry.name)));
                    } else {
                        match result {
                            Ok(mut opened) => {
                                for mut session in opened.sessions.drain(..) {
                                    let _ = session.resize(size);
                                    let duplicate =
                                        session.workspace_name.as_deref().is_some_and(|name| {
                                            sessions.iter().any(|existing| {
                                                existing.workspace_name.as_deref() == Some(name)
                                            })
                                        });
                                    if !duplicate {
                                        sessions.push(session);
                                    }
                                }
                                let target = if opened.focus_existing {
                                    sessions
                                        .iter()
                                        .position(|session| session.entry.id == entry.id)
                                } else {
                                    sessions
                                        .iter()
                                        .rposition(|session| session.entry.id == entry.id)
                                };
                                active = target;
                                state.select(&entry.name);
                                if let Some(watcher) = &mut workspace_watcher {
                                    watcher.request_refresh();
                                }
                            }
                            Err(err) => state.report(err),
                        }
                    }
                    redraw = true;
                }
                Ok(None) => {}
                Err(err) => {
                    state.report(err);
                    overview.request();
                    redraw = true;
                }
            }
        }
        windows.retain_mut(|window| match window.child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                if !status.success() {
                    state.report(format!("{} window exited with {status}", window.program));
                    redraw = true;
                }
                false
            }
            Err(err) => {
                state.report(err);
                redraw = true;
                false
            }
        });
        for index in (0..sessions.len()).rev() {
            let visible = active == Some(index);
            let status = match sessions[index].update(visible) {
                Ok(None) => continue,
                Ok(Some(status)) => (!status.success()).then(|| {
                    let mut message = format!("Shell exited with code {}.", status.exit_code());
                    if let Some(error) = sessions[index].launcher_error() {
                        message.push(' ');
                        message.push_str(&error);
                    }
                    message
                }),
                Err(err) => Some(err.to_string()),
            };
            let closed = sessions.remove(index);
            if visible && project.is_some() && sessions.is_empty() && status.is_none() {
                return Ok(0);
            }
            if visible {
                state.select(&closed.entry.name);
                state.message = status.map(|message| (true, message));
                active = None;
                overview.request();
            } else if let Some(current) = &mut active
                && index < *current
            {
                *current -= 1;
            }
            redraw = true;
        }

        if let Some(index) = active
            && let Some(request) = sessions[index].take_request()
        {
            let source = sessions[index].entry.name.clone();
            state.select(&source);
            state.message = None;
            active = match request {
                Request::Dashboard => None,
                Request::Close => {
                    if close_active_tab(
                        hub,
                        workspace_watcher.as_mut(),
                        &mut sessions,
                        index,
                        project.is_some(),
                        &mut state,
                    )? {
                        return Ok(0);
                    }
                    None
                }
                Request::Stop => {
                    match hub.resolve(Some(&source), Path::new("")) {
                        Ok(entry) if entry.id == sessions[index].entry.id => {
                            state.confirm = Some(Confirmation::new(Action::Stop, entry));
                        }
                        Ok(_) => state.report("Project was replaced. Select it again."),
                        Err(err) => state.report(err),
                    }
                    None
                }
                Request::Switch(name) => match hub.resolve(Some(&name), Path::new("")) {
                    Ok(entry) => {
                        if let Some(next) = fast_existing_tab(&sessions, &entry, state.persistent) {
                            state.select(&name);
                            Some(next)
                        } else {
                            submit_open_shell(&mut state, &mut jobs, &sessions, entry, size, false);
                            None
                        }
                    }
                    Err(err) => {
                        state.report(err);
                        None
                    }
                },
            };
            redraw = true;
        }

        screen.mouse_capture(
            size.0 >= 24
                && size.1 >= 8
                && active.is_none()
                && command.is_none()
                && state.confirm.is_none()
                && state.task_form.is_none()
                && !jobs.busy
                && state.runtime.as_ref().is_some_and(|panel| !panel.tasks),
        )?;
        if let Some((session, finished)) = &mut command {
            if finished.is_none() {
                match session.update(false) {
                    Ok(Some(status)) => {
                        *finished =
                            Some(format!(" Exit {}  ·  Enter / F2 Back", status.exit_code()));
                        overview.request();
                        redraw = true;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        *finished = Some(format!(" Error: {err}  ·  Enter / F2 Back"));
                        redraw = true;
                    }
                }
            }
            session.draw(
                size,
                redraw,
                finished
                    .as_deref()
                    .unwrap_or(" Running phub  ·  Ctrl+C Interrupt"),
            )?;
            displayed_shell = true;
            redraw = false;
        } else if let Some(index) = active {
            let project_entry = &sessions[index].entry;
            let tabs: Vec<_> = sessions
                .iter()
                .enumerate()
                .filter(|(_, session)| session.entry.id == project_entry.id)
                .map(|(position, _)| position)
                .collect();
            let selected = tabs
                .iter()
                .position(|&position| position == index)
                .unwrap_or_default();
            let footer = if jobs.busy {
                format!(" {}  ·  {}", project_entry.name, jobs.status_message())
            } else {
                format!(
                    " {}  [{}/{}]  F2 Projects  F3 New  F4 Next  F8 Close",
                    project_entry.name,
                    selected + 1,
                    tabs.len()
                )
            };
            sessions[index].draw(size, redraw, &footer)?;
            displayed_shell = true;
            redraw = false;
        } else if redraw {
            if displayed_shell {
                screen.reset_after_shell()?;
                displayed_shell = false;
            }
            let busy_status = jobs.busy.then(|| jobs.status_message());
            screen
                .0
                .draw(|frame| render(frame, &mut state, &sessions, busy_status.as_deref()))
                .context("Draw ProjectHub terminal")?;
            redraw = false;
        }

        if !event::poll(FRAME_INTERVAL).context("Poll terminal input")? {
            continue;
        }
        let event = event::read().context("Read terminal input")?;
        if let Event::Resize(columns, rows) = event {
            size = (columns, rows);
            for session in &mut sessions {
                let _ = session.resize(size);
            }
            if let Some((session, _)) = &mut command {
                let _ = session.resize(size);
            }
            redraw = true;
            continue;
        }
        if let Some((session, finished)) = &mut command {
            match event {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if finished.is_some() {
                        if matches!(key.code, KeyCode::Enter | KeyCode::Esc | KeyCode::F(2)) {
                            command = None;
                            redraw = true;
                        } else if key.modifiers == KeyModifiers::SHIFT
                            && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
                            && let Err(err) = session.key(key)
                            && err.kind() != io::ErrorKind::BrokenPipe
                        {
                            return Err(err.into());
                        }
                    } else if let Err(err) = session.key(key)
                        && err.kind() != io::ErrorKind::BrokenPipe
                    {
                        return Err(err.into());
                    }
                }
                Event::Paste(text) if finished.is_none() => {
                    if let Err(err) = session.paste(text)
                        && err.kind() != io::ErrorKind::BrokenPipe
                    {
                        return Err(err.into());
                    }
                }
                _ => {}
            }
            continue;
        }
        if let Some(index) = active {
            match event {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if key.code == KeyCode::F(2)
                        || (key.modifiers == KeyModifiers::CONTROL
                            && matches!(key.code, KeyCode::Char(']' | '5')))
                    {
                        state.select(&sessions[index].entry.name);
                        active = None;
                        redraw = true;
                    } else if key.code == KeyCode::F(3) {
                        if !jobs.busy {
                            let entry = sessions[index].entry.clone();
                            submit_open_shell(&mut state, &mut jobs, &sessions, entry, size, true);
                        }
                        redraw = true;
                    } else if key.code == KeyCode::F(4) {
                        active = Some(
                            (1..sessions.len())
                                .map(|offset| (index + offset) % sessions.len())
                                .find(|&next| sessions[next].entry.id == sessions[index].entry.id)
                                .unwrap_or(index),
                        );
                        redraw = true;
                    } else if key.code == KeyCode::F(8) {
                        state.select(&sessions[index].entry.name);
                        if close_active_tab(
                            hub,
                            workspace_watcher.as_mut(),
                            &mut sessions,
                            index,
                            project.is_some(),
                            &mut state,
                        )? {
                            return Ok(0);
                        }
                        active = None;
                        redraw = true;
                    } else if let Err(err) = sessions[index].key(key)
                        && err.kind() != io::ErrorKind::BrokenPipe
                    {
                        state.report(err);
                        sessions.remove(index);
                        active = None;
                        redraw = true;
                    }
                }
                Event::Paste(text) => {
                    if let Err(err) = sessions[index].paste(text)
                        && err.kind() != io::ErrorKind::BrokenPipe
                    {
                        state.report(err);
                        sessions.remove(index);
                        active = None;
                        redraw = true;
                    }
                }
                _ => {}
            }
            continue;
        }
        if jobs.busy {
            if let Event::Key(key) = event
                && key.kind != KeyEventKind::Release
            {
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    if jobs.cancel_requested {
                        return Ok(0);
                    }
                    jobs.request_cancel();
                    state.message = Some((
                        false,
                        "Waiting for safe stop; press Ctrl+C again to force quit.".into(),
                    ));
                    redraw = true;
                } else if matches!(key.code, KeyCode::Esc | KeyCode::Char('c')) {
                    let msg = jobs.request_cancel();
                    state.message = Some((false, msg));
                    redraw = true;
                } else if key.code == KeyCode::Char('q') {
                    state.message = Some((false, jobs.status_message()));
                    redraw = true;
                }
            }
            continue;
        }
        if let Event::Mouse(mouse) = event {
            if screen.1
                && mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && mouse.modifiers == KeyModifiers::CONTROL
                && let Some(url) = state
                    .runtime
                    .as_ref()
                    .and_then(|panel| panel.url_at(mouse.column, mouse.row))
            {
                match Command::new("xdg-open")
                    .arg(url)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(mut child) => {
                        thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                    Err(error) => {
                        state.report(format!("Could not open the HTTP address: {error}"));
                        redraw = true;
                    }
                }
            }
            continue;
        }
        if let Event::Paste(text) = event {
            if let Some(palette) = &mut state.palette {
                palette.paste(&text);
                redraw = true;
            } else if let Some(form) = &mut state.form {
                form.paste(text);
                redraw = true;
            } else if let Some(form) = &mut state.task_form {
                form.paste(&text);
                redraw = true;
            }
            continue;
        }
        let Event::Key(key) = event else { continue };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(0);
        }
        redraw = true;
        if let Some(apps) = &mut state.apps {
            if key.code == KeyCode::Esc {
                state.apps = None;
            } else if size.0 >= 24
                && size.1 >= 8
                && let Some(status) = apps.key(key.code, &mut jobs)
            {
                state.message = Some((false, status));
            }
            continue;
        }
        if state.palette.is_some() {
            if key.code == KeyCode::Esc {
                state.palette = None;
            } else if size.0 >= 24 && size.1 >= 8 {
                let project = state.selected().map(|project| project.name.clone());
                if let Some(palette) = &mut state.palette {
                    match palette.key(key, project.as_deref()) {
                        Ok(Some(args)) => match Session::command(&args, size) {
                            Ok(session) => command = Some((session, None)),
                            Err(err) => palette.error = Some(format!("{err:#}")),
                        },
                        Ok(None) => {}
                        Err(err) => palette.error = Some(format!("{err:#}")),
                    }
                }
            }
            continue;
        }
        if let Some(form) = &mut state.form {
            if key.code == KeyCode::Esc && form.back() {
                state.form = None;
            } else if size.0 >= 24 && size.1 >= 8 && key.code != KeyCode::Esc {
                match form.key(hub, key) {
                    Ok(true) => {
                        if let Some(form) = state.form.take() {
                            state.submit(&mut jobs, Job::Register(Box::new(form)));
                        }
                    }
                    Ok(false) => {}
                    Err(err) => form.report(err),
                }
            }
            continue;
        }
        if let Some(modal) = &mut state.security {
            if key.code == KeyCode::Esc {
                state.security = None;
            } else if size.0 >= 24
                && size.1 >= 8
                && let Some(patch) = modal.key(key)
            {
                let entry = modal.entry.clone();
                state.submit(&mut jobs, Job::Security(entry, patch));
            }
            continue;
        }
        if let Some(confirm) = &mut state.confirm {
            if key.code == KeyCode::Esc
                || (confirm.action != Action::Remove
                    && matches!(key.code, KeyCode::Char('n' | 'N')))
            {
                state.confirm = None;
            } else if size.0 >= 24
                && size.1 >= 8
                && confirm.key(key)
                && let Some(confirm) = state.confirm.take()
            {
                submit_runtime(
                    &mut state,
                    &mut jobs,
                    &mut sessions,
                    confirm.action,
                    confirm.entry,
                );
            }
            continue;
        }
        if let Some(form) = &mut state.task_form {
            if key.code == KeyCode::Esc {
                state.task_form = None;
            } else if size.0 >= 24 && size.1 >= 8 {
                match form.key(key) {
                    Ok(Some((name, task))) => {
                        if let Some(runtime) = &state.runtime {
                            state.submit(
                                &mut jobs,
                                Job::Task(runtime.entry.clone(), name, Some(task)),
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(err) => form.error = Some(format!("{err:#}")),
                }
            }
            continue;
        }
        if state.runtime.is_some() {
            if key.code == KeyCode::Esc {
                if let Some(runtime) = &mut state.runtime
                    && runtime.removing.take().is_some()
                {
                    continue;
                }
                state.runtime = None;
                state.message = None;
            } else if size.0 >= 24 && size.1 >= 8 {
                state.runtime_key(hub, &mut jobs, key.code);
            }
            continue;
        }
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
            return Ok(0);
        }
        if size.0 < 24 || size.1 < 8 {
            continue;
        }
        match state.handle_main_key(hub, &mut jobs, &mut overview, key.code) {
            MainKeyEffect::None => {}
            MainKeyEffect::OpenTab(entry) => {
                submit_open_shell(&mut state, &mut jobs, &sessions, entry, size, true);
            }
            MainKeyEffect::OpenProject(entry) => {
                let name = entry.name.clone();
                match hub.terminal_preferences(&entry) {
                    Ok(prefs) if project.is_none() && prefs.emulator != Emulator::Integrated => {
                        if !windows.iter().any(|window| window.id == entry.id) {
                            match Window::open(&entry, prefs.emulator) {
                                Ok(window) => windows.push(window),
                                Err(err) => {
                                    state.report(err);
                                    continue;
                                }
                            }
                        }
                        state.message = Some((false, format!("Terminal window open for {name}.")));
                    }
                    Ok(_) => {
                        if let Some(next) = fast_existing_tab(&sessions, &entry, state.persistent) {
                            active = Some(next);
                        } else {
                            submit_open_shell(&mut state, &mut jobs, &sessions, entry, size, false);
                        }
                    }
                    Err(err) => state.report(err),
                }
            }
        }
    }
}

fn fast_existing_tab(
    sessions: &[Session],
    entry: &ProjectEntry,
    persistent: bool,
) -> Option<usize> {
    if persistent {
        return None;
    }
    sessions
        .iter()
        .position(|session| session.entry.id == entry.id)
}

fn submit_open_shell(
    state: &mut Dashboard,
    jobs: &mut Jobs,
    sessions: &[Session],
    entry: ProjectEntry,
    size: (u16, u16),
    new_tab: bool,
) {
    let attached_workspaces = sessions
        .iter()
        .filter(|session| session.entry.id == entry.id)
        .filter_map(|session| session.workspace_name.clone())
        .collect();
    state.submit(
        jobs,
        Job::OpenShell {
            entry,
            size,
            new_tab,
            attached_workspaces,
            use_workspace: state.persistent,
        },
    );
}

fn open_entry_initial(
    hub: &Hub,
    workspace: Option<&Workspace>,
    sessions: &mut Vec<Session>,
    entry: ProjectEntry,
    size: (u16, u16),
) -> Result<usize> {
    if let Some(workspace) = workspace {
        let items = workspace.list()?;
        for item in items
            .into_iter()
            .filter(|item| item.project == entry.id && item.app.is_none())
        {
            if !sessions
                .iter()
                .any(|session| session.workspace_name.as_deref() == Some(&item.name))
            {
                sessions.push(Session::attach(entry.clone(), workspace, item.name, size)?);
            }
        }
        if let Some(index) = sessions
            .iter()
            .position(|session| session.entry.id == entry.id)
        {
            return Ok(index);
        }
        let name = workspace.open_shell(&entry, hub.data_path(), shell_pty_size(size))?;
        sessions.push(Session::attach(entry, workspace, name, size)?);
    } else {
        sessions.push(Session::open(entry, size)?);
    }
    Ok(sessions.len() - 1)
}

fn close_active_tab(
    hub: &Hub,
    workspace_watcher: Option<&mut WorkspaceWatcher>,
    sessions: &mut Vec<Session>,
    index: usize,
    scoped_project: bool,
    state: &mut Dashboard,
) -> Result<bool> {
    let closed = sessions.remove(index);
    let should_exit = scoped_project && sessions.is_empty();
    if let Some(name) = closed.workspace_name.clone() {
        if should_exit {
            if let Some(workspace) = Workspace::open(hub.data_path())? {
                workspace.close(&name)?;
            }
        } else if let Some(watcher) = workspace_watcher {
            if let Err(err) = watcher.close_async(name) {
                state.report(err);
            }
        } else if let Some(workspace) = Workspace::open(hub.data_path())? {
            workspace.close(&name)?;
        }
    }
    Ok(should_exit)
}

struct Window {
    id: String,
    program: &'static str,
    child: Child,
}

impl Window {
    fn open(entry: &ProjectEntry, emulator: Emulator) -> Result<Self> {
        let (child, program) = spawn_terminal(entry, emulator, &["tui", "--project", &entry.name])?;
        Ok(Self {
            id: entry.id.clone(),
            program,
            child,
        })
    }
}

pub(crate) fn spawn_terminal(
    entry: &ProjectEntry,
    emulator: Emulator,
    args: &[&str],
) -> Result<(Child, &'static str)> {
    let program = match emulator {
        Emulator::Integrated => bail!("Select a terminal window to launch"),
        Emulator::Foot => "foot",
        Emulator::Kitty => "kitty",
    };
    let child = Command::new(program)
        .args(["--title", &entry.name])
        .arg(env::current_exe().context("Find phub executable")?)
        .args(args)
        .current_dir(&entry.workspace_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| {
            format!("Open {program}; check that it is installed and available in PATH")
        })?;
    Ok((child, program))
}

struct Screen(Terminal<CrosstermBackend<Stdout>>, bool);

impl Screen {
    fn open() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let result = (|| {
            execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
            Terminal::new(CrosstermBackend::new(io::stdout())).map(|terminal| Self(terminal, false))
        })();
        if result.is_err() {
            restore();
        }
        result
    }

    fn mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
        if enabled != self.1 {
            if enabled {
                execute!(io::stdout(), EnableMouseCapture)?;
            } else {
                execute!(io::stdout(), DisableMouseCapture)?;
            }
            self.1 = enabled;
        }
        Ok(())
    }

    fn reset_after_shell(&mut self) -> io::Result<()> {
        execute!(
            io::stdout(),
            terminal::Clear(terminal::ClearType::All),
            MoveTo(0, 0)
        )?;
        self.0 = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore();
    }
}

fn restore() {
    // Attempt both operations even if the output stream is closed.
    let _ = terminal::disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        Show,
        LeaveAlternateScreen
    );
}

#[cfg(test)]
pub(super) mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;
    use projecthub_core::runner::SystemRunner;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    pub(in crate::tui) struct TestDir(PathBuf);

    impl TestDir {
        pub(in crate::tui) fn new(prefix: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!(
                "phub-tui-test-{prefix}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub(in crate::tui) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn shell_pty_size_subtracts_footer_row_and_clamps_to_one() {
        assert_eq!(shell_pty_size((80, 24)), (80, 23));
        assert_eq!(shell_pty_size((0, 0)), (1, 1));
        assert_eq!(shell_pty_size((24, 1)), (24, 1));
    }

    #[test]
    fn closing_last_tab_exits_only_when_scoped_to_a_project() {
        let dir = TestDir::new("close-tab");
        let hub = Hub::with_runner(SystemRunner, dir.path(), &dir.path().join("data")).unwrap();
        let mut state = Dashboard::default();

        let entry: ProjectEntry = serde_json::from_value(serde_json::json!({
            "id": "11111111",
            "name": "demo",
            "workspace_path": dir.path(),
            "container_name": "phub-demo-11111111",
            "template": null,
            "created_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();

        let mut sessions = vec![Session::open(entry.clone(), (80, 24)).unwrap()];
        assert!(!close_active_tab(&hub, None, &mut sessions, 0, false, &mut state).unwrap());
        assert!(sessions.is_empty());

        sessions = vec![
            Session::open(entry.clone(), (80, 24)).unwrap(),
            Session::open(entry, (80, 24)).unwrap(),
        ];
        // Closing one of two tabs does not exit even when scoped to --project.
        assert!(!close_active_tab(&hub, None, &mut sessions, 0, true, &mut state).unwrap());
        assert_eq!(sessions.len(), 1);
        // Closing the final tab in --project mode exits cleanly.
        assert!(close_active_tab(&hub, None, &mut sessions, 0, true, &mut state).unwrap());
        assert!(sessions.is_empty());
    }
}
