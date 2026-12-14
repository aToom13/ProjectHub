//! Project dashboard and isolated shell workspace.

mod commands;
mod form;
mod jobs;
mod runtime;
mod task_form;
mod terminal_form;

use std::{
    env,
    io::{self, IsTerminal, Stdout},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use crossterm::{
    cursor::Show,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use projecthub_core::{
    desktop_export::ExportedApp,
    error::CoreError,
    lifecycle::{Hub, ProjectSummary},
    registry::ProjectEntry,
    terminal::Emulator,
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
};

const BACKGROUND: Color = Color::Rgb(21, 32, 47);
const SURFACE: Color = Color::Rgb(31, 48, 68);
const TEXT: Color = Color::Rgb(233, 242, 253);
const SECONDARY: Color = Color::Rgb(169, 190, 213);
const SELECTION: Color = Color::Rgb(144, 233, 219);
const WARNING: Color = Color::Rgb(255, 178, 165);

use commands::Palette;
use form::Form;
use jobs::{Finished, Job, Jobs};
use runtime::RuntimePanel;
use task_form::TaskForm;

use crate::{
    terminal_session::{Request, Session},
    workspace::{Item, Workspace, app_state},
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const FRAME_INTERVAL: Duration = Duration::from_millis(35);

pub(crate) fn run(hub: &Hub, project: Option<&str>) -> Result<i32> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("phub tui needs a terminal; use phub list for pipelines");
    }
    let mut screen = Screen::open().context("Open ProjectHub terminal")?;
    let mut state = Dashboard::default();
    let mut overview = Overview::start()?;
    overview.request();
    let mut jobs = Jobs::start()?;
    let workspace = Workspace::open(hub.data_path())?;
    let mut workspace_refresh = Instant::now();
    state.persistent = workspace.is_some();
    if workspace.is_none() {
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
        Some(open_entry(
            hub,
            workspace.as_ref(),
            &mut sessions,
            hub.resolve(Some(name), Path::new(""))?,
            size,
            false,
        )?)
    } else {
        None
    };
    let mut windows = Vec::<Window>::new();
    let mut redraw = true;
    let mut displayed_shell = false;

    loop {
        if let Some(workspace) = &workspace
            && workspace_refresh <= Instant::now()
        {
            workspace_refresh = Instant::now() + REFRESH_INTERVAL;
            match workspace.list() {
                Ok(items) if items != state.workspace_items => {
                    state.workspace_items = items;
                    redraw = true;
                }
                Ok(_) => {}
                Err(err) => {
                    state.report(err);
                    redraw = true;
                }
            }
        }
        redraw |= overview.update(&mut state);
        if jobs.busy {
            match jobs.poll() {
                Ok(Some(Finished::Runtime(action, entry, result))) => {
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
                    state.refreshed = Some(Instant::now());
                    overview.request();
                    redraw = true;
                }
                Ok(Some(Finished::Apps(entry, result))) => {
                    state.message = None;
                    match result {
                        Ok(apps) => {
                            state.apps = Some(Apps {
                                entry,
                                items: apps.into_iter().collect(),
                                selection: ListState::default().with_selected(Some(0)),
                            })
                        }
                        Err(err) => state.report(err),
                    }
                    redraw = true;
                }
                Ok(Some(Finished::Register(mut form, result))) => {
                    state.message = None;
                    match result {
                        Ok(entry) => {
                            state.pending_selection =
                                Some(SelectionRequest::Registered(entry.name));
                            state.selection.select(None);
                            state.refreshed = Some(Instant::now());
                            overview.request();
                            state.message = Some((false, "Refreshing projects…".into()));
                        }
                        Err(err) => {
                            form.report(err);
                            state.form = Some(*form);
                        }
                    }
                    redraw = true;
                }
                Ok(Some(Finished::Task(result))) => {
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
                    if let Err(err) = close_tab(workspace.as_ref(), &mut sessions, index) {
                        state.report(err);
                    }
                    workspace_refresh = Instant::now();
                    if project.is_some() && sessions.is_empty() {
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
                Request::Switch(name) => {
                    match hub
                        .resolve(Some(&name), Path::new(""))
                        .map_err(anyhow::Error::from)
                        .and_then(|entry| {
                            open_entry(hub, workspace.as_ref(), &mut sessions, entry, size, false)
                        }) {
                        Ok(next) => {
                            state.select(&name);
                            Some(next)
                        }
                        Err(err) => {
                            state.report(err);
                            None
                        }
                    }
                }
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
            if finished.is_none()
                && let Some(status) = session.update(false)?
            {
                *finished = Some(format!(" Exit {}  ·  Enter / F2 Back", status.exit_code()));
                overview.request();
                redraw = true;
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
            let project = &sessions[index].entry;
            let tabs: Vec<_> = sessions
                .iter()
                .enumerate()
                .filter(|(_, session)| session.entry.id == project.id)
                .map(|(position, _)| position)
                .collect();
            let selected = tabs
                .iter()
                .position(|&position| position == index)
                .unwrap_or_default();
            let footer = format!(
                " {}  [{}/{}]  F2 Projects  F3 New  F4 Next  F8 Close",
                project.name,
                selected + 1,
                tabs.len()
            );
            sessions[index].draw(size, redraw, &footer)?;
            displayed_shell = true;
            redraw = false;
        } else if redraw {
            if displayed_shell {
                screen.0.clear()?;
                displayed_shell = false;
            }
            screen
                .0
                .draw(|frame| render(frame, &mut state, &sessions))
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
                session.resize(size)?;
            }
            if let Some((session, _)) = &mut command {
                session.resize(size)?;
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
                        {
                            session.key(key)?;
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
                        let entry = sessions[index].entry.clone();
                        match open_entry(hub, workspace.as_ref(), &mut sessions, entry, size, true)
                        {
                            Ok(next) => active = Some(next),
                            Err(err) => {
                                state.report(err);
                                active = None;
                            }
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
                        match close_tab(workspace.as_ref(), &mut sessions, index) {
                            Ok(()) => workspace_refresh = Instant::now(),
                            Err(err) => state.report(err),
                        }
                        active = None;
                        redraw = true;
                    } else if let Err(err) = sessions[index].key(key) {
                        state.report(err);
                        sessions.remove(index);
                        active = None;
                        redraw = true;
                    }
                }
                Event::Paste(text) => {
                    if let Err(err) = sessions[index].paste(text) {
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
                && (matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
                    || (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)))
            {
                state.message =
                    Some((false, "Waiting for the project operation to finish.".into()));
                redraw = true;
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
            match key.code {
                KeyCode::Esc => state.apps = None,
                KeyCode::Up | KeyCode::Char('k') => apps.selection.select_previous(),
                KeyCode::Down | KeyCode::Char('j') => apps.selection.select_next(),
                KeyCode::Enter if size.0 >= 24 && size.1 >= 8 => {
                    if let Some((name, _)) = apps
                        .selection
                        .selected()
                        .and_then(|index| apps.items.get(index))
                    {
                        match workspace
                            .as_ref()
                            .context("Install tmux to launch background applications")
                            .and_then(|workspace| {
                                workspace.open_app(&apps.entry, hub.data_path(), name)
                            }) {
                            Ok(_) => {
                                workspace_refresh = Instant::now();
                                state.message = None;
                            }
                            Err(err) => state.report(err),
                        }
                    }
                }
                _ => {}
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
        match key.code {
            KeyCode::Char(':') => state.palette = Some(Palette::new()),
            KeyCode::Down | KeyCode::Char('j') => {
                state.cancel_selection_request();
                state.selection.select_next();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                state.cancel_selection_request();
                state.selection.select_previous();
            }
            KeyCode::Home => {
                state.cancel_selection_request();
                state.selection.select_first();
            }
            KeyCode::End => {
                state.cancel_selection_request();
                state.selection.select_last();
            }
            KeyCode::Char('r') => {
                overview.request();
                state.message = None;
            }
            KeyCode::Char('v' | 'b') if state.selected().is_some() => {
                match state.resolve_selected(hub) {
                    Ok(entry) if key.code == KeyCode::Char('v') => {
                        state.runtime = Some(RuntimePanel::new(entry));
                        state.message = None;
                        overview.request();
                    }
                    Ok(entry) => state.submit(&mut jobs, Job::Runtime(Action::Start, entry)),
                    Err(err) => state.report(err),
                }
            }
            KeyCode::Char('n' | 'i') => {
                let register = key.code == KeyCode::Char('i');
                if register && state.selected().is_some() {
                    match state.resolve_selected(hub) {
                        Ok(entry) => state.form = Some(Form::new(hub, register, Some(&entry))),
                        Err(err) => state.report(err),
                    }
                } else {
                    state.form = Some(Form::new(hub, register, None));
                }
            }
            KeyCode::Char('s' | 'c' | 'd') => {
                if state.selected().is_some() {
                    match state.resolve_selected(hub) {
                        Ok(entry) if key.code == KeyCode::Char('c') => {
                            state.confirm = Some(Confirmation::new(Action::Clean, entry));
                        }
                        Ok(entry) if key.code == KeyCode::Char('d') => {
                            state.confirm = Some(Confirmation::new(Action::Remove, entry));
                        }
                        Ok(entry) => submit_runtime(
                            &mut state,
                            &mut jobs,
                            &mut sessions,
                            Action::Stop,
                            entry,
                        ),
                        Err(err) => {
                            state.report(err);
                            overview.request();
                        }
                    }
                }
            }
            KeyCode::Char('a') if state.selected().is_some() => match state.resolve_selected(hub) {
                Ok(entry) => state.submit(&mut jobs, Job::Apps(entry)),
                Err(err) => state.report(err),
            },
            KeyCode::Char('t') if state.selected().is_some() => {
                match state.resolve_selected(hub).and_then(|entry| {
                    open_entry(hub, workspace.as_ref(), &mut sessions, entry, size, true)
                }) {
                    Ok(next) => active = Some(next),
                    Err(err) => state.report(err),
                }
            }
            KeyCode::Enter => {
                if let Some(name) = state.selected().map(|project| project.name.clone()) {
                    let result = (|| {
                        let entry = state.resolve_selected(hub)?;
                        let emulator = hub.terminal_preferences(&entry)?.emulator;
                        if project.is_none() && emulator != Emulator::Integrated {
                            if !windows.iter().any(|window| window.id == entry.id) {
                                windows.push(Window::open(&entry, emulator)?);
                            }
                            return Ok(None);
                        }
                        open_entry(hub, workspace.as_ref(), &mut sessions, entry, size, false)
                            .map(Some)
                    })();
                    match result {
                        Ok(None) => {
                            state.message =
                                Some((false, format!("Terminal window open for {name}.")))
                        }
                        Ok(next) => active = next,
                        Err(err) => state.report(err),
                    }
                }
            }
            _ => {}
        }
    }
}

fn submit_runtime(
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

fn open_entry(
    hub: &Hub,
    workspace: Option<&Workspace>,
    sessions: &mut Vec<Session>,
    entry: ProjectEntry,
    size: (u16, u16),
    new_tab: bool,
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
        if !new_tab
            && let Some(index) = sessions
                .iter()
                .position(|session| session.entry.id == entry.id)
        {
            return Ok(index);
        }
        let name = workspace.open_shell(&entry, hub.data_path(), size)?;
        sessions.push(Session::attach(entry, workspace, name, size)?);
    } else {
        if !new_tab
            && let Some(index) = sessions
                .iter()
                .position(|session| session.entry.id == entry.id)
        {
            return Ok(index);
        }
        sessions.push(Session::open(entry, size)?);
    }
    Ok(sessions.len() - 1)
}

fn close_tab(
    workspace: Option<&Workspace>,
    sessions: &mut Vec<Session>,
    index: usize,
) -> Result<()> {
    if let (Some(workspace), Some(name)) = (workspace, &sessions[index].workspace_name) {
        workspace.close(name)?;
    }
    sessions.remove(index);
    Ok(())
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

struct Overview {
    requests: SyncSender<Option<String>>,
    results: Receiver<(Instant, Result<Vec<ProjectSummary>, CoreError>)>,
    next: Instant,
}

impl Overview {
    fn start() -> Result<Self> {
        let (requests, work) = sync_channel::<Option<String>>(1);
        let (send, results) = sync_channel(1);
        thread::Builder::new()
            .name("project-overview".into())
            .spawn(move || {
                let hub = Hub::open();
                while let Ok(project) = work.recv() {
                    let started = Instant::now();
                    let overview = |hub: &Hub| match project.as_deref() {
                        Some(project) => hub.overview_with_activity(project),
                        None => hub.overview(),
                    };
                    let result = match &hub {
                        Ok(hub) => overview(hub),
                        Err(_) => Hub::open().and_then(|hub| overview(&hub)),
                    };
                    if send.send((started, result)).is_err() {
                        break;
                    }
                }
            })
            .context("Start dashboard refresh")?;
        Ok(Self {
            requests,
            results,
            next: Instant::now() + REFRESH_INTERVAL,
        })
    }

    fn request(&mut self) {
        self.next = Instant::now();
    }

    fn update(&mut self, state: &mut Dashboard) -> bool {
        if Instant::now() >= self.next {
            let project = state
                .runtime
                .as_ref()
                .map(|panel| panel.entry.id.clone())
                .or_else(|| state.selected().map(|project| project.id.clone()));
            let _ = self.requests.try_send(project);
            self.next = Instant::now() + REFRESH_INTERVAL;
        }
        if let Ok((started, projects)) = self.results.try_recv() {
            return state.update(started, projects);
        }
        false
    }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Start,
    Apply,
    Stop,
    Clean,
    Remove,
}

struct Confirmation {
    action: Action,
    entry: ProjectEntry,
    typed: String,
    mismatch: bool,
}

impl Confirmation {
    fn new(action: Action, entry: ProjectEntry) -> Self {
        Self {
            action,
            entry,
            typed: String::new(),
            mismatch: false,
        }
    }

    fn key(&mut self, key: event::KeyEvent) -> bool {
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

    fn render(&self, frame: &mut Frame<'_>, base: Style, notice: Style) {
        if self.action != Action::Remove {
            confirm(frame, self.action, &self.entry.name, base, notice);
            return;
        }
        let area = frame.area();
        let [body, input, keys] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(2),
        ])
        .areas(area);
        let mut lines = vec![Line::styled(
            "Remove project",
            notice.add_modifier(Modifier::BOLD),
        )];
        lines.extend(wrapped_name(&self.entry.name, area.width, base));
        lines.push(Line::styled(
            "Deletes project files and environment.",
            notice,
        ));
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
        let prefix = "Name: ";
        let tail = self
            .typed
            .len()
            .saturating_sub(usize::from(input.width.saturating_sub(7)));
        frame.render_widget(
            Paragraph::new(format!("{prefix}{}", &self.typed[tail..])).style(base),
            input,
        );
        frame.set_cursor_position((
            input.x + (prefix.len() + self.typed.len() - tail) as u16,
            input.y,
        ));
        let hint = if self.mismatch {
            "Name differs. [Esc] Cancel"
        } else {
            "[Enter] Remove   [Esc] Cancel"
        };
        frame.render_widget(
            Paragraph::new(hint).style(notice).wrap(Wrap { trim: true }),
            keys,
        );
    }
}

#[derive(Default)]
struct Dashboard {
    persistent: bool,
    apps: Option<Apps>,
    workspace_items: Vec<Item>,
    palette: Option<Palette>,
    projects: Vec<ProjectSummary>,
    selection: ListState,
    confirm: Option<Confirmation>,
    form: Option<Form>,
    runtime: Option<RuntimePanel>,
    task_form: Option<TaskForm>,
    message: Option<(bool, String)>,
    refresh_error: Option<String>,
    refreshed: Option<Instant>,
    pending_selection: Option<SelectionRequest>,
}

struct Apps {
    entry: ProjectEntry,
    items: Vec<(String, ExportedApp)>,
    selection: ListState,
}

enum SelectionRequest {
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
    fn selected(&self) -> Option<&ProjectSummary> {
        self.selection
            .selected()
            .and_then(|index| self.projects.get(index))
    }

    fn runtime_key(&mut self, hub: &Hub, jobs: &mut Jobs, code: KeyCode) {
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
                panel.task_selection.select(Some(
                    previous
                        .saturating_add_signed(move_by)
                        .min(tasks.len().saturating_sub(1)),
                ));
            }
            KeyCode::Home if panel.tasks => panel.task_selection.select_first(),
            KeyCode::End if panel.tasks => {
                panel
                    .task_selection
                    .select(Some(tasks.len().saturating_sub(1)));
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
            _ => {}
        }
    }

    fn select(&mut self, name: &str) -> bool {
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

    fn cancel_selection_request(&mut self) {
        if self.pending_selection.take().is_some() {
            self.message = None;
        }
    }

    fn resolve_selected(&self, hub: &Hub) -> Result<ProjectEntry> {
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

    fn update(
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

    fn report(&mut self, err: impl ToString) {
        self.message = Some((true, err.to_string()));
    }

    fn submit(&mut self, jobs: &mut Jobs, job: Job) {
        let message = match &job {
            Job::Runtime(action, entry) => {
                let operation = match action {
                    Action::Start => "Starting",
                    Action::Apply => "Applying",
                    Action::Stop => "Stopping",
                    Action::Clean => "Cleaning",
                    Action::Remove => "Removing",
                };
                format!("{operation} {}…", entry.name)
            }
            Job::Register(_) => "Saving project registration…".into(),
            Job::Apps(_) => "Loading applications…".into(),
            Job::Task(..) => "Saving task settings…".into(),
        };
        match jobs.submit(job) {
            None => self.message = Some((false, message)),
            Some(Job::Register(mut form)) => {
                form.report(anyhow::anyhow!("Project operations are unavailable"));
                self.form = Some(*form);
            }
            Some(Job::Runtime(_, _) | Job::Apps(_) | Job::Task(..)) => {
                self.report("Project operations are unavailable")
            }
        }
    }

    fn runtime_finished(&mut self, action: Action, entry: &ProjectEntry, result: Result<()>) {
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

fn confirm(frame: &mut Frame<'_>, action: Action, name: &str, base: Style, notice: Style) {
    let area = frame.area();
    let (title, question, confirm) = match action {
        Action::Apply => (
            "Apply project settings",
            "Recreate the runtime and keep its isolated HOME?",
            "Apply",
        ),
        Action::Clean => (
            "Clean project",
            "Remove isolated HOME and runtime?",
            "Clean",
        ),
        Action::Stop => (
            "Stop project",
            "Stop the project, its terminals, apps and services?",
            "Stop",
        ),
        Action::Start | Action::Remove => return,
    };
    let mut lines = vec![Line::styled(title, notice.add_modifier(Modifier::BOLD))];
    lines.extend(wrapped_name(name, area.width, base));
    lines.extend([
        Line::raw(""),
        Line::styled(question, base),
        Line::styled(format!("[y] {confirm}  [Esc] Cancel"), notice),
    ]);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
}

fn wrapped_name(name: &str, width: u16, style: Style) -> impl Iterator<Item = Line<'_>> {
    let columns = usize::from(width.max(1));
    // Project names are ASCII. Display every character of the confirmation target.
    (0..name.len()).step_by(columns).map(move |start| {
        Line::styled(
            &name[start..(start + columns).min(name.len())],
            style.add_modifier(Modifier::BOLD),
        )
    })
}

fn render(frame: &mut Frame<'_>, state: &mut Dashboard, sessions: &[Session]) {
    let area = frame.area();
    let base = Style::default().fg(TEXT).bg(BACKGROUND);
    let secondary = Style::default().fg(SECONDARY).bg(BACKGROUND);
    let notice = Style::default().fg(WARNING).bg(BACKGROUND);
    frame.render_widget(Block::default().style(base), area);
    if area.width < 24 || area.height < 8 {
        frame.render_widget(
            Paragraph::new("ProjectHub\nEnlarge terminal\nEsc Quit").style(base),
            area,
        );
        return;
    }

    if let Some(confirm) = &state.confirm {
        confirm.render(frame, base, notice);
        return;
    }
    if let Some(form) = &mut state.form {
        form.render(frame, area);
        return;
    }
    if let Some(form) = &state.task_form
        && let Some(runtime) = &state.runtime
    {
        form.render(frame, area, &runtime.entry.name);
        return;
    }
    if let Some(runtime) = &mut state.runtime {
        let project = state
            .projects
            .iter()
            .find(|project| project.id == runtime.entry.id);
        let notice = state
            .message
            .as_ref()
            .map(|(error, message)| (*error, message.as_str()))
            .or_else(|| state.refresh_error.as_deref().map(|error| (true, error)));
        runtime.render(frame, project, notice);
        return;
    }
    if let Some(palette) = &mut state.palette {
        palette.render(frame, area);
        return;
    }
    if let Some(apps) = &mut state.apps {
        let [title, list, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(format!(" {} / Apps", apps.entry.name))
                .style(Style::default().fg(TEXT).bg(SURFACE))
                .wrap(Wrap { trim: false }),
            title,
        );
        if apps.items.is_empty() {
            frame.render_widget(
                Paragraph::new("No apps. Add one with phub export-app.")
                    .style(secondary)
                    .wrap(Wrap { trim: true }),
                list,
            );
        } else {
            let items = apps.items.iter().map(|(name, app)| {
                ListItem::new(format!(
                    "{}  [{}]",
                    app.label,
                    app_state(&state.workspace_items, &apps.entry.id, name)
                ))
            });
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("› ")
                    .highlight_style(Style::default().fg(BACKGROUND).bg(SELECTION)),
                list,
                &mut apps.selection,
            );
        }
        let hint = state
            .message
            .as_ref()
            .map_or("[Enter] Start   [Esc] Back", |(_, message)| {
                message.as_str()
            });
        frame.render_widget(
            Paragraph::new(hint)
                .style(if state.message.is_some() {
                    notice
                } else {
                    secondary
                })
                .wrap(Wrap { trim: true }),
            footer,
        );
        return;
    }
    let wide = area.width >= 76;
    let mut bottom = action_rows(area, state.selected().is_some(), state.persistent);
    let action_rows = u16::try_from(bottom.len()).unwrap_or(u16::MAX);
    let message = state
        .message
        .as_ref()
        .map(|(error, message)| (*error, message.as_str()))
        .or_else(|| {
            state
                .refresh_error
                .as_deref()
                .map(|message| (true, message))
        });
    let status_lines = message.map_or(0, |(_, message)| {
        let wrapped = Paragraph::new(message).wrap(Wrap { trim: true });
        let room = area.height.saturating_sub(action_rows + 3);
        u16::try_from(wrapped.line_count(area.width))
            .unwrap_or(u16::MAX)
            .min(room)
    });
    let footer_rows = action_rows + status_lines;
    let [title, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(footer_rows),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(" ProjectHub").style(
            Style::default()
                .fg(TEXT)
                .bg(SURFACE)
                .add_modifier(Modifier::BOLD),
        ),
        title,
    );

    let [catalog, detail] = if wide {
        let [catalog, _, detail] = Layout::horizontal([
            Constraint::Percentage(43),
            Constraint::Length(2),
            Constraint::Min(1),
        ])
        .areas(body);
        [catalog, detail]
    } else {
        Layout::vertical([Constraint::Percentage(57), Constraint::Percentage(43)]).areas(body)
    };
    let list_panel = Block::default()
        .borders(Borders::TOP)
        .title(" Projects ")
        .style(base)
        .border_style(secondary);
    if state.projects.is_empty() {
        frame.render_widget(
            Paragraph::new(if state.refreshed.is_none() {
                "Loading projects…"
            } else {
                "No projects. Press n to create one."
            })
            .wrap(Wrap { trim: true })
            .block(list_panel),
            catalog,
        );
    } else {
        let rows = state.projects.iter().map(|project| {
            let show_state = catalog.width >= 32
                && project.name.len() + project.state.len() + 6 < usize::from(catalog.width);
            if show_state {
                ListItem::new(format!("{}  [{}]", project.name, project.state))
            } else {
                let available = usize::from(catalog.width.saturating_sub(2));
                if project.name.len() > available {
                    let end = available.saturating_sub(1);
                    // Project identifiers are ASCII by schema.
                    ListItem::new(format!("{}…", &project.name[..end]))
                } else {
                    ListItem::new(project.name.as_str())
                }
            }
        });
        let list = List::new(rows)
            .block(list_panel)
            .highlight_symbol("› ")
            .highlight_style(
                Style::default()
                    .fg(BACKGROUND)
                    .bg(SELECTION)
                    .add_modifier(Modifier::BOLD),
            );
        frame.render_stateful_widget(list, catalog, &mut state.selection);
    }

    if let Some(project) = state.selected() {
        let open = state
            .workspace_items
            .iter()
            .filter(|item| item.project == project.id && item.app.is_none())
            .count()
            + sessions
                .iter()
                .filter(|session| {
                    session.entry.id == project.id && session.workspace_name.is_none()
                })
                .count();
        let apps = state
            .workspace_items
            .iter()
            .filter(|item| item.project == project.id && item.app.is_some() && !item.failed)
            .count();
        let mut lines = vec![
            Line::styled(project.name.as_str(), base.add_modifier(Modifier::BOLD)),
            Line::from(vec![
                Span::styled("State    ", secondary),
                Span::raw(&project.state),
            ]),
        ];
        if project.setup_pending {
            lines.push(Line::styled("Setup    Incomplete", notice));
        }
        if open > 0 {
            lines.push(Line::from(vec![
                Span::styled("Shells   ", secondary),
                Span::raw(format!("{open} open")),
            ]));
        }
        if apps > 0 {
            lines.push(Line::from(format!("Apps     {apps} running")));
        }
        for (name, service) in &project.services {
            lines.push(Line::from(format!("Service  {name} [{service}]")));
        }
        if let Some(activity) = &project.activity {
            let ports = activity
                .listeners
                .iter()
                .map(|listener| listener.address.port().to_string())
                .collect::<std::collections::BTreeSet<_>>();
            if !ports.is_empty() {
                lines.push(Line::from(format!(
                    "Ports    {}",
                    ports.into_iter().collect::<Vec<_>>().join(", ")
                )));
            }
            if !activity.tasks.is_empty() {
                lines.push(Line::from(format!(
                    "Tasks    {} configured",
                    activity.tasks.len()
                )));
            }
        }
        if let Some(image) = &project.image {
            lines.push(Line::from(vec![
                Span::styled("Image    ", secondary),
                Span::raw(image),
            ]));
        }
        if let Some(template) = &project.template {
            lines.push(Line::from(vec![
                Span::styled("Template ", secondary),
                Span::raw(template),
            ]));
        }
        if let Some(error) = &project.config_error {
            lines.push(Line::styled(error.as_str(), notice));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .style(base)
                .wrap(Wrap { trim: false })
                .block(
                    Block::default()
                        .borders(Borders::TOP)
                        .title(" Environment ")
                        .border_style(secondary),
                ),
            detail,
        );
    }
    if let Some((error, message)) = message {
        bottom.push(Line::styled(message, if error { notice } else { base }));
    }
    frame.render_widget(Paragraph::new(bottom).wrap(Wrap { trim: true }), footer);
}

fn action_rows(area: Rect, has_project: bool, persistent: bool) -> Vec<Line<'static>> {
    let key = Style::default().fg(SELECTION).add_modifier(Modifier::BOLD);
    let label = Style::default().fg(SECONDARY);
    let remove = Style::default().fg(WARNING);
    let mut lines = Vec::new();
    let mut line = Line::raw("");
    let actions = [
        ("n", "New", false),
        ("i", "Register", false),
        ("Enter", "Shell", true),
        ("t", "New tab", true),
        ("a", "Apps", true),
        ("v", "Runtime", true),
        ("b", "Start", true),
        ("s", "Stop project", true),
        ("c", "Clean", true),
        ("d", "Remove", true),
        ("r", "Refresh", false),
        (":", "Commands", false),
        ("q", if persistent { "Detach" } else { "Quit" }, false),
    ];
    for (shortcut, name, needs_project) in actions {
        if needs_project && !has_project {
            continue;
        }
        let width = shortcut.len() + name.len() + 3;
        if line.width() > 0 && line.width() + width + 2 > usize::from(area.width) {
            lines.push(std::mem::take(&mut line));
        }
        if line.width() > 0 {
            line.spans.push(Span::raw("  "));
        }
        let style = if shortcut == "d" { remove } else { label };
        line.spans.push(Span::styled(format!("[{shortcut}]"), key));
        line.spans.push(Span::styled(format!(" {name}"), style));
    }
    if line.width() > 0 {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn clean_confirmation_shows_full_project_identity_at_minimum_size() {
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        terminal
            .draw(|frame| {
                confirm(
                    frame,
                    Action::Clean,
                    "shared-prefix-for-two-projects-alpha",
                    Style::default(),
                    Style::default(),
                );
            })
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(screen.contains("shared-prefix-for-two-projects-alpha"));
        assert!(screen.contains("[y] Clean"));
    }

    #[test]
    fn renders_keyboard_actions_and_environment_at_two_widths() {
        for width in [42, 100] {
            let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
            let mut state = Dashboard {
                projects: vec![ProjectSummary {
                    id: "11111111".into(),
                    name: "robot".into(),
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
            terminal
                .draw(|frame| render(frame, &mut state, &[]))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let screen = buffer
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            for text in [
                "ProjectHub",
                "robot",
                "Environment",
                "ubuntu",
                "[Enter] Shell",
                "[d] Remove",
            ] {
                assert!(screen.contains(text), "{width}: missing {text}");
            }
            for removed in ["[t] Terminal", "[R] Root", "[↑↓] Select"] {
                assert!(!screen.contains(removed), "{width}: still shows {removed}");
            }
        }
    }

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
}
