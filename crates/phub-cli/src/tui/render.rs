//! Dashboard, confirmation, and application list rendering.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph, Wrap},
};

use super::{
    BACKGROUND, SECONDARY, SELECTION, SURFACE, TEXT, WARNING,
    state::{Action, Confirmation, Dashboard, clamp_list_state},
};
use crate::{terminal_session::Session, workspace::app_state};

impl Confirmation {
    pub(super) fn render(&self, frame: &mut Frame<'_>, base: Style, notice: Style) {
        if self.action != Action::Remove {
            confirm(frame, self.action, &self.entry.name, base, notice);
            return;
        }
        let area = frame.area();
        if area.is_empty() {
            return;
        }
        let [body, input, keys] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(2.min(area.height.saturating_sub(2))),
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
        if input.width > prefix.len() as u16 && input.height > 0 {
            let cursor_x = (input.x + (prefix.len() + self.typed.len() - tail) as u16)
                .min(input.right().saturating_sub(1));
            frame.set_cursor_position((cursor_x, input.y));
        }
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

pub(super) fn confirm(
    frame: &mut Frame<'_>,
    action: Action,
    name: &str,
    base: Style,
    notice: Style,
) {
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

pub(super) fn render(
    frame: &mut Frame<'_>,
    state: &mut Dashboard,
    sessions: &[Session],
    busy_status: Option<&str>,
) {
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
    if let Some(security) = &mut state.security {
        security.render(frame, area);
        return;
    }
    if let Some(form) = &state.task_form
        && let Some(runtime) = &state.runtime
    {
        form.render(frame, area, &runtime.entry.name);
        return;
    }
    let active_message = busy_status.map(|status| (false, status));
    if let Some(runtime) = &mut state.runtime {
        let project = state
            .projects
            .iter()
            .find(|project| project.id == runtime.entry.id);
        let notice = active_message
            .or_else(|| {
                state
                    .message
                    .as_ref()
                    .map(|(error, message)| (*error, message.as_str()))
            })
            .or_else(|| state.refresh_error.as_deref().map(|error| (true, error)));
        runtime.render(frame, project, notice);
        return;
    }
    if let Some(palette) = &mut state.palette {
        palette.render(frame, area);
        return;
    }
    if let Some(apps) = &mut state.apps {
        clamp_list_state(&mut apps.selection, apps.items.len());
        let hint = active_message
            .map(|(_, msg)| msg)
            .or_else(|| state.message.as_ref().map(|(_, message)| message.as_str()))
            .unwrap_or("[Enter] Start   [Esc] Back");
        let hint_widget = Paragraph::new(hint)
            .style(if state.message.is_some() || busy_status.is_some() {
                notice
            } else {
                secondary
            })
            .wrap(Wrap { trim: true });
        let footer_rows = u16::try_from(hint_widget.line_count(area.width))
            .unwrap_or(u16::MAX)
            .clamp(1, 3)
            .min(area.height.saturating_sub(3));
        let [title, list, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(footer_rows),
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
        frame.render_widget(hint_widget, footer);
        return;
    }

    state.clamp_selection();
    let wide = area.width >= 76;
    let message = active_message
        .or_else(|| {
            state
                .message
                .as_ref()
                .map(|(error, message)| (*error, message.as_str()))
        })
        .or_else(|| {
            state
                .refresh_error
                .as_deref()
                .map(|message| (true, message))
        });

    let bottom = if busy_status.is_some() {
        vec![Line::from(vec![
            Span::styled(
                "[Esc]",
                Style::default().fg(SELECTION).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Cancel   ", secondary),
            Span::styled(
                "[Ctrl+C]",
                Style::default().fg(SELECTION).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Quit", secondary),
        ])]
    } else {
        action_rows(area, state.selected().is_some(), state.persistent)
    };

    // Keep at least 3 rows for the project list & details even on minimal heights (e.g. 24x8).
    let max_footer = area.height.saturating_sub(5);
    let status_lines = message.map_or(0, |(_, text)| {
        let wrapped = Paragraph::new(text).wrap(Wrap { trim: true });
        u16::try_from(wrapped.line_count(area.width))
            .unwrap_or(u16::MAX)
            .min(3)
            .min(max_footer)
    });
    let action_room = max_footer.saturating_sub(status_lines);
    let action_count = u16::try_from(bottom.len()).unwrap_or(u16::MAX);
    let shown_actions = action_count.min(action_room);
    let footer_rows = shown_actions + status_lines;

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
    } else if body.height <= 3 {
        [body, Rect::default()]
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
                if project.name.chars().count() > available {
                    let end = available.saturating_sub(1);
                    let truncated: String = project.name.chars().take(end).collect();
                    ListItem::new(format!("{truncated}…"))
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

    if !detail.is_empty()
        && let Some(project) = state.selected()
    {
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

    let [actions_area, status_area] = Layout::vertical([
        Constraint::Length(shown_actions),
        Constraint::Length(status_lines),
    ])
    .areas(footer);
    if !actions_area.is_empty() {
        let lines: Vec<_> = bottom
            .into_iter()
            .take(usize::from(shown_actions))
            .collect();
        frame.render_widget(Paragraph::new(lines), actions_area);
    }
    if let Some((error, text)) = message
        && !status_area.is_empty()
    {
        frame.render_widget(
            Paragraph::new(Line::styled(text, if error { notice } else { base }))
                .wrap(Wrap { trim: true }),
            status_area,
        );
    }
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
        ("x", "Security", true),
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
    use projecthub_core::lifecycle::ProjectSummary;
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn sample_summary(name: &str) -> ProjectSummary {
        ProjectSummary {
            id: "11111111".into(),
            name: name.into(),
            template: None,
            image: Some("ubuntu".into()),
            config_error: None,
            setup_pending: false,
            state: "running".into(),
            services: Default::default(),
            activity: None,
            home_bytes: None,
        }
    }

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
                projects: vec![sample_summary("robot")],
                ..Default::default()
            };
            state.selection.select(Some(0));
            terminal
                .draw(|frame| render(frame, &mut state, &[], None))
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
    fn minimum_size_dashboard_keeps_project_list_and_status_visible() {
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        let mut state = Dashboard {
            projects: vec![sample_summary("robot")],
            message: Some((true, "Stop failed".into())),
            ..Default::default()
        };
        state.selection.select(Some(0));
        terminal
            .draw(|frame| render(frame, &mut state, &[], None))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("robot"));
        assert!(screen.contains("Stop failed"));
    }

    #[test]
    fn sub_minimum_terminal_renders_enlarge_notice_without_panicking() {
        let mut terminal = Terminal::new(TestBackend::new(16, 4)).unwrap();
        let mut state = Dashboard {
            projects: vec![sample_summary("robot")],
            ..Default::default()
        };
        terminal
            .draw(|frame| render(frame, &mut state, &[], None))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("Enlarge"));
    }
}
