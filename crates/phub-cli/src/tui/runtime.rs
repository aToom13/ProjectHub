//! Runtime views for published ports, live processes and scheduled tasks.

use std::net::SocketAddr;

use projecthub_core::{
    RuntimeActivity, lifecycle::ProjectSummary, local_http_url, registry::ProjectEntry,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Scrollbar, ScrollbarState, Wrap},
};

use super::{BACKGROUND, SECONDARY, SELECTION, SURFACE, TEXT, WARNING, state::clamp_list_state};

const BASE: Style = Style::new().fg(TEXT).bg(BACKGROUND);
const MUTED: Style = BASE.fg(SECONDARY);
const HEADING: Style = BASE.add_modifier(Modifier::BOLD);
const ALERT: Style = BASE.fg(WARNING);
const KEY: Style = Style::new().fg(TEXT).add_modifier(Modifier::BOLD);
const LINK: Style = BASE.fg(SELECTION).add_modifier(Modifier::UNDERLINED);

pub(super) struct RuntimePanel {
    pub(super) entry: ProjectEntry,
    pub(super) tasks: bool,
    pub(super) task_selection: ListState,
    pub(super) scroll: u16,
    pub(super) removing: Option<String>,
    links: Vec<(Rect, SocketAddr)>,
}

impl RuntimePanel {
    pub(super) fn new(entry: ProjectEntry) -> Self {
        Self {
            entry,
            tasks: false,
            task_selection: ListState::default(),
            scroll: 0,
            removing: None,
            links: Vec::new(),
        }
    }

    pub(super) fn url_at(&self, column: u16, row: u16) -> Option<String> {
        let (_, address) = *self
            .links
            .iter()
            .find(|(area, _)| area.y == row && (area.x..area.right()).contains(&column))?;
        Some(local_http_url(address))
    }

    pub(super) fn render(
        &mut self,
        frame: &mut Frame<'_>,
        project: Option<&ProjectSummary>,
        notice: Option<(bool, &str)>,
    ) {
        self.links.clear();
        let area = frame.area();
        let inset = u16::from(area.width >= 42) * 2;
        let content = area.inner(Margin::new(inset, 0));
        if content.is_empty() {
            return;
        }
        let activity = project.and_then(|project| project.activity.as_ref());
        let status = if let Some(name) = &self.removing {
            Some(Line::styled(format!("Remove task {name}?"), ALERT))
        } else if let Some((error, message)) = notice {
            Some(Line::styled(message, if error { ALERT } else { HEADING }))
        } else if let Some(error) = project.and_then(|project| project.config_error.as_deref()) {
            Some(Line::styled(error, ALERT))
        } else if self.tasks && activity.is_some_and(|activity| activity.tasks_need_apply) {
            Some(Line::styled("Saved changes need to be applied.", ALERT))
        } else {
            None
        };
        let status =
            Paragraph::new(status.into_iter().collect::<Vec<_>>()).wrap(Wrap { trim: true });
        let keys: &[(&str, &str)] = if self.removing.is_some() {
            &[("y", "Remove task"), ("Esc", "Cancel")]
        } else if self.tasks && activity.is_some_and(|activity| !activity.tasks.is_empty()) {
            &[
                ("Tab", "Switch"),
                ("↑↓", "Select"),
                ("n", "New"),
                ("Enter", "Edit"),
                ("d", "Remove"),
                ("a", "Apply"),
                ("Esc", "Back"),
            ]
        } else if self.tasks {
            &[
                ("Tab", "Switch"),
                ("n", "New task"),
                ("a", "Apply"),
                ("Esc", "Back"),
            ]
        } else if content.width >= 40
            && activity.is_some_and(|activity| {
                activity.published.iter().any(|port| port.protocol == "tcp")
                    || (activity.host_network
                        && activity
                            .listeners
                            .iter()
                            .any(|listener| listener.protocol == "tcp"))
            })
        {
            &[
                ("Ctrl+Click", "Open HTTP"),
                ("Tab", "Switch"),
                ("↑↓", "Scroll"),
                ("x", "Security"),
                ("b", "Start"),
                ("s", "Stop"),
                ("Esc", "Back"),
            ]
        } else {
            &[
                ("Tab", "Switch"),
                ("↑↓", "Scroll"),
                ("x", "Security"),
                ("b", "Start"),
                ("s", "Stop"),
                ("Esc", "Back"),
            ]
        };
        let footer = Paragraph::new(key_help(keys)).wrap(Wrap { trim: true });
        let footer_height =
            (footer.line_count(content.width).min(3) as u16).min(content.height.saturating_sub(4));
        let status_height = status.line_count(content.width).min(3) as u16;
        let gap = u16::from(content.height >= 14);
        let [title, tabs, _, body, message, help] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Length(gap),
            Constraint::Min(2),
            Constraint::Length(
                status_height.min(content.height.saturating_sub(5 + footer_height + gap)),
            ),
            Constraint::Length(footer_height),
        ])
        .areas(content);

        let mut title_lines = vec![Line::styled("Runtime", MUTED.bg(SURFACE))];
        title_lines.push(Line::styled(self.entry.name.as_str(), HEADING.bg(SURFACE)));
        frame.render_widget(Paragraph::new(title_lines).style(BASE.bg(SURFACE)), title);
        let selected_tab = HEADING.fg(BACKGROUND).bg(SELECTION);
        let task_tab = activity.map_or("Tasks".into(), |activity| {
            format!("Tasks ({})", activity.tasks.len())
        });
        let ports_tab = if tabs.width >= 38 {
            "Ports & services"
        } else {
            "Ports"
        };
        let tab = |label: &str, active| {
            if active {
                Span::styled(format!("[ {label} ]"), selected_tab)
            } else {
                Span::styled(format!("  {label}  "), MUTED)
            }
        };
        frame.render_widget(
            Line::from(vec![
                tab(ports_tab, !self.tasks),
                Span::raw(" "),
                tab(&task_tab, self.tasks),
            ]),
            tabs,
        );

        match (project, activity) {
            (Some(_), Some(activity)) if self.tasks => self.render_tasks(frame, body, activity),
            (Some(project), Some(activity)) => self.render_ports(frame, body, project, activity),
            (Some(_), None) => {
                frame.render_widget(Paragraph::new("Loading runtime status…").style(MUTED), body)
            }
            (None, _) => frame.render_widget(
                Paragraph::new("Project no longer registered.").style(ALERT),
                body,
            ),
        }
        frame.render_widget(status, message);
        frame.render_widget(footer, help);
    }

    fn render_ports(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        project: &ProjectSummary,
        activity: &RuntimeActivity,
    ) {
        if area.is_empty() {
            return;
        }
        let mut containers = vec![Line::styled("Containers", HEADING)];
        containers.push(container_row("Main", &project.state));
        containers.extend(
            project
                .services
                .iter()
                .map(|(name, state)| container_row(name, state)),
        );
        let sidebar_width = 29;
        let sidebar_fits = area.width >= 94
            && containers.len() <= usize::from(area.height)
            && containers
                .iter()
                .all(|line| line.width() <= sidebar_width.into());
        let (area, containers) = if sidebar_fits {
            let [ports, _, sidebar] = Layout::horizontal([
                Constraint::Min(0),
                Constraint::Length(3),
                Constraint::Length(sidebar_width),
            ])
            .areas(area);
            frame.render_widget(Paragraph::new(containers), sidebar);
            (ports, Vec::new())
        } else {
            (area, containers)
        };
        let body = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
        if body.is_empty() {
            return;
        }

        let mut rows = vec![Line::styled("Published ports", HEADING)];
        for port in &activity.published {
            let mut route = address_line(port.host, port.protocol == "tcp", body.width);
            route.push_span(Span::raw(format!(" → {}/{}", port.guest, port.protocol)));
            let state = Span::styled(
                if port.listening {
                    "Listening"
                } else {
                    "No listener"
                },
                if port.listening { MUTED } else { ALERT },
            );
            if route.width() + 2 + state.width() <= usize::from(body.width) {
                route.push_span(Span::raw("  "));
                route.push_span(state);
                rows.push(route);
            } else {
                rows.push(route);
                rows.push(Line::from(vec![Span::raw("    "), state]));
            }
        }
        if activity.published.is_empty() {
            rows.push(Line::styled(
                if project.state == "running" {
                    "  No ports published."
                } else {
                    "  Start the project to see active port mappings."
                },
                MUTED,
            ));
        }

        rows.push(Line::raw(""));
        rows.push(Line::styled("Listening sockets", HEADING));
        let address_width = activity
            .listeners
            .iter()
            .map(|listener| listener.address.to_string().len())
            .max()
            .unwrap_or(0)
            .max("Local address".len());
        if activity.listeners.is_empty() {
            rows.push(Line::styled("  No listening sockets detected.", MUTED));
        } else if usize::from(body.width) >= address_width + 33 {
            rows.push(Line::styled(
                format!(
                    "  {:address_width$}  {:8}  {}",
                    "Local address", "Protocol", "Container / process"
                ),
                MUTED,
            ));
            rows.extend(activity.listeners.iter().map(|listener| {
                let mut row = address_line(
                    listener.address,
                    activity.host_network && listener.protocol == "tcp",
                    body.width,
                );
                let padding = (address_width + 4).saturating_sub(row.width());
                row.push_span(Span::raw(format!(
                    "{:padding$}{:8}  {} / {}",
                    "",
                    listener.protocol.to_ascii_uppercase(),
                    listener.service,
                    listener.process
                )));
                row
            }));
        } else {
            rows.extend(activity.listeners.iter().map(|listener| {
                let mut row = address_line(
                    listener.address,
                    activity.host_network && listener.protocol == "tcp",
                    body.width,
                );
                row.push_span(Span::raw(format!(
                    " {}  ",
                    listener.protocol.to_ascii_uppercase()
                )));
                row.push_span(Span::styled(
                    format!("{} / {}", listener.service, listener.process),
                    MUTED,
                ));
                row
            }));
        }
        if !containers.is_empty() {
            rows.push(Line::raw(""));
            rows.extend(containers);
        }
        if !activity.notes.is_empty() {
            rows.push(Line::raw(""));
            rows.extend(
                activity
                    .notes
                    .iter()
                    .map(|note| Line::styled(note.as_str(), ALERT)),
            );
        }

        let display = Paragraph::new(rows).wrap(Wrap { trim: false });
        let lines = display.line_count(body.width);
        let max_scroll = lines.saturating_sub(usize::from(area.height));
        self.scroll = self
            .scroll
            .min(u16::try_from(max_scroll).unwrap_or(u16::MAX));
        frame.render_widget(display.scroll((self.scroll, 0)), body);
        // Read the rendered cells so wrapping, scrolling and resizing share the same hit boxes.
        let buffer = frame.buffer_mut();
        for y in body.y..body.bottom() {
            let x = body.x + 2;
            if x >= body.right() {
                continue;
            }
            let mut end = x;
            let mut label = String::new();
            while end < body.right() && buffer[(end, y)].modifier.contains(Modifier::UNDERLINED) {
                label.push_str(buffer[(end, y)].symbol());
                end += 1;
            }
            if let Ok(address) = label.parse() {
                self.links.push((Rect::new(x, y, end - x, 1), address));
            }
        }
        if max_scroll > 0 {
            let mut state = ScrollbarState::new(max_scroll + 1).position(usize::from(self.scroll));
            frame.render_stateful_widget(
                Scrollbar::default()
                    .thumb_symbol("▏")
                    .thumb_style(MUTED)
                    .track_symbol(None)
                    .begin_symbol(None)
                    .end_symbol(None),
                area,
                &mut state,
            );
        }
    }

    fn render_tasks(&mut self, frame: &mut Frame<'_>, area: Rect, activity: &RuntimeActivity) {
        if area.is_empty() {
            return;
        }
        if activity.tasks.is_empty() {
            self.task_selection.select(None);
            frame.render_widget(
                Paragraph::new("No tasks configured.\nPress n to schedule a command.").style(MUTED),
                area,
            );
            return;
        }
        clamp_list_state(&mut self.task_selection, activity.tasks.len());
        let (name_width, schedule_width, status_width) =
            activity
                .tasks
                .iter()
                .fold((4, 8, 6), |(name, schedule, status), task| {
                    (
                        name.max(Line::raw(task.name.as_str()).width()),
                        schedule.max(Line::raw(task.schedule.as_str()).width()),
                        status.max(Line::raw(task_status(&task.state).0).width()),
                    )
                });
        let aligned = area.height >= 2
            && area.width >= 76
            && usize::from(area.width) >= name_width + schedule_width + status_width + 8;
        let list_area = if aligned {
            let [head, list] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
            frame.render_widget(
                Line::styled(
                    format!(
                        "  {:name_width$}   {:schedule_width$}   Status",
                        "Task", "Schedule"
                    ),
                    MUTED,
                ),
                head,
            );
            let max_offset = activity
                .tasks
                .len()
                .saturating_sub(usize::from(list.height));
            let offset = self.task_selection.offset().min(max_offset);
            *self.task_selection.offset_mut() = offset;
            list
        } else {
            area
        };
        let items = activity.tasks.iter().map(|task| {
            let (status, style) = task_status(&task.state);
            let state = Span::styled(status, style);
            let name = Span::styled(task.name.as_str(), HEADING);
            let schedule = Span::styled(task.schedule.as_str(), MUTED);
            if aligned {
                let name_padding = " ".repeat(name_width - name.width() + 3);
                let schedule_padding = " ".repeat(schedule_width - schedule.width() + 3);
                return ListItem::new(Line::from(vec![
                    name,
                    Span::raw(name_padding),
                    schedule,
                    Span::raw(schedule_padding),
                    state,
                ]));
            }
            let mut name = Line::from(name);
            if name.width() + state.width() + 4 <= usize::from(area.width) {
                name.push_span(Span::raw("  "));
                name.push_span(state);
                ListItem::new(vec![name, Line::from(schedule)])
            } else if list_area.height >= 3 {
                ListItem::new(vec![name, Line::from(state), Line::from(schedule)])
            } else {
                ListItem::new(vec![name, Line::from(schedule)])
            }
        });
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("▌ ")
                .highlight_style(Style::new().bg(SURFACE)),
            list_area,
            &mut self.task_selection,
        );
    }
}

fn address_line(address: SocketAddr, link: bool, width: u16) -> Line<'static> {
    let address = address.to_string();
    let style = if link && address.len() + 2 <= usize::from(width) {
        LINK
    } else {
        BASE
    };
    Line::from(vec![Span::raw("  "), Span::styled(address, style)])
}

fn task_status(state: &str) -> (&str, Style) {
    match state {
        "apply needed" => ("Pending apply", ALERT),
        "on stop" => ("Ready", MUTED),
        "running" => ("Running", HEADING),
        "waiting" => ("Waiting", MUTED),
        "stopped" => ("Stopped", MUTED),
        "exited (0)" => ("Completed", MUTED),
        state if state.starts_with("exited") || state.starts_with("could not") => (state, ALERT),
        "waiting (last exit 0)" => ("Waiting (last exit 0)", MUTED),
        state if state.starts_with("waiting (last exit ") => (state, ALERT),
        state => (state, MUTED),
    }
}

fn container_row<'a>(name: &'a str, state: &'a str) -> Line<'a> {
    let (label, style) = match state {
        "running" => ("Running", HEADING),
        "created" => ("Created", MUTED),
        "exited" | "stopped" => ("Stopped", MUTED),
        "not-created" => ("Not started", MUTED),
        state => (state, ALERT),
    };
    Line::from(vec![
        Span::styled(format!("  {label:<11}  "), style),
        Span::raw(name),
    ])
}

pub(super) fn key_help<'a>(keys: &[(&'a str, &'a str)]) -> Line<'a> {
    Line::from(
        keys.iter()
            .flat_map(|&(key, action)| {
                [
                    Span::styled(key, KEY),
                    Span::styled(format!(" {action}   "), MUTED),
                ]
            })
            .collect::<Vec<_>>(),
    )
}

#[cfg(test)]
mod tests {
    use projecthub_core::TaskActivity;
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn widening_task_list_fills_the_viewport_without_moving_the_selection() {
        let entry = serde_json::from_value(serde_json::json!({
            "id": "00000001",
            "name": "demo",
            "workspace_path": "/demo",
            "container_name": "demo",
            "created_at": "",
        }))
        .unwrap();
        let mut panel = RuntimePanel::new(entry);
        let activity = RuntimeActivity {
            tasks: (0..12)
                .map(|index| TaskActivity {
                    name: format!("backup-{index:02}"),
                    schedule: "Daily 13:00 Europe/Istanbul".into(),
                    state: "waiting".into(),
                })
                .collect(),
            ..RuntimeActivity::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(48, 8)).unwrap();
        panel.task_selection.select(Some(11));
        terminal
            .draw(|frame| panel.render_tasks(frame, frame.area(), &activity))
            .unwrap();
        assert!(panel.task_selection.offset() > 0);

        terminal.backend_mut().resize(100, 18);
        terminal
            .draw(|frame| panel.render_tasks(frame, frame.area(), &activity))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("backup-00"));
        assert!(screen.contains("▌ backup-11"));
    }

    #[test]
    fn runtime_panel_renders_at_minimum_size_without_panicking() {
        let entry = serde_json::from_value(serde_json::json!({
            "id": "00000001",
            "name": "demo",
            "workspace_path": "/demo",
            "container_name": "demo",
            "created_at": "",
        }))
        .unwrap();
        let mut panel = RuntimePanel::new(entry);
        let summary = ProjectSummary {
            id: "00000001".into(),
            name: "demo".into(),
            template: None,
            image: None,
            config_error: None,
            setup_pending: false,
            state: "running".into(),
            services: Default::default(),
            activity: Some(RuntimeActivity::default()),
            home_bytes: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        terminal
            .draw(|frame| panel.render(frame, Some(&summary), Some((false, "Working…"))))
            .unwrap();
        panel.tasks = true;
        terminal
            .draw(|frame| panel.render(frame, Some(&summary), None))
            .unwrap();
    }
}
