//! Reusable security and isolation capability editor for setup and existing projects.

use crossterm::event::{KeyCode, KeyEvent};
use projecthub_core::{
    config::{Access, Capabilities, IpcMode, NetworkMode, SecurityPatch},
    registry::ProjectEntry,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph},
};

use super::{
    BACKGROUND, SECONDARY, SELECTION, SURFACE, TEXT, WARNING,
    form::widgets::{active, base, footer, muted, picker_body, picker_detail},
};

const ROW_COUNT: usize = 12;

pub(super) struct SecurityForm {
    caps: Capabilities,
    list: ListState,
}

impl SecurityForm {
    pub(super) fn new(caps: Capabilities) -> Self {
        Self {
            caps,
            list: ListState::default().with_selected(Some(0)),
        }
    }

    pub(super) fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    pub(super) fn apply_preset(&mut self, access: Access) {
        let ports = std::mem::take(&mut self.caps.ports);
        self.caps = access.capabilities();
        self.caps.ports = ports;
    }

    pub(super) fn to_patch(&self) -> SecurityPatch {
        SecurityPatch {
            access: None,
            network: Some(self.caps.network),
            ipc: Some(self.caps.ipc),
            gpu: Some(self.caps.gpu),
            gui: Some(self.caps.gui),
            virtual_gui: Some(self.caps.virtual_gui),
            audio: Some(self.caps.audio),
            usb_bus: Some(self.caps.usb_bus),
            keep_groups: Some(self.caps.keep_groups),
            selinux_confinement: Some(self.caps.selinux_confinement),
            drop_capabilities: Some(self.caps.drop_capabilities),
            no_root: Some(self.caps.no_root),
        }
    }

    pub(super) fn selected(&self) -> usize {
        self.list.selected().unwrap_or(0).min(ROW_COUNT - 1)
    }

    /// Handle navigation/toggling. Returns `true` when Enter is pressed to accept.
    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        let index = self.selected();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.list.select(Some(index.saturating_sub(1)));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.list.select(Some((index + 1).min(ROW_COUNT - 1)));
            }
            KeyCode::Home => self.list.select(Some(0)),
            KeyCode::End => self.list.select(Some(ROW_COUNT - 1)),
            KeyCode::Char('1') => self.apply_preset(Access::Isolated),
            KeyCode::Char('2') => self.apply_preset(Access::PrivateGui),
            KeyCode::Char('3') => self.apply_preset(Access::Host),
            KeyCode::Char(' ') | KeyCode::Right => self.toggle(index, 1),
            KeyCode::Left => self.toggle(index, -1),
            KeyCode::Enter => return true,
            _ => {}
        }
        false
    }

    fn toggle(&mut self, row: usize, direction: i8) {
        match row {
            0 => {
                let presets = [Access::Isolated, Access::PrivateGui, Access::Host];
                let current = match self.caps.preset_label() {
                    "isolated" => Some(0usize),
                    "private-gui" => Some(1usize),
                    "host" => Some(2usize),
                    _ => None,
                };
                let next = match current {
                    Some(i) if direction >= 0 => (i + 1) % presets.len(),
                    Some(i) => (i + presets.len() - 1) % presets.len(),
                    None => 0,
                };
                self.apply_preset(presets[next]);
            }
            1 => {
                self.caps.network = match self.caps.network {
                    NetworkMode::Isolated => NetworkMode::Host,
                    NetworkMode::Host => NetworkMode::Isolated,
                };
            }
            2 => {
                self.caps.ipc = match self.caps.ipc {
                    IpcMode::Private => IpcMode::Host,
                    IpcMode::Host => IpcMode::Private,
                };
            }
            3 => self.caps.gpu = !self.caps.gpu,
            4 => {
                self.caps.gui = !self.caps.gui;
                if self.caps.gui {
                    self.caps.virtual_gui = false;
                }
            }
            5 => {
                self.caps.virtual_gui = !self.caps.virtual_gui;
                if self.caps.virtual_gui {
                    self.caps.gui = false;
                }
            }
            6 => self.caps.audio = !self.caps.audio,
            7 => self.caps.usb_bus = !self.caps.usb_bus,
            8 => self.caps.keep_groups = !self.caps.keep_groups,
            9 => self.caps.selinux_confinement = !self.caps.selinux_confinement,
            10 => self.caps.drop_capabilities = !self.caps.drop_capabilities,
            11 => self.caps.no_root = !self.caps.no_root,
            _ => {}
        }
    }

    fn row_entry(&self, row: usize) -> (&'static str, String, &'static str) {
        let toggle = |on: bool| {
            if on {
                "enabled".to_owned()
            } else {
                "disabled".to_owned()
            }
        };
        match row {
            0 => (
                "Preset",
                match self.caps.preset_label() {
                    "isolated" => "Isolated",
                    "private-gui" => "Private GUI",
                    "host" => "Host",
                    _ => "Custom",
                }
                .to_owned(),
                "Quickly switch between Isolated (default), Private GUI, and Host presets, or press 1/2/3.",
            ),
            1 => (
                "Network",
                match self.caps.network {
                    NetworkMode::Isolated => "isolated (pasta)",
                    NetworkMode::Host => "host",
                }
                .to_owned(),
                "isolated uses rootless pasta networking with explicit port forwarding; host shares host network namespaces.",
            ),
            2 => (
                "IPC",
                match self.caps.ipc {
                    IpcMode::Private => "private",
                    IpcMode::Host => "host",
                }
                .to_owned(),
                "private isolates /dev/shm and System V IPC; host shares host IPC (needed for MIT-SHM X11 acceleration).",
            ),
            3 => (
                "GPU passthrough",
                toggle(self.caps.gpu),
                "Exposes host /dev/dri render nodes and NVIDIA CDI devices when present on the host.",
            ),
            4 => (
                "Host GUI",
                toggle(self.caps.gui),
                "Forwards host X11/Wayland sockets into the container. Mutually exclusive with Virtual GUI.",
            ),
            5 => (
                "Virtual GUI",
                toggle(self.caps.virtual_gui),
                "Runs an isolated Xvfb/Wayland desktop inside the container viewable via headless screenshots or VNC.",
            ),
            6 => (
                "Host audio",
                toggle(self.caps.audio),
                "Forwards host PipeWire/PulseAudio sockets into the container runtime directory.",
            ),
            7 => (
                "USB bus",
                toggle(self.caps.usb_bus),
                "Mounts /dev/bus/usb for robotics, embedded flashers, and live USB device probing.",
            ),
            8 => (
                "Keep host groups",
                toggle(self.caps.keep_groups),
                "Passes --group-add=keep-groups. Automatically implied when GPU, USB bus, or custom devices are configured.",
            ),
            9 => (
                "SELinux confinement",
                toggle(self.caps.selinux_confinement),
                "Keeps default container SELinux labels active and relabels managed mounts (:z/:Z) instead of passing --security-opt label=disable.",
            ),
            10 => (
                "Drop capabilities",
                toggle(self.caps.drop_capabilities),
                "Drops Linux capabilities with --cap-drop=ALL (retaining only minimal bootstrap caps unless No-root privileges is enabled).",
            ),
            _ => (
                "No-root privileges",
                toggle(self.caps.no_root),
                "Enables --security-opt=no-new-privileges and omits container NOPASSWD sudo setup.",
            ),
        }
    }

    pub(super) fn render(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        primary_hint: &str,
        error: Option<&str>,
    ) {
        self.render_with_warnings(frame, area, primary_hint, error, &[]);
    }

    pub(super) fn render_with_warnings(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        primary_hint: &str,
        error: Option<&str>,
        warnings: &[String],
    ) {
        if area.is_empty() {
            return;
        }
        let footer_rows = if area.width >= 68 || area.height <= 6 {
            1
        } else {
            2
        };
        let [body, controls] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(footer_rows)]).areas(area);
        let [list_area, detail_area] = picker_body(body);

        let items: Vec<ListItem<'_>> = (0..ROW_COUNT)
            .map(|row| {
                let (label, value, _) = self.row_entry(row);
                let val_style = match value.as_str() {
                    "enabled" | "host" => Style::default().fg(WARNING),
                    "isolated (pasta)" | "private" | "disabled" => muted(),
                    _ => active(),
                };
                ListItem::new(Line::from(vec![
                    Span::raw(format!("{label:<19} ")),
                    Span::styled(value, val_style),
                ]))
            })
            .collect();
        let list = List::new(items)
            .highlight_style(
                Style::default()
                    .fg(SELECTION)
                    .bg(SURFACE)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("› ");
        frame.render_stateful_widget(list, list_area, &mut self.list);

        let selected = self.selected();
        let (label, value, description) = self.row_entry(selected);
        let mut detail_lines = vec![
            Line::styled(format!("{label}: {value}"), active()),
            Line::raw(""),
            Line::styled(description, muted()),
        ];
        if !self.caps.ports.is_empty() {
            let ports: Vec<String> = self
                .caps
                .ports
                .iter()
                .map(|(h, g)| format!("127.0.0.1:{h}->{g}"))
                .collect();
            detail_lines.push(Line::raw(""));
            detail_lines.push(Line::styled(
                format!("Published ports: {}", ports.join(", ")),
                base(),
            ));
        }
        if !warnings.is_empty() {
            detail_lines.push(Line::raw(""));
            detail_lines.push(Line::styled(
                format!("Import warnings ({}):", warnings.len()),
                Style::default().fg(WARNING).add_modifier(Modifier::BOLD),
            ));
            for warning in warnings.iter().take(4) {
                detail_lines.push(Line::styled(
                    format!("• {warning}"),
                    Style::default().fg(WARNING),
                ));
            }
            if warnings.len() > 4 {
                detail_lines.push(Line::styled(
                    format!("... +{} more", warnings.len() - 4),
                    Style::default().fg(WARNING),
                ));
            }
        }
        picker_detail(frame, detail_area, detail_lines, error);
        footer(
            frame,
            controls,
            primary_hint,
            "↑↓ Select  Space/←→ Toggle  1/2/3 Preset  Esc Back",
        );
    }
}

pub(super) struct SecurityModal {
    pub(super) entry: ProjectEntry,
    pub(super) form: SecurityForm,
    pub(super) error: Option<String>,
}

impl SecurityModal {
    pub(super) fn open(entry: ProjectEntry, caps: Capabilities) -> Self {
        Self {
            entry,
            form: SecurityForm::new(caps),
            error: None,
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Option<SecurityPatch> {
        self.error = None;
        if self.form.key(key) {
            Some(self.form.to_patch())
        } else {
            None
        }
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        frame.render_widget(
            Block::default().style(Style::default().fg(TEXT).bg(BACKGROUND)),
            area,
        );
        if area.is_empty() {
            return;
        }
        let [header, notice, body] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(format!("Security & isolation  /  {}", self.entry.name))
                .style(active().bg(SURFACE)),
            header,
        );
        frame.render_widget(
            Paragraph::new("Changes are written to projecthub.yaml. Press [a] Apply afterwards to recreate a running container.")
                .style(Style::default().fg(SECONDARY))
                .block(Block::default().borders(Borders::NONE)),
            notice,
        );
        self.form
            .render(frame, body, "Enter Save", self.error.as_deref());
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn isolated_defaults_presets_and_mutually_exclusive_gui_toggles() {
        let mut form = SecurityForm::new(Capabilities::default());
        assert_eq!(form.capabilities().network, NetworkMode::Isolated);
        assert_eq!(form.capabilities().ipc, IpcMode::Private);
        assert!(!form.capabilities().gpu);
        assert!(!form.capabilities().gui);
        assert!(!form.capabilities().virtual_gui);

        // Preserve published ports when switching presets.
        form.caps.ports.insert(18080, 80);
        assert!(!form.key(KeyCode::Char('3').into()));
        assert_eq!(form.capabilities().preset_label(), "host");
        assert!(form.capabilities().gui);
        assert!(!form.capabilities().virtual_gui);
        assert_eq!(form.capabilities().ports.get(&18080), Some(&80));

        // Toggling virtual GUI on must disable host GUI.
        for _ in 0..5 {
            form.key(KeyCode::Down.into());
        }
        assert_eq!(form.selected(), 5);
        form.key(KeyCode::Char(' ').into());
        assert!(form.capabilities().virtual_gui);
        assert!(!form.capabilities().gui);
        assert_eq!(form.capabilities().preset_label(), "custom");

        // Toggling Drop capabilities and No-root privileges (rows 10 and 11).
        form.key(KeyCode::End.into());
        assert_eq!(form.selected(), 11);
        form.key(KeyCode::Char(' ').into());
        assert!(form.capabilities().no_root);
        form.key(KeyCode::Up.into());
        assert_eq!(form.selected(), 10);
        form.key(KeyCode::Char(' ').into());
        assert!(form.capabilities().drop_capabilities);
    }

    #[test]
    fn security_modal_renders_at_minimum_size_without_panicking() {
        let dir = crate::tui::tests::TestDir::new("sec-modal");
        let hub = projecthub_core::lifecycle::Hub::with_runner(
            projecthub_core::runner::SystemRunner,
            dir.path(),
            &dir.path().join("data"),
        )
        .unwrap();
        let entry = hub
            .create(
                "demo",
                &dir.path().join("demo"),
                &projecthub_core::lifecycle::RegisterOptions::default(),
                |_| {},
            )
            .unwrap();
        let mut modal = SecurityModal::open(entry, Capabilities::default());
        let mut terminal = Terminal::new(TestBackend::new(24, 8)).unwrap();
        terminal
            .draw(|frame| modal.render(frame, frame.area()))
            .unwrap();
    }
}
