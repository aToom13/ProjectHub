# ProjectHub

ProjectHub (`phub`) runs Linux development environments in rootless Podman. Each project keeps its source files in a normal host directory and gets a separate container home for tools, caches, and configuration. Use the command line for automation or the terminal dashboard to manage several projects and their interactive shells.

ProjectHub supports local OCI images, Containerfile builds, application provisioning, service containers, desktop and device integration, and portable project archives.

## Requirements

- Linux and a regular user account with working rootless Podman.
- The `crun` OCI runtime for supplementary host group access.
- Rust 1.100 or later to build from source.
- Foot or Kitty for their respective terminal options. The integrated terminal uses the current terminal.
- `curl` and `tar` on the host for automatic Fastfetch installation on supported glibc images.

## Install and start

```sh
git clone https://github.com/aToom13/ProjectHub.git
cd ProjectHub
cargo install --locked --path crates/phub-cli
phub doctor
```

Ensure Cargo's binary directory is on your `PATH`, typically `~/.cargo/bin`.

```sh
phub catalog --os ubuntu-24.04
phub create demo --os ubuntu-24.04 --package python-3.12 --package git --no-start
phub shell demo
```

The first shell starts the container and installs the selected software. It reports progress while preparing the image, account, and tools. Run `exit` to close the shell. Use `phub stop demo` to stop the container.

You can also register an existing directory with `phub init --path ./my-project` or open the dashboard with `phub tui`. In the dashboard, press `n` to create a project, `Enter` to open its shell, or `:` to open the command menu.

## Common workflows

| Task | Command |
| --- | --- |
| Inspect a project | `phub status demo` |
| List projects for a script | `phub list --json` |
| Run a project command | `phub run demo -- python3 --version` |
| Choose a shell and terminal | `phub settings demo --shell fish --terminal foot` |
| Open managed sessions from the CLI | `phub shell demo --workspace` |
| Apply changes to the project configuration | `phub apply demo` |
| Save an installed environment | `phub snapshot demo --tag baseline` |
| Create a portable archive | `phub export demo --snapshot baseline --output demo.phub.tar.zst` |

`phub clean demo` removes the runtime and isolated environment while keeping the workspace and registration. `phub delete demo` also deletes the workspace and removes the registration. Review the path in the confirmation prompt before deleting.

## Documentation

| Guide | Contents |
| --- | --- |
| [CLI and dashboard](docs/usage.md) | Command reference, registration, shell controls, and automation |
| [Project configuration](docs/configuration.md) | YAML schema, templates, packages, Containerfiles, and services |
| [Host integration](docs/integrations.md) | GPU, display, audio, USB, editors, LSP, and application launchers |
| [Snapshots and transfer](docs/backup-and-transfer.md) | Snapshot semantics, export, import, and recovery |
| [Architecture](ARCHITECTURE.md) | Module map, runtime flows, concurrency, and trust boundaries |
| [Development and testing](docs/development.md) | Build checks, smoke tests, and module ownership |

## Build from the working tree

```sh
cargo run --locked -p phub-cli -- tui
cargo test --locked --workspace --all-targets
```
