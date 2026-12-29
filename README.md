# ProjectHub

[![M8ven Score](https://m8ven.ai/badge/mcp/atoom13-projecthub-w7k9hd?v=c98525cb3fdee0928b81b699f99f42cb)](https://m8ven.ai/mcp/atoom13-projecthub-w7k9hd?s=readme)

ProjectHub runs Linux development environments in rootless Podman. Keep your code in its existing host directory, give each project its own container home and tools, and manage its shells, services, and tasks through a CLI, terminal dashboard, or local MCP client.

| Workflow | What ProjectHub provides |
| --- | --- |
| Set up a project | Register an existing folder or create a new one from an OS profile, a trusted OCI image, or a Containerfile. Save packages, services, and access settings in `projecthub.yaml`. |
| Work across projects | Open multiple terminal tabs, reattach to them with tmux, and run commands from the CLI. |
| Run services | Publish ports on an isolated network, inspect which processes are listening, and run startup, interval, hourly, daily, or shutdown tasks. |
| Use desktop tools | Launch exported apps, attach VS Code to rootless Podman, use guest language servers, or give an agent a private graphical session. |
| Transfer an environment | Snapshot installed software or export the workspace, isolated home, service data, and images together. |

## Install

ProjectHub runs on Linux as a regular user with rootless Podman and `crun`. Use tmux 3.3 or later for persistent shell tabs and background applications. Host device and graphics integrations depend on the Linux session and its permissions.

### Linux x86-64 (Arch/CachyOS, Ubuntu/Debian, Fedora/RHEL, openSUSE, or static musl)

The setup script detects your distribution (`pacman`, `apt-get`, `dnf`, or `zypper`), installs missing host dependencies with confirmation, verifies the release SHA-256 checksum, and installs `~/.local/bin/phub`. It also supports `--static` (musl binary with automatic fallback on older glibc), `--skip-deps`, `--no-modify-path`, `--no-codex`, and `--mcp-profile`. Native `.deb`, `.rpm`, `.tar.gz`, and Arch `PKGBUILD` templates are also available under [Releases](https://github.com/aToom13/ProjectHub/releases) and [`packaging/`](packaging). Use `phub --update` to update the managed installation. [Setup and maintenance](docs/usage.md#setup-and-maintenance)

```sh
curl -fsSL https://raw.githubusercontent.com/aToom13/ProjectHub/main/setup.sh | bash
# Optional flags: bash -s -- --static --mcp-profile core
phub -v
phub doctor
```

### Build from source

From a checkout, install the host dependencies and use Rust 1.100 or later. Add `~/.cargo/bin` to your PATH for commands installed by Cargo. [Host dependencies and checks](docs/development.md#prerequisites)

```sh
cargo install --locked --path crates/phub-cli
phub -v
```

For an MCP-only installation, run `bash MCP/install.sh --source` from the checkout. [Standalone MCP setup](MCP/README.md)

## Quick start

Create an isolated Ubuntu development project and install Python from the catalog. The first start prepares the image and runs the project setup. [Registration and software selection](docs/usage.md#registration-and-provisioning)

New projects default to `isolated` security (`network: isolated`, `ipc: private`, host GPU/GUI/audio/USB/keep-groups disabled). Adjust presets or individual capabilities at creation time, with `phub security`, or in the TUI (`Security` wizard page or `[x] Security` from the dashboard).

```sh
phub create demo --os ubuntu-24.04 --package python-3.12 --no-start
phub security demo --network host --gpu
phub run demo -- python3 --version
phub tui
```

To register an existing directory in place, run `phub init --path ./my-project`. Use `--from-compose` or `--from-devcontainer` to import existing `compose.yaml` / `docker-compose.yml` or `.devcontainer/devcontainer.json` projects directly (the TUI wizard also auto-detects both). If a directory's filesystem identity changes (for example after restoring or changing filesystems), recover explicitly with `phub init --path ./my-project --refresh-identity`. Run `phub shell` from the registered directory to work inside it. [Configuration reference](docs/configuration.md)

In the dashboard, press `Enter` to open a shell and `F2` to return to the project list. Press `x` to inspect or edit security capabilities, `v` for ports and services, `Tab` for scheduled tasks, and `s` to stop the selected project with confirmation. [Dashboard controls](docs/usage.md#dashboard-and-guest-controls)

![ProjectHub TUI showcase](docs/assets/tui-demo.gif)

## Common commands

| Goal | Command |
| --- | --- |
| Inspect a project | `phub status demo` |
| Start or stop a project | `phub start demo` or `phub stop demo` |
| Open a managed shell | `phub shell demo --workspace` |
| List saved tasks | `phub task list demo` |
| Import Compose / Dev Container | `phub init --path ./app --from-compose` or `--from-devcontainer` |
| Configure security capabilities | `phub security demo --gpu --network host` |
| Apply configuration changes | `phub apply demo` |
| Attach VS Code | `phub code demo --attach-podman` |
| Snapshot the container layer | `phub snapshot demo --tag baseline` |
| Export an archive | `phub export demo --snapshot baseline --output demo.phub.tar.zst` |

`apply` recreates the runtime while retaining the workspace, isolated home, and configured service volumes. Put persistent application data in one of those locations, and capture the writable layer before applying if it contains data or manually installed tools you need. [Data and backup behavior](docs/backup-and-transfer.md#choose-what-to-save)

## Agent integration

Run `phub mcp` or start the standalone `phub-mcp` executable over stdio. Both use the same local registry and support project lifecycle, security controls, Compose/Dev Container import, live ports, tasks, terminal sessions, apps, private GUI, and archive transfer. Use `--profile core|agent|web|gui|robotics|all` (or `--tools`) to reduce client token overhead. Configure the client under the same regular user as the CLI. [MCP installation, client configuration, and tools](MCP/README.md)

## Documentation

- [CLI and dashboard](docs/usage.md)
- [Project configuration, services, and tasks](docs/configuration.md)
- [Graphics, devices, editors, and desktop launchers](docs/integrations.md)
- [Snapshots and portable archives](docs/backup-and-transfer.md)
- [Architecture and source map](ARCHITECTURE.md)
- [Development, testing, and release workflow](docs/development.md)
- [Türkçe durum özeti](docs/current-state-audit.tr.md)

## License

ProjectHub is released under the [MIT License](LICENSE).
