# Development and testing

[ProjectHub README](../README.md) · [Architecture](../ARCHITECTURE.md)

## Prerequisites

Use Linux and Rust 1.100 or later. A live environment needs a regular user account with working rootless Podman, `crun`, and the user namespace helpers for your distribution. Use GNU tar for portable archives. Install tmux 3.3 or later for persistent terminals and application sessions. Guest setup may need network access to image or package registries. Host graphics, GUI preview, editor, and hardware dependencies are listed separately. [Installer requirements](../setup.sh#L181) · [Host integration](integrations.md)

## Build and CI

From the repository root, use the lockfile for builds, checks, and tests.

```sh
cargo fmt --all --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo build --release --locked -p phub-cli -p phub-mcp
cargo doc --workspace --no-deps --locked
```

Run the UI directly from the checkout with `cargo run --locked -p phub-cli -- tui`. Use separate stdio tests to check the bundled and standalone MCP entry points.

```sh
cargo test --locked -p phub-cli --test mcp_stdio
cargo test --locked -p phub-mcp --test stdio
cargo build --locked -p phub-cli
bash tests/setup-mcp.sh target/debug/phub
```

GitHub Actions runs formatting, type-checking, Clippy, and Rust tests on pull requests and pushes to `main`. Core tests can mock command execution with `CommandRunner`. Live desktop, GPU, device, and networking behavior requires host-level testing. [CI workflow](../.github/workflows/ci.yml) · [Verification inventory](../ARCHITECTURE.md#commands-and-verification)

## Where to make changes

- Define CLI options and human output in `crates/phub-cli/src/lib.rs`. The dashboard command menu reads the same Clap metadata. [CLI](../crates/phub-cli/src/lib.rs)
- Keep lifecycle state changes in the core. The CLI, TUI, and MCP can then share the behavior. [Engine](../crates/projecthub-core/src/lifecycle.rs) · [MCP tools](../crates/phub-cli/src/mcp.rs)
- Put Podman argument construction in `podman_spec.rs` and process wiring in `runner.rs`. Preserve compatibility when changing YAML, runtime state, or archive schemas. [Podman specification](../crates/projecthub-core/src/podman_spec.rs) · [Runner](../crates/projecthub-core/src/runner.rs)
- Run the focused test, then the workspace checks. Update the relevant guide for interface, default, or data-retention changes. [Source map](../ARCHITECTURE.md#source-layout)

## Rootless Podman smoke test

Run this in a fresh shell from the repository root. The temporary registry isolates the fixture from your regular ProjectHub projects. A cached or downloadable Alpine image is sufficient.

```sh
cargo build --locked -p phub-cli
PHUB="$(pwd)/target/debug/phub"
scratch="$(mktemp -d)"
export PROJECTHUB_DATA_DIR="$scratch/state"

"$PHUB" doctor
"$PHUB" create smoke --path "$scratch/workspace" --image docker.io/library/alpine:latest --access isolated --no-start
"$PHUB" status smoke
"$PHUB" run smoke -- printf '%s\n' 'guest command passed'
"$PHUB" snapshot smoke --tag smoke-check
"$PHUB" export smoke --snapshot smoke-check --output "$scratch/smoke.phub.tar.zst"
"$PHUB" stop smoke
"$PHUB" delete smoke --yes
"$PHUB" import "$scratch/smoke.phub.tar.zst" --path "$scratch/restored"
"$PHUB" run smoke -- printf '%s\n' 'restored command passed'
"$PHUB" delete smoke --yes
```

Remove the disposable directory after the test and clear `PROJECTHUB_DATA_DIR` from your shell. Podman retains its shared base image cache. [Archive behavior](backup-and-transfer.md)

For a terminal smoke test, launch `phub tui` in a PTY with a disposable registry. Use the wizard, open two guest tabs, press `F2`, and verify that reopening the project retains the shells when tmux is available. Press `v` to inspect runtime details, switch to **Tasks**, and save a startup command. Apply, stop, and start the project, then check that the task ran. Exit the dashboard and verify normal keyboard echo and terminal mode. [Dashboard keys](usage.md#dashboard-and-guest-controls)

For private GUI verification, use a disposable project with a launchable graphical application. List windows, request a screenshot, focus a window, send text and a keypress, then stop the GUI. Check the intended window receives the input. [Private screen setup](integrations.md#private-graphical-sessions) · [MCP GUI tools](../MCP/README.md#private-gui)

## Release workflow

1. Verify the public file list and review pending changes for generated files, local configuration, secrets, project data, and archives.
2. Run the build and verification commands above against the changes intended for the release.
3. Use a `v*` tag that matches the workspace version. The release workflow verifies the version of both binaries against the tag.
4. Check the completed GitHub release includes `phub-linux-x86_64`, `phub-mcp-linux-x86_64`, both SHA-256 files, `setup.sh`, and `setup-mcp.sh`. The two setup scripts can be tested in separate temporary user directories.

The repository workflow defines the automation. Required checks, branch protection, and publishing permissions are GitHub settings to verify when preparing the remote. [Release workflow](../.github/workflows/release.yml)
