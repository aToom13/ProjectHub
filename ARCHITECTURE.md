# ProjectHub architecture

[README](README.md) · [Development and testing](docs/development.md) · [MCP reference](MCP/README.md)

## Technical map

ProjectHub is a local Linux environment manager. A project joins a host workspace and its declarative YAML to a registry identity, an isolated container home, and a rootless Podman runtime. The CLI and TUI run in the same `phub` executable. The standalone MCP executable defaults to serving stdio and reuses the same command implementation for application and terminal launchers. [Project overview](README.md) · [CLI entry point](crates/phub-cli/src/main.rs#L3) · [Shared command entry](crates/phub-cli/src/cli/mod.rs) · [Standalone entry point](MCP/src/main.rs#L3)

| Layer | Technology and role | Evidence |
| --- | --- | --- |
| Build | Rust 2024, minimum Rust 1.100, three Cargo workspace packages | [Workspace manifest](Cargo.toml#L1) |
| Host interfaces | Clap commands, Ratatui and Crossterm dashboard, portable PTY and VT screen parsing | [CLI dependencies](crates/phub-cli/Cargo.toml#L14) · [Terminal session](crates/phub-cli/src/terminal_session.rs) |
| Engine | Rootless Podman with `crun`, OCI images and Containerfile builds, optional Podman pods (`--network=pasta` when isolated) | [Command runner](crates/projecthub-core/src/runner.rs) · [Podman arguments](crates/projecthub-core/src/podman_spec.rs) · [Services](crates/projecthub-core/src/services.rs) |
| Local state | YAML project definition, JSON registry and runtime records (`statvfs` fsid + inode), private host directories | [YAML schema](crates/projecthub-core/src/config.rs) · [Registry](crates/projecthub-core/src/registry.rs) |
| Agent interface | rmcp with Tokio over stdio, 56 typed tools with `--profile`/`--tools` filtering and bounded guest command capture | [Dependencies](crates/phub-cli/Cargo.toml#L14) · [MCP entry point](crates/phub-cli/src/mcp/mod.rs) · [Profile filter](crates/phub-cli/src/mcp/profile.rs) |
| Graphical integration | Direct host sockets or a private Sway/XWayland screen with an optional GTK-VNC viewer (`press-key`, `focus-window` parity) | [Container mounts](crates/projecthub-core/src/podman_spec.rs) · [Private screen](crates/phub-cli/src/gui.rs) · [Preview](crates/phub-cli/src/gui-view.py) |
| Portability | Versioned Zstandard tar archive with image, PAX/GNU tar validation, and filesystem members | [Snapshot and archive engine](crates/projecthub-core/src/snapshot/mod.rs) |

### Source layout

| Location | Ownership |
| --- | --- |
| [`crates/phub-cli/src/lib.rs`](crates/phub-cli/src/lib.rs), [`cli/`](crates/phub-cli/src/cli/mod.rs) | Entrypoint, Clap command tree (`args.rs`), host dispatch (`dispatch.rs`), embedded updater (`maintenance.rs`). |
| [`tui/`](crates/phub-cli/src/tui/mod.rs), [`tui/form/`](crates/phub-cli/src/tui/form/mod.rs), [`tui/security_form.rs`](crates/phub-cli/src/tui/security_form.rs), [`tui/terminal_form.rs`](crates/phub-cli/src/tui/terminal_form.rs) | Dashboard event loop, state/overview/rendering submodules, project/security/terminal setup, and keyboard navigation. |
| [`tui/runtime.rs`](crates/phub-cli/src/tui/runtime.rs), [`tui/task_form.rs`](crates/phub-cli/src/tui/task_form.rs), [`tui/jobs.rs`](crates/phub-cli/src/tui/jobs.rs) | Live ports, task editor, and background state/progress workers. |
| [`tui/commands.rs`](crates/phub-cli/src/tui/commands.rs), [`setup_progress.rs`](crates/phub-cli/src/setup_progress.rs), [`terminal_session.rs`](crates/phub-cli/src/terminal_session.rs) | Clap command palette, rendered startup progress, and authenticated PTY/OSC 777 terminal I/O. |
| [`workspace.rs`](crates/phub-cli/src/workspace.rs), [`project_options.rs`](crates/phub-cli/src/project_options.rs) | Shared tmux shell/app sessions, typed catalog options, and local terminal settings. |
| [`mcp/`](crates/phub-cli/src/mcp/mod.rs), [`MCP/`](MCP/README.md) | Shared stdio 56-tool router (`profile.rs`, `params.rs`, `exec.rs`, `projects.rs`, `sessions.rs`, `gui.rs`), standalone entry point, and installer. |
| [`gui.rs`](crates/phub-cli/src/gui.rs), [`gui.sh`](crates/phub-cli/src/gui.sh), [`gui-view.py`](crates/phub-cli/src/gui-view.py), [`lsp.rs`](crates/phub-cli/src/lsp.rs) | Private screen control (`press-key`, `focus-window`, click, screenshot) and preview, plus LSP URI relay. |
| [`config.rs`](crates/projecthub-core/src/config.rs), [`import_config.rs`](crates/projecthub-core/src/import_config.rs), [`registry.rs`](crates/projecthub-core/src/registry.rs) | YAML validation/edits (isolated defaults, `SecurityPatch`), Compose/DevContainer JSONC import, filesystem fsid/inode identity (`--refresh-identity`), and atomic state writes. |
| [`lifecycle/`](crates/projecthub-core/src/lifecycle/mod.rs), [`podman_spec.rs`](crates/projecthub-core/src/podman_spec.rs), [`services.rs`](crates/projecthub-core/src/services.rs) | Registration, Podman lifecycle (`types.rs`, `register.rs`, `runtime.rs`, `inspect.rs`, `delete.rs`), guest arguments, and sidecar pods. |
| [`build.rs`](crates/projecthub-core/src/build.rs), [`provisioning.rs`](crates/projecthub-core/src/provisioning.rs), [`templates.rs`](crates/projecthub-core/src/templates.rs) | Build fingerprints, OS/package catalog, stock image reuse, and templates. |
| [`tasks.rs`](crates/projecthub-core/src/tasks.rs), [`task-supervisor.sh`](crates/projecthub-core/src/task-supervisor.sh), [`activity.rs`](crates/projecthub-core/src/activity.rs) | Task validation and scheduling, lifecycle hooks, port mappings, and socket ownership. |
| [`probe.rs`](crates/projecthub-core/src/probe.rs), [`runner.rs`](crates/projecthub-core/src/runner.rs), [`error.rs`](crates/projecthub-core/src/error.rs) | Host capabilities, injectable subprocess execution, and operational errors. |
| [`devices.rs`](crates/projecthub-core/src/devices.rs), [`ide.rs`](crates/projecthub-core/src/ide.rs), [`desktop_export.rs`](crates/projecthub-core/src/desktop_export.rs) | Hardware discovery and YAML changes, editor attachment and shims, and desktop launchers. |
| [`terminal.rs`](crates/projecthub-core/src/terminal.rs), [`root_password.rs`](crates/projecthub-core/src/root_password.rs), [`shell_tools.rs`](crates/projecthub-core/src/shell_tools.rs) | Local terminal profiles, container root policy, shell setup, and optional Fastfetch. |
| [`snapshot/`](crates/projecthub-core/src/snapshot/mod.rs), [`setup.sh`](setup.sh), [`.github/workflows/`](.github/workflows) | Environment backup/transfer (`bundle.rs`, `validate.rs`, `acl.rs`), host installation, and release automation. |

Guest scripts provide [bootstrap](crates/projecthub-core/src/bootstrap.sh), [interactive shell entry](crates/projecthub-core/src/shell.sh), [guest controls](crates/projecthub-core/src/shell-control.sh), [Bash/POSIX startup](crates/projecthub-core/src/shellrc.sh), [Fish startup](crates/projecthub-core/src/shellrc.fish), and [private screen provisioning](crates/projecthub-core/src/virtual-gui-setup.sh).

### Commands and verification

Run these commands from the repository root. [Developer guide](docs/development.md)

| Command | Purpose | Evidence |
| --- | --- | --- |
| `cargo build --locked --workspace` | Build the core and both executables | [Workspace members](Cargo.toml#L1) |
| [`cargo run --locked -p phub-cli -- tui`](crates/phub-cli/src/cli/dispatch.rs) | Open the dashboard from this checkout | [Command entry point](crates/phub-cli/src/cli/dispatch.rs) |
| `cargo run --locked -p phub-mcp` | Start the standalone stdio server for an MCP client | [Standalone entry point](MCP/src/main.rs#L3) |
| `cargo fmt --all --check` | Check source formatting | [CI workflow](.github/workflows/ci.yml) |
| `cargo check --workspace --locked` | Type-check locked workspace packages | [CI workflow](.github/workflows/ci.yml) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Run strict Clippy | [CI workflow](.github/workflows/ci.yml) |
| `cargo test --workspace --all-targets --locked` | Run core, CLI, TUI, and MCP tests | [CI workflow](.github/workflows/ci.yml) |
| `cargo test --locked -p phub-cli --test mcp_stdio` | Check bundled tool discovery | [Bundled MCP test](crates/phub-cli/tests/mcp_stdio.rs) |
| `cargo test --locked -p phub-mcp --test stdio` | Check argument-free standalone startup with an empty PATH | [Standalone MCP test](MCP/tests/stdio.rs) |
| `bash tests/setup-mcp.sh target/debug/phub` | Verify the CLI installer and Codex ownership rules with fixture downloads | [Installer smoke test](tests/setup-mcp.sh) |
| `cargo build --release --locked -p phub-cli -p phub-mcp` | Build both release executables | [Release workflow](.github/workflows/release.yml) |

CI runs on pushes to `main` and pull requests. The release job runs on `v*` tags and checks the binary version against the tag before publishing Linux x86-64 executables and SHA-256 files. Required checks and branch protection are **[UNVERIFIED]** from the checkout. [CI triggers](.github/workflows/ci.yml#L3) · [Release job](.github/workflows/release.yml)

### Deployment and runtime versions

| Surface | Version or selection | Evidence |
| --- | --- | --- |
| Host and CI | Linux and rootless Podman. Multi-distro CLI installer (`pacman`, `apt-get`, `dnf`, `zypper`, generic fallback) plus static musl, `.deb`, `.rpm`, and Arch `PKGBUILD` packaging. CI uses `ubuntu-latest`. Release uses `ubuntu-24.04` and Rust 1.100.0. | [Host setup checks](setup.sh#L181) · [Packaging](packaging) · [CI](.github/workflows/ci.yml) · [Release](.github/workflows/release.yml) |
| Stock guest images | Ubuntu 24.04/22.04, Debian 13/12, Alpine 3.23/3.22, Arch `latest` on x86-64. Raspberry Pi OS uses a user-supplied native ARM image. | [Stock image selection](crates/projecthub-core/src/provisioning.rs#L93) |
| Language and robotics templates | Node uses `22-bookworm-slim`. ROS 2 uses Jazzy Desktop Full. ROS 1 templates use Noetic on Focal. | [Built-in templates](crates/projecthub-core/src/templates.rs#L29) |
| Databases and caches | The workspace selects sidecar images. Redis 7 Alpine is a documentation example. Application data upgrade procedures belong to the selected service. | [Service schema](crates/projecthub-core/src/config.rs#L137) · [Service example](docs/configuration.md#services) |
| Compatibility | Noetic is explicitly marked end of life. Support dates for rolling images and third-party packages are **[UNVERIFIED]** here. Catalog image reuse is keyed to the locally resolved base image ID and recipe. | [Template descriptions](crates/projecthub-core/src/templates.rs#L53) · [Catalog image preparation](crates/projecthub-core/src/lifecycle/runtime.rs) |

## Checkout context

| Item | Value |
| --- | --- |
| Remote | [`aToom13/ProjectHub`](https://github.com/aToom13/ProjectHub) |
| Branch | `main` |
| Base commit | [`74aef5f`](https://github.com/aToom13/ProjectHub/commit/74aef5f), plus local changes for `0.4.1` |
| Workspace version | `0.4.1`, from [Cargo.toml](Cargo.toml#L6) |
| License | MIT ([LICENSE](LICENSE)) and `license = "MIT"` across all workspace [Cargo manifests](Cargo.toml#L7) |

The README is the entry point for users. The developer guide owns build and test instructions. This document follows the checked-out source, including local changes pending publication. Runtime dependencies such as Podman, tmux, optional editors, and display tools run as local host processes. The MCP server uses stdio from the client and needs no service port. [Dependency and integration guide](docs/integrations.md) · [MCP startup](crates/phub-cli/src/mcp/mod.rs)

Cold builds and first starts can wait for image pulls, build context scanning, or package installation. Thin custom images need the guest tools used by the selected workflow. The Rust tests use mock subprocesses for many engine cases. Test hardware, live graphics, and networking on a representative rootless host. [Developer smoke tests](docs/development.md) · [Runner](crates/projecthub-core/src/runner.rs) · [Guest package setup](crates/projecthub-core/src/virtual-gui-setup.sh)

## Architectural blueprint

### System context

```mermaid
flowchart LR
    Developer["Developer"] --> ProjectHub["ProjectHub on Linux"]
    Agent["Local MCP client"] --> ProjectHub
    ProjectHub --> Workspace["Host workspace"]
    ProjectHub --> Podman["Rootless Podman and OCI images"]
    ProjectHub --> Host["Optional terminal, editor and display tools"]
```

### Runtime components

```mermaid
flowchart TB
    CLI["phub CLI and TUI"] --> Hub["projecthub-core Hub"]
    MCP["phub mcp or phub-mcp"] --> Hub
    CLI --> Sessions["Registry-scoped tmux"]
    MCP --> Sessions
    CLI --> GUI["Private GUI adapter"]
    MCP --> GUI
    Hub --> State["YAML, registry and isolated HOME"]
    Hub --> Runner["CommandRunner"]
    Runner --> Pod["Podman runtime"]
    Pod --> Main["Main container"]
    Pod --> Services["Optional sidecars"]
    Main --> Tasks["Optional task supervisor"]
    GUI --> Main
```

The core has no terminal UI or MCP server dependency. The host layer shares operations through `Hub` and `Workspace` and owns interaction-specific policy. Cargo dependencies establish this direction. `CommandRunner` lets core tests substitute Podman and exercise ordering and rollback. [Core manifest](crates/projecthub-core/Cargo.toml) · [CLI manifest](crates/phub-cli/Cargo.toml) · [Standalone manifest](MCP/Cargo.toml) · [Runner interface](crates/projecthub-core/src/runner.rs)

### Apply request

```mermaid
sequenceDiagram
    participant Client as CLI, TUI or MCP
    participant Hub
    participant Podman
    Client->>Hub: Apply confirmed project changes
    Hub->>Hub: Lock project, validate YAML, record recovery state
    Hub->>Podman: Prepare image, stop previous runtime
    Hub->>Podman: Create replacement, bootstrap and run setup
    alt Replacement starts
        Hub->>Podman: Retire previous runtime
        Hub-->>Client: Applied
    else Replacement fails
        Hub->>Podman: Restore previous runtime and running members
        Hub-->>Client: Error with recovery outcome
    end
```

Image preparation precedes replacement. `apply` uses alternate runtime slots and preserves shared workspace and data mounts. A successful replacement discards the old writable layer. Startup or setup code can still alter shared files before an error, so recovery restores the runtime and its running members. [Apply and recovery](crates/projecthub-core/src/lifecycle/runtime.rs) · [Backup semantics](docs/backup-and-transfer.md)

### Cross-cutting rules

| Concern | Implementation and boundary | Evidence |
| --- | --- | --- |
| Identity and privilege | A regular host user owns the registry. Podman maps the guest identity and configured groups. Optional guest root authentication uses the saved sudo policy. | [Hub and identity](crates/projecthub-core/src/lifecycle/mod.rs) · [Root password policy](crates/projecthub-core/src/root_password.rs) |
| Consistency | Registry locks protect registrations, project locks serialize lifecycle changes, and validated YAML edits use compare-before-write and atomic replacement. | [Registry writes](crates/projecthub-core/src/registry.rs) · [YAML editing](crates/projecthub-core/src/config.rs) · [Project lock](crates/projecthub-core/src/lifecycle/mod.rs) |
| Secrets | Local policy files are private. The root password hash is supplied through stdin to bootstrap. YAML values, logs, images, and archives can carry credentials. | [Root policy](crates/projecthub-core/src/root_password.rs) · [Archive guide](docs/backup-and-transfer.md) |
| Logging and errors | CLI and TUI show progress and diagnostics. Tasks write to container logs. MCP returns structured errors or bounded captured output. | [Progress renderer](crates/phub-cli/src/setup_progress.rs) · [Supervisor](crates/projecthub-core/src/task-supervisor.sh) · [MCP subprocess capture](crates/phub-cli/src/mcp/exec.rs) |
| Host access | Network, IPC, devices, graphics, and audio are project capabilities. Private GUI input connects to the designated project socket. | [Capabilities](crates/projecthub-core/src/config.rs) · [Private socket handling](crates/phub-cli/src/gui.rs) |
| Governance | Cargo forbids unsafe code and CI checks Rust. Release generation checks tag versions and checksums. Platform protection settings require separate verification. | [Workspace lints](Cargo.toml) · [CI](.github/workflows/ci.yml) · [Release](.github/workflows/release.yml) |

### Decisions inferred from the source

- **[INFERRED] Keep source and durable data on the host.** Bind mounts allow editor interoperability and give runtime replacement a defined persistence boundary. [Runtime mounts](crates/projecthub-core/src/podman_spec.rs) · [Archive layout](crates/projecthub-core/src/snapshot/mod.rs)
- **[INFERRED] Reuse local primitives for lifecycle and sessions.** Podman owns the containers and tmux owns reattachable shells. Both remain available after a dashboard disconnect. [Podman orchestration](crates/projecthub-core/src/lifecycle/runtime.rs) · [Workspace sessions](crates/phub-cli/src/workspace.rs)
- **[INFERRED] Keep terminal and MCP behavior on one implementation.** Domain methods own validation and state changes. The UI and MCP choose their own input and output forms. [Shared command dispatch](crates/phub-cli/src/cli/dispatch.rs) · [MCP project resolution](crates/phub-cli/src/mcp/mod.rs)

### Add a feature

1. For a persisted setting, add validation and compatibility defaults to the core schema and account for runtime drift.
2. Implement the operation in the owning module. Reuse it from the CLI, dashboard jobs, and MCP when it belongs to project management.
3. Add focused tests for observable behavior and recovery where appropriate. Check CLI help and MCP tool discovery when interfaces change.
4. Update the usage guide or schema reference and the architecture links. [Schema and digest](crates/projecthub-core/src/config.rs) · [Shared dispatcher](crates/phub-cli/src/cli/dispatch.rs) · [TUI jobs](crates/phub-cli/src/tui/jobs.rs) · [Verification](docs/development.md)

## Subsystem deep dives

### Runtime lifecycle and replacement

`ProjectEntry` binds a stable ID to the canonical workspace and recorded filesystem identity. Registry version 1 rejects invalid or duplicate identifiers, names, and paths. `Hub` resolves a workspace or explicit name before operating on a labeled Podman runtime. ProjectHub data defaults to `~/.local/share/projecthub`. Set an absolute `PROJECTHUB_DATA_DIR` for a separate registry. The project home is `envs/<id>/home` inside that registry. Podman stores images and writable container layers separately. [Registry identity and storage](crates/projecthub-core/src/registry.rs) · [Ownership inspection](crates/projecthub-core/src/lifecycle/inspect.rs)

On a cold start, the engine prepares the image and sidecars, creates the runtime, and bootstraps the mapped user and shell support. It runs pending provisioning before ordered setup, persisting progress after each successful step. On a warm start, drift is reported while the existing setup-complete runtime can still start. `apply` is the explicit replacement path. `clean` drops isolated runtime data and keeps the workspace. `delete` checks workspace identity before removing its files. [Runtime preparation](crates/projecthub-core/src/lifecycle/runtime.rs) · [Start logic](crates/projecthub-core/src/lifecycle/runtime.rs) · [Setup checkpoints](crates/projecthub-core/src/lifecycle/runtime.rs) · [Destructive lifecycle](crates/projecthub-core/src/lifecycle/delete.rs)

### Task activation and runtime activity

A task definition is a typed `start`, `every`, `daily`, `hourly`, or `stop` variant. Saving or removing a task edits the desired YAML. A runtime with tasks uses a guest supervisor as PID 1. It waits for a gate written after successful provisioning and setup, then runs commands as the mapped project user. Scheduled commands run while the container is active. Clock task execution markers live in the isolated home. Graceful stop signals the supervisor and lets shutdown hooks run within their configured timeouts. [Task types and validation](crates/projecthub-core/src/tasks.rs) · [Task-enabled container spec](crates/projecthub-core/src/podman_spec.rs) · [Gate activation](crates/projecthub-core/src/lifecycle/runtime.rs) · [Supervisor](crates/projecthub-core/src/task-supervisor.sh)

```mermaid
flowchart LR
    Saved["Tasks saved in YAML"] --> Apply["Apply or create runtime"]
    Apply --> Gate["Complete bootstrap, provision and setup"]
    Gate --> Running["Start and scheduled commands"]
    Running --> Stop["Graceful shutdown hooks"]
    Running --> Activity["Guest task status and container logs"]
```

Port reporting joins actual Podman mappings to TCP listeners and bound UDP sockets owned by the selected project's processes. The collector identifies processes through Podman and matches socket inodes using Linux procfs. The UI describes published mappings separately and marks observed guest listeners. In host-network mode it scopes the view to container processes. The dashboard and MCP consume the same runtime activity. [Runtime collection](crates/projecthub-core/src/lifecycle/inspect.rs) · [Socket attribution](crates/projecthub-core/src/activity.rs) · [Runtime view](crates/phub-cli/src/tui/runtime.rs)

### Interactive sessions and private GUI

A dashboard terminal attaches a PTY to a registry-scoped tmux session when tmux is present. Shell tabs and exported apps share the same private server, with project IDs in session names. The CLI and MCP can reopen or close them, and MCP validates a session belongs to the selected project before reading or sending input. The dashboard runs Podman operations in background jobs and resumes terminal rendering independently. [Workspace identity](crates/phub-cli/src/workspace.rs) · [Shell input](crates/phub-cli/src/workspace.rs) · [TUI refresh and worker](crates/phub-cli/src/tui/overview.rs) · [MCP session ownership](crates/phub-cli/src/mcp/sessions.rs)

Private GUI mode enables isolated networking and suppresses host display forwarding. The guest supervisor starts Sway and XWayland. Host-side adapters capture PNG output and send text, keypresses, and pointer events through the project's own display. The optional viewer uses a project Unix socket and starts WayVNC on demand. The viewer retries once after a disconnect. [GUI enablement](crates/projecthub-core/src/lifecycle/runtime.rs) · [Guest compositor](crates/phub-cli/src/gui.sh) · [Preview and input](crates/phub-cli/src/gui.rs)

## Confidence and evidence

| Area | Confidence |
| --- | --- |
| Build, module ownership, configuration, and lifecycle | High. Workspace manifests and implementation were inspected. |
| MCP contract and package | High. The bundled and standalone stdio tests verify startup and discovery. The [developer guide](docs/development.md) lists host-level checks separately. |
| Deployment runtime support | High for declared platform and image references. Live behavior varies with host drivers, packages, and attached hardware. |
| Architectural intent | Inferred from the implementation and shared boundaries above. |
| Remote release availability and branch protection | Unverified from the local checkout. |
| Repository license | MIT ([LICENSE](LICENSE) and Cargo manifests). |

Primary source references are the [CLI dispatch](crates/phub-cli/src/cli/dispatch.rs), [lifecycle engine](crates/projecthub-core/src/lifecycle/mod.rs), [schema](crates/projecthub-core/src/config.rs), [registry](crates/projecthub-core/src/registry.rs), [stdio server](crates/phub-cli/src/mcp/mod.rs), and [release workflow](.github/workflows/release.yml).
