# ProjectHub architecture

[ProjectHub README](README.md) · [Development and testing](docs/development.md)

ProjectHub is a Rust workspace with a host executable and a reusable core. The executable handles input, output, and terminal presentation. The core owns project state and invokes local rootless Podman. A project consists of a host workspace, a registry entry, a declarative configuration, and an optional runtime.

## Crate and module map

### Host interfaces · `crates/phub-cli`

| Module | Responsibility |
| --- | --- |
| [`main.rs`](crates/phub-cli/src/main.rs) | Clap command tree, argument validation, project resolution, human and JSON output, exit codes, and confirmations. |
| [`project_options.rs`](crates/phub-cli/src/project_options.rs) | Typed catalog arguments, local terminal preferences, and hidden password entry. |
| [`tui.rs`](crates/phub-cli/src/tui.rs) | Dashboard layout, project selection, refresh, confirmations, external terminal windows, and shell focus. |
| [`tui/form.rs`](crates/phub-cli/src/tui/form.rs) | Registration wizard, source choices, and application catalog selection. |
| [`tui/terminal_form.rs`](crates/phub-cli/src/tui/terminal_form.rs) | Emulator, guest shell, and password form with masked input. |
| [`tui/jobs.rs`](crates/phub-cli/src/tui/jobs.rs) | Background registration and runtime operations so blocking work stays off the dashboard event loop. |
| [`tui/commands.rs`](crates/phub-cli/src/tui/commands.rs) | Command menu using Clap metadata and the same host executable as the CLI. It forwards parsed arguments without a host shell. |
| [`terminal_session.rs`](crates/phub-cli/src/terminal_session.rs) | PTY ownership, input queues, resize, VT screen state, scrollback, and managed guest control messages. |

### Runtime and project state · `crates/projecthub-core`

| Module | Responsibility |
| --- | --- |
| [`config.rs`](crates/projecthub-core/src/config.rs) | YAML schema, defaults, validation, and configuration digest. |
| [`registry.rs`](crates/projecthub-core/src/registry.rs) | Project identifiers, canonical workspace records, identity tracking, locks, and atomic state writes. |
| [`lifecycle.rs`](crates/projecthub-core/src/lifecycle.rs) | `Hub` orchestration, project resolution, create/start/stop/apply/clean/delete, and Podman ownership checks. |
| [`podman_spec.rs`](crates/projecthub-core/src/podman_spec.rs) | Deterministic Podman create and exec arguments, namespace settings, mounts, identity, and ROS environment wrapping. |
| [`probe.rs`](crates/projecthub-core/src/probe.rs) | Host identity, devices, GPU, session sockets, and diagnostics. |
| [`runner.rs`](crates/projecthub-core/src/runner.rs) | Injectable command execution. Supports captured results, live stderr progress, inherited streams, and private descriptor input. |
| [`error.rs`](crates/projecthub-core/src/error.rs) | Structured failures with operation context and secondary recovery errors. |
| [`templates.rs`](crates/projecthub-core/src/templates.rs) and [`provisioning.rs`](crates/projecthub-core/src/provisioning.rs) | Built-in and user templates, OS and package catalog, compatibility checks, and first-start package commands. |
| [`build.rs`](crates/projecthub-core/src/build.rs) and [`services.rs`](crates/projecthub-core/src/services.rs) | Validated Containerfile build inputs and image reuse, plus Podman pods and persistent service data. |
| [`snapshot.rs`](crates/projecthub-core/src/snapshot.rs) | Snapshot commits, portable archive staging and validation, ownership/ACL restoration, and imported image seeds. |
| [`devices.rs`](crates/projecthub-core/src/devices.rs) | Device discovery and validated YAML edits. |
| [`ide.rs`](crates/projecthub-core/src/ide.rs) and [`desktop_export.rs`](crates/projecthub-core/src/desktop_export.rs) | Editor profiles, LSP wrappers, application launchers, and icon lifecycle. |
| [`terminal.rs`](crates/projecthub-core/src/terminal.rs), [`root_password.rs`](crates/projecthub-core/src/root_password.rs), and [`shell_tools.rs`](crates/projecthub-core/src/shell_tools.rs) | Local terminal preferences, container root policy, guest shell installation, and best-effort Fastfetch. |

The guest-side scripts include [bootstrap](crates/projecthub-core/src/bootstrap.sh), [shell startup](crates/projecthub-core/src/shell.sh), [guest controls](crates/projecthub-core/src/shell-control.sh), and the [POSIX/Bash](crates/projecthub-core/src/shellrc.sh) and [Fish](crates/projecthub-core/src/shellrc.fish) startup hooks. They install the shell interface and choose the appropriate interactive invocation.

## Runtime flow

1. Registration validates the selected source, records a canonical workspace and identity, and creates private environment state.
2. A shell or command resolves the project, checks ownership and the configuration, then finds or creates the runtime. Creation prepares the main and service images before building the Podman specification. Stock catalog recipes share a local image keyed by the base image ID and installation script. A per-recipe lock serializes image creation.
3. Bootstrap maps the invoking user's UID, GID, and username into the container. It prepares the guest home, shell controls, local hostname resolution, and sudo policy. The host's real home directory stays separate from the guest home.
4. On a fresh runtime, pending catalog provisioning precedes ordered setup. Stock catalog images already contain their selected packages. Runtime metadata tracks configuration drift and successful setup steps. Interactive launches also prepare the selected shell and attempt Fastfetch installation.
5. The command runs in the guest. Each managed interactive shell has a PTY. When tmux is available, the workspace owns one tmux session per terminal tab and runs background application launches on the same private server. Closing the dashboard ends its attachments, allowing it to reconnect later. Shell navigation emits a project-scoped terminal control sequence that the dashboard consumes. The MCP stdio entry point uses the core for inspection and the existing non-interactive guest command path for execution.

Project locks serialize state-changing operations for a single entry. Registry locks protect short registration transactions. Dashboard background work keeps project refresh and PTY handling independent of long Podman operations. The runner supports test doubles for failure and ordering tests.

## Storage and ownership

The host workspace contains project source and `projecthub.yaml`. Local state defaults to `~/.local/share/projecthub`. An absolute `PROJECTHUB_DATA_DIR` overrides this location. Local state contains the registry, isolated homes in `envs/<id>/home`, runtime metadata, service volumes, and local policies. Podman owns runtime layers and image storage.

The core checks managed-container labels and project IDs before acting on an existing runtime. Workspace deletion verifies the registered directory identity before removal. Namespace-aware cleanup handles files created by mapped guest users. Terminal preferences and root password policy are stored in private files. The root password hash is sent to bootstrap through standard input when needed and kept out of progress output.

## Trust boundaries

Rootless Podman maps container privileges into the current user's namespaces. Project files are writable from the guest when mounted. Host networking, host IPC, display sockets, audio sockets, and devices deliberately extend guest access. Use trusted images, setup commands, and archives, and enable the host integrations your project needs.

The original phase planning notes are available in [Phase 1](Faz1.md), [Phase 2](Faz2.md), and [Phase 3](Faz3.md). Use this guide and the command's help for the implemented behavior.
