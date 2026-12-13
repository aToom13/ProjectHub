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
| `capabilities` | Host device, socket, network, and IPC access. Defaults enable GPU, GUI, audio, host networking, and host IPC. Raw USB bus access defaults to off. |
| `capabilities.ports` | Optional map of host TCP ports to guest ports. Requires `network: isolated` and binds only to `127.0.0.1`. |
| `devices` | Explicit host device paths. Use stable device paths where available. |
| `env` | String-valued environment variables applied in the guest. Quote YAML values that could otherwise be interpreted as numbers or booleans. |
| `provision` | Catalog base and package list. Catalog packages install before project setup steps. |
| `setup` | Ordered shell commands for runtime setup. User commands run as the mapped guest user. The bundled Python template has its own root package installation step. |
| `services` | Map of named sidecar containers. |

Unknown fields and invalid combinations fail validation. After changing the configuration, use `phub status NAME` to inspect drift and `phub apply NAME` to recreate the runtime. Setup progress is recorded after successful steps. If first-time setup fails, `phub status` marks it incomplete and the next startup retries the failed step. If a replacement fails during apply, the previous runtime and its running sidecars are restarted. Setup commands can modify the shared workspace, home, and service data. Write those commands so they tolerate partial execution.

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
