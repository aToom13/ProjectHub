//! Rootless Podman project environments and their local registry.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
mod activity;
mod build;
pub use activity::{Listener, PublishedPort, RuntimeActivity, TaskActivity, local_http_url};
pub use lifecycle::desktop_export;
pub use lifecycle::devices;
pub use lifecycle::ide;
pub use lifecycle::terminal;
pub mod config;
pub mod error;
pub mod import_config;
pub mod lifecycle;
pub mod podman_spec;
pub mod probe;
pub mod provisioning;
pub mod registry;
pub mod runner;
pub mod tasks;
pub mod templates;
