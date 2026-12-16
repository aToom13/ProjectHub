//! Command-line interface for ProjectHub.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod cli;
mod gui;
mod lsp;
mod mcp;
mod project_options;
mod setup_progress;
mod terminal_session;
mod tui;
mod workspace;

pub use cli::entry;
pub(crate) use cli::{Cli, HostEditor, Target};

pub(crate) const DASHBOARD_SHELL: &str = "dashboard-shell";
pub(crate) const DASHBOARD_APP: &str = "dashboard-app";
