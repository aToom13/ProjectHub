//! Rootless Podman project environments and their local registry.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
mod build;
pub use lifecycle::desktop_export;
pub use lifecycle::devices;
pub use lifecycle::ide;
pub use lifecycle::terminal;
pub mod config;
pub mod error;
pub mod lifecycle;
pub mod podman_spec;
pub mod probe;
pub mod provisioning;
pub mod registry;
pub mod runner;
pub mod templates;
