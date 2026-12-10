//! Keyboard-driven project browser.

use std::{
    io::{self, IsTerminal, Stdout},
    path::Path,
};

use anyhow::{Context, Result, bail};
use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use projecthub_core::lifecycle::{Hub, ProjectSummary};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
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

pub(crate) fn run(hub: &Hub) -> Result<i32> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("phub tui needs a terminal; use phub list for pipelines");
    }
    let mut state = Dashboard::default();
    state.refresh(hub);
    while let Some(name) = interact(hub, &mut state)? {
        let result = hub
            .resolve(Some(&name), Path::new(""))
            .and_then(|project| hub.shell(&project, false, |message| eprintln!("{message}")));
        state.message = match result {
            Err(err) => Some((true, err.to_string())),
            Ok(code) if code != 0 => Some((true, format!("Shell exited with status {code}"))),
            Ok(_) => None,
        };
        state.refresh(hub);
    }
    Ok(0)
}

struct Screen(Terminal<CrosstermBackend<Stdout>>);

impl Screen {
    fn open() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let result = (|| {
            execute!(io::stdout(), EnterAlternateScreen)?;
            Terminal::new(CrosstermBackend::new(io::stdout())).map(Self)
        })();
        if result.is_err() {
            restore();
        }
        result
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
    let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
}

#[derive(Default)]
struct Dashboard {
    projects: Vec<ProjectSummary>,
    selection: ListState,
    confirming: bool,
    message: Option<(bool, String)>,
}

impl Dashboard {
    fn selected(&self) -> Option<&ProjectSummary> {
        self.selection
            .selected()
            .and_then(|index| self.projects.get(index))
    }

    fn refresh(&mut self, hub: &Hub) {
        match hub.overview() {
            Ok(mut projects) => {
                projects.sort_by(|a, b| a.name.cmp(&b.name));
                let index = self.selected().and_then(|project| {
                    projects
                        .iter()
                        .position(|candidate| candidate.name == project.name)
                });
                self.selection
                    .select(index.or_else(|| (!projects.is_empty()).then_some(0)));
                self.projects = projects;
            }
            Err(err) => self.message = Some((true, err.to_string())),
        }
    }

    fn change_runtime(&mut self, hub: &Hub, clean: bool) {
        let Some(project) = self.selected() else {
            return;
        };
        let name = &project.name;
        let result = hub.resolve(Some(name), Path::new("")).and_then(|entry| {
            if clean {
                hub.clean(&entry)
            } else {
                hub.stop(&entry)
            }
        });
        self.message = Some(match result {
            Ok(()) if clean => (false, format!("Cleaned {name}. Project files kept.")),
            Ok(()) => (false, format!("Stopped {name}.")),
            Err(err) => (true, err.to_string()),
        });
        self.refresh(hub);
    }
}

fn interact(hub: &Hub, state: &mut Dashboard) -> Result<Option<String>> {
    let mut screen = Screen::open().context("Open ProjectHub terminal")?;
    loop {
        let area = screen
            .0
            .draw(|frame| render(frame, state))
            .context("Draw ProjectHub terminal")?
            .area;
        let Event::Key(key) = event::read().context("Read terminal input")? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(None);
        }
        if area.width < 24 || area.height < 8 {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                return Ok(None);
            }
            continue;
        }
        if state.confirming {
            match key.code {
                KeyCode::Char('y' | 'Y') => {
                    state.confirming = false;
                    state.change_runtime(hub, true);
                }
                KeyCode::Esc | KeyCode::Char('n' | 'N') => state.confirming = false,
                _ => {}
            }
            continue;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Ok(None),
            KeyCode::Down | KeyCode::Char('j') => state.selection.select_next(),
            KeyCode::Up | KeyCode::Char('k') => state.selection.select_previous(),
            KeyCode::Home => state.selection.select_first(),
            KeyCode::End => state.selection.select_last(),
            KeyCode::Char('r') => {
                state.message = None;
                state.refresh(hub);
            }
            KeyCode::Char('s') => state.change_runtime(hub, false),
            KeyCode::Char('c') => state.confirming = state.selected().is_some(),
            KeyCode::Enter => {
                if let Some(project) = state.selected() {
                    return Ok(Some(project.name.clone()));
                }
            }
            _ => {}
        }
    }
}

fn render(frame: &mut Frame<'_>, state: &mut Dashboard) {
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

    if state.confirming
        && let Some(project) = state.selected()
    {
        let mut lines = vec![Line::styled(
            "Clean project",
            notice.add_modifier(Modifier::BOLD),
        )];
        let columns = usize::from(area.width);
        // Registered project names are ASCII. Show every character before accepting a destructive action.
        for start in (0..project.name.len()).step_by(columns) {
            lines.push(Line::styled(
                &project.name[start..(start + columns).min(project.name.len())],
                base.add_modifier(Modifier::BOLD),
            ));
        }
        lines.extend([
            Line::raw(""),
            Line::styled("Remove isolated HOME and runtime?", secondary),
            Line::styled("[y] Clean  [Esc] Cancel", notice),
        ]);
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
        return;
    }
    let wide = area.width >= 76;
    let mut bottom = if area.width >= 68 {
        vec![Line::styled(
            "[↑↓] Select  [Enter] Shell  [s] Stop  [c] Clean  [r] Refresh  [Esc] Quit",
            secondary,
        )]
    } else if area.width >= 47 {
        vec![
            Line::styled("[↑↓] Select  [Enter] Shell  [s] Stop", secondary),
            Line::styled("[c] Clean  [r] Refresh  [Esc] Quit", secondary),
        ]
    } else {
        vec![
            Line::styled("[↑↓] Select [Esc] Quit", secondary),
            Line::styled("[Enter] Shell [s] Stop", secondary),
            Line::styled("[c] Clean [r] Refresh", secondary),
        ]
    };
    let action_rows = bottom
        .iter()
        .map(|line| {
            u16::try_from(line.width())
                .unwrap_or(u16::MAX)
                .div_ceil(area.width)
        })
        .sum::<u16>();
    let status_lines = state.message.as_ref().map_or(0, |(_, message)| {
        let wrapped = Paragraph::new(message.as_str()).wrap(Wrap { trim: true });
        let room = area.height.saturating_sub(action_rows + 4);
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
            Paragraph::new("No projects. Try phub create.")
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
        let mut lines = vec![
            Line::styled(project.name.as_str(), base.add_modifier(Modifier::BOLD)),
            Line::from(vec![
                Span::styled("State    ", secondary),
                Span::raw(&project.state),
            ]),
        ];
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
    if let Some((error, message)) = &state.message {
        bottom.push(Line::styled(
            message.as_str(),
            if *error { notice } else { base },
        ));
    }
    frame.render_widget(Paragraph::new(bottom).wrap(Wrap { trim: true }), footer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn clean_confirmation_shows_full_project_identity_at_minimum_size() {
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        let mut state = Dashboard {
            projects: vec![ProjectSummary {
                name: "shared-prefix-for-two-projects-alpha".into(),
                template: None,
                image: None,
                config_error: None,
                state: "running".into(),
                home_bytes: None,
            }],
            confirming: true,
            ..Default::default()
        };
        state.selection.select(Some(0));
        terminal.draw(|frame| render(frame, &mut state)).unwrap();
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
                    name: "robot".into(),
                    template: None,
                    image: Some("ubuntu".into()),
                    config_error: None,
                    state: "running".into(),
                    home_bytes: None,
                }],
                ..Default::default()
            };
            state.selection.select(Some(0));
            terminal.draw(|frame| render(frame, &mut state)).unwrap();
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
            ] {
                assert!(screen.contains(text), "{width}: missing {text}");
            }
        }
    }
}
