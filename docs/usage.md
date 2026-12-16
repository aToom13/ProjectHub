# CLI and dashboard

[ProjectHub README](../README.md) · [Configuration](configuration.md)

## Setup and maintenance

The installer detects Arch/CachyOS (`pacman`), Ubuntu/Debian (`apt-get`), Fedora/RHEL (`dnf`), and openSUSE (`zypper`) on x86-64, with a generic Linux fallback, `--static` musl binaries (and automatic glibc fallback), `--skip-deps`, `--no-modify-path`, `--no-codex`, and `--mcp-profile`. Native `.deb`, `.rpm`, `.tar.gz`, and Arch `PKGBUILD` packaging templates live under [`packaging/`](../packaging).

```sh
curl -fsSL https://raw.githubusercontent.com/aToom13/ProjectHub/main/setup.sh | bash
phub
phub -v
phub --update
phub --remove
```

The installer owns the launcher at `~/.local/bin/phub` and its stable target at `~/.local/lib/projecthub/phub`. `phub --update` runs the embedded installer script directly without fetching a remote setup script and verifies the downloaded release binary's SHA-256 checksum before swapping the executable (`phub-mcp` rejects `--update` and `--remove`). To upgrade from a release that embeds an older installer, run the setup command above and choose **Install or update**. Use `phub --update --yes` to install missing dependencies without a prompt. A failed download or checksum leaves the installed program available. Remove prompts for confirmation and keeps the ProjectHub registry, workspace files, Podman state, and installed system packages. It removes the Codex MCP entry created by setup if that entry still matches the installer record. Use `phub --remove --yes` to confirm from automation. Existing desktop launchers and editor shims share the stable installed target.

The release installer follows the published release. To use code from the current checkout, run `cargo run --locked -p phub-cli -- tui` from the repository root. Check the PATH executable with `phub -v` when testing features from source. [Source build and checks](development.md)

## Registration and provisioning

Run host commands from your regular Linux account. Host commands that accept a project normally take a registered name. When omitted, ProjectHub searches upward from the current directory for `projecthub.yaml` and resolves its registered workspace.

| Command | Behavior |
| --- | --- |
| `phub create NAME [--path DIR]` | Creates a new directory, writes its configuration, registers it, and starts its runtime. The default path is `./NAME`. Use `--no-start` to defer setup. |
| `phub init [--path DIR] [--name NAME]` | Registers an existing directory. Reads existing `projecthub.yaml`, imports `--from-compose [FILE] [--service NAME]` or `--from-devcontainer [FILE]`, or provisions a new config. Use `--start` to start immediately, or `--refresh-identity` (with confirmation / `--yes`) after a verified filesystem identity change. |
| `phub security [NAME] [FLAGS]` | Inspects or updates isolation and capability settings (`--access`, `--network`, `--ipc`, `--gpu`/`--no-gpu`, `--gui`, `--virtual-gui`, `--audio`, `--usb-bus`, `--keep-groups`, `--selinux-confinement`, `--json`). |
| `phub templates` | Lists built-in and local templates with their descriptions. |
| `phub catalog [--os PROFILE]` | Lists OS profiles or the packages available for a selected profile on this host. |
| `phub images` | Lists locally available Podman image references. |
| `phub help COMMAND` | Displays the options and positional arguments for the current binary. |

New configurations default to `isolated` security (`network: isolated`, `ipc: private`, GPU/GUI/audio/USB/keep-groups/SELinux-confinement flags disabled) unless the chosen template or flags specify otherwise. Use `--access private-gui` for a private virtual screen, `--access host` to share host network/IPC/GPU/desktop/audio sockets, or toggle individual flags with `phub security`. The dashboard setup wizard provides the same controls on its **Security** page and auto-detects `compose.yaml` / `devcontainer.json` files when registering existing folders.

New configurations generated from stock OS profiles and supported built-in templates preselect Git, Nano, curl, wget, ripgrep, jq, zip, and unzip. On the wizard's Software page, press Space to toggle any package, including defaults. In the CLI, repeat `--skip-package` to omit defaults, for example `--skip-package nano --skip-package wget`. The resulting selection is recorded in `projecthub.yaml`. Existing YAML and explicitly selected OCI images follow their declared package configuration.

Use `--template NAME`, `--image REF`, or `--os PROFILE` to select the base. Repeat `--package` to request catalog packages. When registering a directory that already has YAML, edit that file to change the image, template, or provisioning. The first start can wait for image pulls, package downloads, and setup commands. ProjectHub builds a reusable local image for selected packages on stock catalog bases. A later project using the same local base image and package recipe reuses that image. A different base image ID or package recipe triggers a new build. `clean` and `delete` keep these shared images. To reclaim their space or refresh a recipe on the same base, inspect `podman images --filter label=projecthub.catalog.key` and remove the unused cache image by ID. User-supplied Raspberry Pi OS images install packages in their project runtime.

A plain shell launch starts no APT index refresh solely for future manual installs. On Debian or Ubuntu, run `phub sudo apt-get update` before installing packages manually if the guest lacks current indexes.

```sh
phub create robot --os ubuntu-24.04 --package ros-jazzy-desktop --package git --no-start
phub init --path ./existing --name existing --image docker.io/library/ubuntu:24.04
```

## Runtime commands

| Command | Behavior |
| --- | --- |
| `phub list [--json]` | Shows registered projects, runtime states, and available isolated home usage. |
| `phub status NAME` | Shows the workspace, image, container, host connections, and configuration or build-context drift. |
| `phub start NAME` | Starts the runtime, sidecars, and configured startup tasks without opening a shell. |
| `phub shell NAME` | Opens a guest shell in the current terminal. |
| `phub shell NAME --workspace` | Opens the project in a managed shell workspace, using the project's saved terminal preference. |
| `phub run NAME -- COMMAND [ARGS...]` | Runs a guest program and forwards streams and exit status. From within a registered workspace, use `phub run -- COMMAND`. |
| `phub stop NAME` | Stops the runtime and preserves its writable layer and isolated files. |
| `phub apply NAME` | Recreates the runtime from the current configuration, retaining the isolated home and service data. On success, manual system packages from the old container layer are reset. If startup fails, ProjectHub restarts the previous runtime. Relaunch any applications or shells closed by the restart. |
| `phub clean NAME [--prune-image]` | Removes the runtime, isolated home and service data, and generated desktop launchers. The workspace and registration remain. `--prune-image` removes the project's build image. |
| `phub delete NAME` | Permanently removes the workspace, runtime, and registration, including project-owned snapshot state. |
| `phub doctor` | Reports rootless Podman and host integration diagnostics. |

Use `phub task list NAME` to review configured tasks. For example, use `phub task set NAME backup --trigger daily --time 13:00 --timezone Europe/Istanbul --command ./backup.sh` to schedule a daily command. Use `phub task remove NAME backup` to remove it. Apply task changes with `phub apply NAME`.

For a startup task that fails to appear, first check `phub task list NAME` and `phub status NAME`. If status reports drift, preserve any important files from the current writable layer and apply the saved YAML. Once applied, future stop/start cycles run the task. If the runtime is current, inspect the **Tasks** view and `podman logs CONTAINER` using the container name from `phub status NAME`. [Runtime task semantics](configuration.md#runtime-tasks) · [Data persistence](backup-and-transfer.md#choose-what-to-save)

Use `--yes` on `apply`, `clean`, or `delete` when a script has already checked the target. Interactive deletion asks for the exact project name. Save anything you need before running it.

## Terminal and root settings

```sh
phub settings robot
phub settings robot --terminal kitty --shell fish
phub settings robot --set-root-password
phub shell robot --workspace --terminal integrated
```

Terminal choices are `integrated`, `foot`, and `kitty`. Guest shell choices are `auto`, `bash`, `fish`, and `sh`. An explicit `phub shell --terminal` applies to one invocation. The same saved terminal, shell, and password options are available on `create` and `init`. Supported guest package managers install a missing Bash or Fish at shell startup.

The password prompt hides input and asks for confirmation. Clear the policy with `phub settings robot --clear-root-password`. Inside the guest, use `phub sudo` for a root shell or `phub sudo COMMAND` for one command. Native guest sudo runs with container privileges. Protected root access requires a terminal, including when invoked using host `phub shell --root` or `phub run --root`.

## Dashboard and guest controls

| Key | Action |
| --- | --- |
| `n` | Open the setup wizard. The workspace path determines whether to create a folder or register it in place. |
| `i` | Open registration or edit local settings for the selected project. |
| `Enter` | Open or focus the selected project's shell. |
| `F2` | Return from a managed guest shell to the project list and keep the shell open. |
| `t` / `F3` | Open another terminal. Use `t` in the project list or `F3` in a guest tab. |
| `F4` / `F8` | In a guest tab, switch to the next project tab or close the current tab. |
| `a` | List and launch the selected project's exported applications. |
| `b` | Start the selected project without opening a shell. |
| `x` | Open the interactive security and isolation capability editor for the selected project (`Enter` saves to `projecthub.yaml`). |
| `v` | Open live runtime details. See sidecar states, listening sockets with their owning process, and published ports. `x` opens security, and `Tab` switches to the task list. |
| `q` | Detach from the dashboard. Live tabs remain open when tmux is installed. |
| `s`, `c`, `d` | Stop (with confirmation), clean, or permanently remove the selected project. |
| `r` | Refresh the project list. |
| `:` | Open the host command menu. |
| `Esc` | Close the current form or leave the dashboard. |

In the wizard, enter the workspace path, choose an image and access level, select software, then save the terminal and root settings. A folder with `projecthub.yaml` goes directly to the terminal settings and uses its saved configuration. In the image and software lists, use the arrow keys to browse and filter, **/** to search, **x** to clear a search, and **Esc** to go back. **Tab** moves from the image list to the image reference or access controls.

Open **Runtime** with **v** to see host-to-container port mappings, listening processes, and container states. **Ctrl+click** an underlined address to open it over HTTP. Published TCP ports and TCP listeners in host-network projects can be opened this way. Switch tabs with **Tab**. In **Tasks**, press **n** to add a task, **Enter** or **e** to edit, **d** to remove, or **a** to apply saved changes. In the command field, use **Enter** for a new line and **Tab** to move to the next field. You can paste a shell script directly or as a fenced shell block. **Ctrl+S** checks shell syntax and saves. Daily and hourly triggers default to UTC.

For a host-network project, look under **Listening sockets** for the application's address. **Published ports** lists mappings from isolated networks. A published mapping can exist before the guest process starts listening.

With tmux installed, integrated tabs and application launches are stored in a separate tmux server for the current ProjectHub registry. You can exit the dashboard, then open it in another terminal to resume the same tabs. Stopping a project closes its tabs and applications and stops the Podman runtime and sidecars. The project list shows the state of each configured service. Without tmux, integrated tabs work within the current dashboard process.

When an integrated terminal opens, the setup screen shows the current phase, the package manager's download or installation progress when available, and recently completed packages. Steps without a reported total show their current activity. The shell takes over after setup. A failure shows subprocess diagnostics in the terminal tab.

Register an application with `phub export-app NAME --bin PROGRAM`. For multiple applications using the same executable, give each a different `--id`. Use `--replace` to update an existing ID. Press `a` in the dashboard and select an app to launch it, or use `phub app launch NAME APP`. Check ProjectHub-managed launches with `phub app list NAME`. Use `phub app logs NAME APP` for recent terminal output and the exit code of a failed launch. Use `phub app stop NAME APP` to stop one application. GUI programs open on the configured host display or the project's private screen. [Desktop applications](integrations.md#desktop-application-launchers)

The command menu accepts the same arguments as the host CLI. For example, type `status robot`, `devices scan`, or `snapshot robot --tag before` and press Enter. Use `Tab` to complete a command, `Insert` to enter the selected project name, and `F1` for command help. Output and confirmation prompts run in a terminal inside the dashboard. After the command exits, press Enter or F2 to return. The menu passes quoted arguments directly to `phub`; shell expansion, pipes, and redirection require a shell.

Inside a managed guest shell, `phub tui` or `phub list` returns to the dashboard. `phub switch NAME` focuses an open shell or opens one for the project. `phub close` closes the current shell and `phub stop` requests a confirmed runtime stop. Bash and Fish complete guest commands and project names captured at shell launch. Use `Shift+PageUp` and `Shift+PageDown` for integrated terminal scrollback.

## Local MCP integration

`phub mcp` serves ProjectHub tools over standard input and output. Setup registers it when Codex is on `PATH` and the name `projecthub` is available. Open a new Codex session to load it. For a source build or a manual registration, configure the MCP client using the same user and ProjectHub data directory as the CLI. With Codex, replace the executable path and run:

```sh
codex mcp add projecthub -- /absolute/path/to/phub mcp
```

The [standalone MCP guide](../MCP/README.md) covers the separate `phub-mcp` installation, client configuration, and complete tool list. Both servers read the same ProjectHub registry and can manage project configuration, runtime ports, scheduled tasks, persistent shell tabs, exported applications, private GUI sessions, devices, and portable archives.

For noninteractive commands, see [MCP processes and terminal tabs](../MCP/README.md#processes-and-terminal-tabs). For agent interaction with a project window, enable the [private graphical session](integrations.md#private-graphical-sessions).
