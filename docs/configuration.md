# Project configuration

[ProjectHub README](../README.md) · [CLI and dashboard](usage.md)

## Configuration file

ProjectHub reads `projecthub.yaml` from the workspace root. Commit it with the source tree to reproduce the declared environment. Terminal choices and the root password policy are stored locally in ProjectHub's data directory.

```yaml
version: 1
name: demo
image: docker.io/library/ubuntu:24.04
workspace:
  container_path: /workspace
capabilities:
  gpu: false
  gui: false
  audio: false
  usb_bus: false
  network: isolated
  ipc: private
env:
  APP_MODE: "development"
provision:
  base: ubuntu-24.04
  packages:
    - python-3.12
    - git
setup:
  - python3 -m venv "$HOME/.venv"
```

| Field | Meaning |
| --- | --- |
| `version` | Required schema version. The current value is `1`. |
| `name` | Required project identifier. Use 1–48 lowercase ASCII letters, digits, hyphens, or underscores. Start with a letter or digit. |
| `image` or `build` | Exactly one OCI image reference or workspace Containerfile definition. |
| `template` | Optional template metadata. Use `phub templates` to discover available templates for creating projects. |
| `workspace.container_path` | Absolute normalized mount point, default `/workspace`. System paths such as `/etc`, `/home`, and `/opt/ros` are reserved. |
| `capabilities` | Host device, socket, network, IPC, group, and SELinux confinement settings. Defaults to `isolated` (`network: isolated`, `ipc: private`, `gpu/gui/virtual_gui/audio/usb_bus/keep_groups/selinux_confinement: false`). Edit via `phub security`, the TUI `[x] Security` modal, or YAML directly. |
| `capabilities.ports` | Optional map of host TCP ports to guest ports. Requires `network: isolated` and binds only to `127.0.0.1`. |
| `capabilities.virtual_gui` | Starts an isolated graphical session when requested. Requires `network: isolated` and cannot be enabled alongside `capabilities.gui`. |
| `capabilities.keep_groups` | Passes `--group-add=keep-groups` when true (also implied when `gpu`, `usb_bus`, or `devices` are configured). |
| `capabilities.selinux_confinement` | When `false` (default), passes `--security-opt label=disable` for rootless host bind mounts; set `true` to retain SELinux container confinement labels. |
| `devices` | Explicit host device paths. Use stable device paths where available. |
| `env` | String-valued environment variables applied in the guest. Quote YAML values that could otherwise be interpreted as numbers or booleans. ProjectHub reserves `HOME`, `USER`, and `PHUB_PROJECT`. |
| `provision` | Catalog base and package list. Catalog packages install before project setup steps. |
| `setup` | Ordered shell commands for runtime setup. User commands run as the mapped guest user. The bundled Python template has its own root package installation step. |
| `tasks` | Named shell commands triggered by container startup, an interval, a wall-clock schedule, or graceful shutdown. |
| `services` | Map of named sidecar containers. |

Unknown fields and invalid combinations fail validation. After changing the configuration, use `phub status NAME` to inspect drift and `phub apply NAME` to recreate the runtime. Setup progress is recorded after successful steps. If first-time setup fails, `phub status` marks it incomplete and the next startup retries the failed step. If a replacement fails during apply, the previous runtime and its running sidecars are restarted. Setup commands can modify the shared workspace, home, and service data. Write those commands so they tolerate partial execution.

Main containers use ProjectHub's shell entry point. For an application image, define a `start` task with the appropriate executable and working directory. For sidecars, use the image entry point or set `entrypoint` and `command` explicitly. [Main container specification](../crates/projecthub-core/src/podman_spec.rs#L197)

## Templates and software catalog

Templates provide defaults for common environments. User templates live under `$XDG_CONFIG_HOME/projecthub/templates`, with `~/.config` as the default configuration directory. List them with `phub templates`. An explicit image supplied alongside a template bypasses the template's image-specific setup commands.

The software catalog covers Ubuntu, Debian, Alpine, Arch Linux, and a custom Raspberry Pi OS profile. The Raspberry Pi OS profile requires an ARM-compatible OCI image and host. Package availability varies by OS and architecture. Check `phub catalog --os PROFILE` for identifiers such as `python-3.12`, `node-22`, and `ros-jazzy-desktop`. Provisioning can use distribution repositories and, for selected versions, verified upstream artifacts. ROS 1 Noetic templates use end-of-life upstream releases. New Node projects use the slim Node 22 image. Choose a catalog project with build tools or a custom image if an application needs native compilers.

## Containerfile builds

Replace `image` and catalog `provision` with a build block when the project owns its base image.

```yaml
version: 1
name: image-demo
build:
  context: .
  containerfile: Containerfile
  args:
    BASE_IMAGE: docker.io/library/ubuntu:24.04
```

```dockerfile
ARG BASE_IMAGE=docker.io/library/ubuntu:24.04
FROM ${BASE_IMAGE}
RUN apt-get update && apt-get install -y --no-install-recommends git \
    && rm -rf /var/lib/apt/lists/*
```

Specify workspace-relative build paths. ProjectHub checks the Containerfile, build arguments, and local context when reporting drift. The scan covers included paths, file contents, permissions, and symbolic link targets. It uses `.containerignore` when present and falls back to `.dockerignore`, including ordered `!` rules. ProjectHub adds its recovery-file exclusions to the rules passed to Podman. Use a dedicated build context to keep generated files out of the scan and image.

Run `phub apply NAME` to rebuild and record the current fingerprint. It prepares the image before removing the current runtime and keeps the isolated home and configured service volumes. Existing builds with the previous fingerprint will keep reporting drift until reapplied. Archives created with the previous fingerprint can still be restored. Ordinary shell commands can report drift while using the existing runtime. Keep build credentials out of YAML and build arguments.

## Services

A project with services uses a Podman pod. The main container and its sidecars share networking. Service images provide their own entrypoints. Configure applications with the corresponding service's port and take port conflicts into account, especially in host network mode.

```yaml
services:
  cache:
    image: docker.io/library/redis:7-alpine
    data_volume: true
    data_path: /data
```

To reach a web app from the host while using an isolated network, publish a port explicitly. The target application should listen on `0.0.0.0` inside the guest.

```yaml
capabilities:
  network: isolated
  ports:
    8080: 3000
```

Open `http://127.0.0.1:8080` on the host. In projects with sidecars, published ports belong to the shared Podman pod.

Persistent services may set `data_path` when their image exposes no single unambiguous data volume. Service data remains across `apply` and is included in portable exports. `clean` and `delete` discard this data.

Each service can set a `command` list to override the image's default arguments. Set an `entrypoint` list to replace its executable and initial arguments as well. Both lists are passed directly to Podman. Use `["/bin/sh", "-c", "…"]` when a shell is needed.

## Runtime tasks

Task names use the same syntax as project names. Tasks run inside the main container as the regular project user, from its workspace directory. The command accepts POSIX shell syntax. The first start waits for provisioning and `setup` before beginning tasks. Tasks run inside the container when the dashboard is closed.

```yaml
tasks:
  router:
    trigger: start
    command: cd /app && HOSTNAME=127.0.0.1 PORT=20129 exec node custom-server.js
  refresh:
    trigger: every
    interval: 15m
    command: ./refresh.sh
  daily-backup:
    trigger: daily
    at: "13:00"
    timezone: Europe/Istanbul
    command: ./backup.sh
  hourly-report:
    trigger: hourly
    minute: 0
    timezone: Europe/Istanbul
    command: ./report.sh
  flush:
    trigger: stop
    timeout_seconds: 15
    command: ./flush.sh
```

| Trigger | Options and timing |
| --- | --- |
| `start` | Launches once per container start, including long-running programs. |
| `every` | `interval` in seconds, minutes, or hours with an `s`, `m`, or `h` suffix, up to seven days. Uses a fixed cadence from activation and skips overlapping runs. |
| `daily` | `at` in 24-hour `HH:MM` format and an optional IANA `timezone`. |
| `hourly` | `minute` from 0 to 59, default 0, and an optional IANA `timezone`. |
| `stop` | `timeout_seconds` from 1 to 300, default 15. Hooks run in task-name order during graceful shutdown. |

Clock tasks default to UTC and use the host's zoneinfo data. Each task definition records its last executed clock slot in the isolated home and reuses that marker across restarts. Tasks only run while the container is active. Shutdown hooks require `timeout` in the guest and run while startup processes are still available. The total shutdown budget, including supervisor overhead, is limited to ten minutes. A forced kill bypasses hooks. Task output is available in Podman container logs. [Task validation](../crates/projecthub-core/src/tasks.rs#L207) · [Guest supervisor](../crates/projecthub-core/src/task-supervisor.sh)

Use a YAML block scalar for multi-line shell commands. In an existing runtime, changes remain pending until you run `phub apply NAME` or press **a** in the dashboard's **Tasks** tab. A normal stop and start reuses the applied container. Store main application data in the isolated home or workspace when it must survive replacement. [Persistence and backups](backup-and-transfer.md#choose-what-to-save)

```yaml
tasks:
  web:
    trigger: start
    command: |
      mkdir -p "$HOME/.local/share/demo"
      exec python3 -m http.server 3000 --bind 0.0.0.0
```
