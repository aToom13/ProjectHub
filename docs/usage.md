# CLI and dashboard

[ProjectHub README](../README.md) · [Configuration](configuration.md)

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

Use `--template NAME`, `--image REF`, or `--os PROFILE` to select the base. Repeat `--package` to request catalog packages. When registering a directory that already has YAML, edit that file to change the image, template, or provisioning.

```sh
phub create robot --os ubuntu-24.04 --package ros-jazzy-desktop --package git --no-start
phub init --path ./existing --name existing --image docker.io/library/ubuntu:24.04
```

## Runtime commands

| Command | Behavior |
| --- | --- |
| `phub list [--json]` | Shows registered projects, runtime states, and available isolated home usage. |
| `phub status NAME` | Shows the workspace, image, container, host connections, and configuration drift. |
| `phub shell NAME` | Opens a guest shell in the current terminal. |
| `phub shell NAME --workspace` | Opens the project in a managed shell workspace, using the project's saved terminal preference. |
| `phub run NAME -- COMMAND [ARGS...]` | Runs a guest program and forwards streams and exit status. From within a registered workspace, use `phub run -- COMMAND`. |
| `phub stop NAME` | Stops the runtime and preserves its writable layer and isolated files. |
| `phub apply NAME` | Recreates the runtime from the current configuration, retaining the isolated home and service data. Manual system packages in the old container layer are lost. |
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
| `n` | Open the creation wizard and choose a base, eligible packages, and local settings. |
| `i` | Open registration or edit local settings for the selected project. |
| `Enter` | Open or focus the selected project's shell. |
| `F2` | Return from a managed guest shell to the project list and keep the shell open. |
| `s`, `c`, `d` | Stop, clean, or permanently remove the selected project. |
| `r` | Refresh the project list. |
| `:` | Open the host command menu. |
| `Esc` | Close the current form or leave the dashboard. |

The command menu accepts the same arguments as the host CLI. For example, type `status robot`, `devices scan`, or `snapshot robot --tag before` and press Enter. Use `Tab` to complete a command, `Insert` to enter the selected project name, and `F1` for command help. Output and confirmation prompts run in a terminal inside the dashboard. After the command exits, press Enter or F2 to return. The menu passes quoted arguments directly to `phub`; shell expansion, pipes, and redirection require a shell.

Inside a managed guest shell, `phub tui` or `phub list` returns to the dashboard. `phub switch NAME` focuses an open shell or selects the project for opening. `phub close` closes the current shell and `phub stop` requests a confirmed runtime stop. Bash and Fish complete guest commands and project names captured at shell launch. Use `Shift+PageUp` and `Shift+PageDown` for integrated terminal scrollback.
