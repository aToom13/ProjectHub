# CLI and dashboard

[ProjectHub README](../README.md) · [Configuration](configuration.md)

## Setup and maintenance

The installer supports Arch Linux and CachyOS on x86-64. On other Linux distributions, use the source build after setting up rootless Podman with crun and the documented host dependencies.

```sh
curl -fsSL https://raw.githubusercontent.com/aToom13/ProjectHub/main/setup.sh | bash
phub
phub -v
phub --update
phub --remove
```

The installer owns the launcher at `~/.local/bin/phub` and its stable target at `~/.local/lib/projecthub/phub`. Update uses the installer published with the latest release and verifies the binary before swapping the executable. To upgrade from a release that embeds the old installer, run the setup command above and choose **Install or update**. Use `phub --update --yes` to install missing dependencies without a prompt. A failed download or checksum leaves the installed program available. Remove prompts for confirmation and keeps the ProjectHub registry, workspace files, Podman state, and installed system packages. It removes the Codex MCP entry created by setup if that entry still matches the installer record. Use `phub --remove --yes` to confirm from automation. Existing desktop launchers and editor shims share the stable installed target.

## Registration and provisioning

Run host commands from your regular Linux account. Host commands that accept a project normally take a registered name. When omitted, ProjectHub searches upward from the current directory for `projecthub.yaml` and resolves its registered workspace.

| Command | Behavior |
| --- | --- |
| `phub create NAME [--path DIR]` | Creates a new directory, writes its configuration, registers it, and starts its runtime. The default path is `./NAME`. Use `--no-start` to defer setup. |
| `phub init [--path DIR] [--name NAME]` | Registers an existing directory. It reads existing YAML when present. Use `--start` to start immediately. |
| `phub templates` | Lists built-in and local templates with their descriptions. |
| `phub catalog [--os PROFILE]` | Lists OS profiles or the packages available for a selected profile on this host. |
| `phub images` | Lists locally available Podman image references. |
| `phub help COMMAND` | Displays the options and positional arguments for the current binary. |

For a new configuration, select `--access isolated` to disable host network and desktop sharing or `--access private-gui` to enable a private screen. The default comes from the selected template. Stock defaults share the host network, IPC, GPU, display, and audio. The dashboard creation wizard has the same choices.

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
| `phub shell NAME` | Opens a guest shell in the current terminal. |
| `phub shell NAME --workspace` | Opens the project in a managed shell workspace, using the project's saved terminal preference. |
| `phub run NAME -- COMMAND [ARGS...]` | Runs a guest program and forwards streams and exit status. From within a registered workspace, use `phub run -- COMMAND`. |
| `phub stop NAME` | Stops the runtime and preserves its writable layer and isolated files. |
| `phub apply NAME` | Recreates the runtime from the current configuration, retaining the isolated home and service data. On success, manual system packages from the old container layer are reset. If startup fails, ProjectHub restarts the previous runtime. Relaunch any applications or shells closed by the restart. |
| `phub clean NAME [--prune-image]` | Removes the runtime, isolated home and service data, and generated desktop launchers. The workspace and registration remain. `--prune-image` removes the project's build image. |
| `phub delete NAME` | Permanently removes the workspace, runtime, and registration, including project-owned snapshot state. |
| `phub doctor` | Reports rootless Podman and host integration diagnostics. |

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
| `n` | Open the creation wizard and choose a base, host access, eligible packages, and local settings. |
| `i` | Open registration or edit local settings for the selected project. |
| `Enter` | Open or focus the selected project's shell. |
| `F2` | Return from a managed guest shell to the project list and keep the shell open. |
| `t` / `F3` | Open another terminal. Use `t` in the project list or `F3` in a guest tab. |
| `F4` / `F8` | In a guest tab, switch to the next project tab or close the current tab. |
| `a` | List and launch the selected project's exported applications. |
| `q` | Detach from the dashboard. Live tabs remain open when tmux is installed. |
| `s`, `c`, `d` | Stop, clean, or permanently remove the selected project. |
| `r` | Refresh the project list. |
| `:` | Open the host command menu. |
| `Esc` | Close the current form or leave the dashboard. |

With tmux installed, integrated tabs and application launches are stored in a separate tmux server for the current ProjectHub registry. You can exit the dashboard, then open it in another terminal to resume the same tabs. Stopping a project closes its tabs and applications and stops the Podman runtime and sidecars. The project list shows the state of each configured service. Without tmux, integrated tabs work within the current dashboard process.

Register an application with `phub export-app NAME --bin PROGRAM`. For multiple applications using the same executable, give each a different `--id`. Use `--replace` to update an existing ID. Press `a` in the dashboard and select an app to launch it, or use `phub app launch NAME APP`. Check ProjectHub-managed launches with `phub app list NAME`. Use `phub app logs NAME APP` for recent terminal output and the exit code of a failed launch. Use `phub app stop NAME APP` to stop one application. GUI programs run in the current graphical login session.

The command menu accepts the same arguments as the host CLI. For example, type `status robot`, `devices scan`, or `snapshot robot --tag before` and press Enter. Use `Tab` to complete a command, `Insert` to enter the selected project name, and `F1` for command help. Output and confirmation prompts run in a terminal inside the dashboard. After the command exits, press Enter or F2 to return. The menu passes quoted arguments directly to `phub`; shell expansion, pipes, and redirection require a shell.

Inside a managed guest shell, `phub tui` or `phub list` returns to the dashboard. `phub switch NAME` focuses an open shell or opens one for the project. `phub close` closes the current shell and `phub stop` requests a confirmed runtime stop. Bash and Fish complete guest commands and project names captured at shell launch. Use `Shift+PageUp` and `Shift+PageDown` for integrated terminal scrollback.

## Local MCP integration

`phub mcp` serves ProjectHub tools over standard input and output. Setup registers it when Codex is on `PATH` and the name `projecthub` is available. Open a new Codex session to load it. For a source build or a manual registration, configure the MCP client using the same user and ProjectHub data directory as the CLI. With Codex, replace the executable path and run:

```sh
codex mcp add projecthub -- /absolute/path/to/phub mcp
```

| Tool | Purpose |
| --- | --- |
| `list_projects` | Discover registered projects and their runtime and sidecar states. |
| `project_status` | Read a project's workspace path, container state, connections, and configuration drift. |
| `doctor` | Get host checks for rootless Podman, permissions, graphics, and audio. |
| `create_project`, `register_project` | Create or register a local workspace given its absolute path. |
| `start_project`, `stop_project` | Start or stop a project and its sidecars. |
| `apply_project`, `delete_project` | Apply a changed configuration or permanently remove a workspace. Both require the exact project name in `confirm`. |
| `snapshot_project`, `export_project`, `import_project` | Save the container layer or transfer a portable archive. Archive paths must be absolute. |
| `run_command` | Run a literal argument array in an explicit project as the regular guest user. Returns stdout, stderr, exit status, and truncation flags. |
| `gui_start`, `gui_stop` | Start or close an opted-in project's private graphical session. |
| `gui_list_windows`, `gui_screenshot` | List the project's Wayland and X11 windows or return its screen as a PNG image. |
| `gui_click`, `gui_type` | Left-click an `(x, y)` screenshot pixel or type text into the focused project window. |

For example, call `run_command` with `{"project":"robot","argv":["python3","-m","unittest"],"timeout_seconds":120}`. Use a trusted project and client. The tool can start a stopped project and therefore may run its configured setup on first use. Command output retains at most 64 KiB per stream. The timeout defaults to 180 seconds and can be set from 1 to 600. Guest images need `timeout` and `setsid`, available on the standard supported Linux bases. The host deadline includes environment preparation. Allow extra time for image pulls and setup on a cold start.

Set up a [private graphical session](integrations.md#private-graphical-sessions) before using the GUI tools. `gui_click` takes zero-based coordinates from the full `gui_screenshot` image. `gui_type` accepts up to 4,096 bytes of text without control characters. Each GUI tool takes an explicit registered project name.
