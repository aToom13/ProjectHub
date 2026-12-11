# Development and testing

[ProjectHub README](../README.md) · [Architecture](../ARCHITECTURE.md)

## Build and CI

Use Linux and Rust 1.100 or newer. The workspace lockfile pins dependency resolution. From the repository root:

```sh
cargo fmt --all --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo build --release --workspace --locked
cargo doc --workspace --no-deps --locked
```

The GitHub Actions workflow checks formatting, builds, lints, and runs tests on pull requests and pushes to `main`. The normal tests exercise the parser, UI rendering, configuration, registry, Podman argument generation, and recovery paths. Core tests use an injectable `CommandRunner` for subprocess behavior. Real desktop, GPU, and hardware integration depend on the local host.

## Where to make changes

- Add host arguments and output formatting in the CLI. The dashboard command menu reads the same Clap command definitions.
- Keep lifecycle and state changes in `projecthub-core`. Place runtime argument construction in `podman_spec.rs` and process handling in `runner.rs`.
- Update the appropriate guide when changing an option, YAML field, default, or destructive operation.
- Prefer regression tests that cover observable behavior, including re-opening previously registered workspaces and retry after failure.

## Rootless Podman smoke test

Use a disposable workspace and a separate registry so the test can run beside real projects. Run the commands from the repository root with a cached or accessible Alpine OCI image.

```sh
cargo build --locked -p phub-cli
PHUB="$(pwd)/target/debug/phub"
scratch="$(mktemp -d)"
export PROJECTHUB_DATA_DIR="$scratch/state"

"$PHUB" doctor
"$PHUB" create smoke --path "$scratch/workspace" --image docker.io/library/alpine:latest --no-start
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

After the smoke test, remove the disposable directory and clear `PROJECTHUB_DATA_DIR` from your shell. The Podman base image remains in the regular user's image cache.

For terminal verification, launch `phub tui` in a PTY with a disposable registry. Use the registration wizard, open a shell, press F2 to return, and verify that reopening the shell retains session state. Run `status NAME` through the command menu, and confirm the output and exit status are visible. Exit the dashboard and confirm normal keyboard echo and terminal mode are restored.
