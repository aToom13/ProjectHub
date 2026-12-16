# Host integration

[ProjectHub README](../README.md) · [Configuration](configuration.md)

## Graphics, displays, and audio

ProjectHub probes the host before building the runtime specification. Enabled capabilities expose available endpoints to the container. Start with `phub doctor` and compare its results with `phub status NAME`.

| Integration | Host and guest requirements |
| --- | --- |
| Intel or AMD GPU | The host user needs access to the relevant `/dev/dri` nodes. The guest image needs the Mesa or Vulkan userspace libraries the application expects. |
| NVIDIA | The host needs the driver and an NVIDIA Container Device Interface configuration. ProjectHub requests `nvidia.com/gpu=all` when the CDI specification is detected. |
| Wayland | The current session's available Wayland socket is forwarded. The guest application needs Wayland support and its toolkit libraries. |
| X11 and XWayland | ProjectHub forwards the X11 socket directory and `DISPLAY`. Where available, it copies the selected display's local Xauthority credential into isolated state and mounts it read-only. |
| PipeWire and PulseAudio | ProjectHub forwards available local PipeWire and PulseAudio-compatible sockets. The image still needs the application and its audio client libraries. |

Host networking makes container listeners reachable through the host network stack. With host IPC, the guest shares the host IPC namespace. Projects that need fewer host connections can choose `network: isolated`, `ipc: private`, and disable unused graphics or audio capabilities. Create a new runtime with `phub apply NAME` after changing these settings.

For an NVIDIA hardware check, confirm the host driver with `nvidia-smi` and list CDI devices with `nvidia-ctk cdi list`. Run `phub doctor`, apply the project, then run `phub run NAME -- nvidia-smi` in a compatible CUDA image. Run the project's CUDA workload to verify compute access as well as enumeration.

### Private graphical sessions

Enable a private screen when an agent needs to operate a project's GUI while you work on your own desktop. ProjectHub starts Sway and XWayland inside the Linux project container. The host display sockets and Xauthority stay outside that container. The agent sends input directly to the project's Wayland compositor. The optional GTK preview works on host Wayland and X11 and receives the screen over a project-owned Unix socket.

For a new project, choose **Private GUI and isolated network** in the dashboard or pass `phub create NAME --access private-gui`. For an existing project, run `phub gui enable NAME` from the CLI or the dashboard command menu. It saves the following settings and preserves other YAML fields.

```yaml
capabilities:
  virtual_gui: true
  network: isolated
  ipc: private
```

On first GUI start, ProjectHub installs missing guest desktop tools on Debian, Ubuntu, Arch, and Alpine when the required repositories are enabled. Custom images can supply `sway`, `swaymsg`, `Xwayland`, `wayvnc`, `grim`, `wtype`, and `flock`. Allow time for a cold install and set the MCP client tool timeout accordingly. [MCP client setup](../MCP/README.md#client-configuration)

Apply the configuration, start the session, then launch a previously exported application:

```sh
phub apply robot
phub gui start robot
phub app launch robot rviz2
phub gui view robot
```

ProjectHub setup installs PyGObject and GTK-VNC on the host for the read-only preview. Source-build users can install them separately. WayVNC starts when the preview opens. If it disconnects while the project screen is running, the preview retries once. Applications and MCP control keep running during the reconnect. From another terminal, use `phub gui windows robot`, `phub gui focus-window robot WINDOW_ID`, `phub gui press-key robot Return`, or `phub gui screenshot robot screen.png`. `phub gui stop robot` closes the private screen and its windows. `phub stop robot` also stops the project container and its services. Start the private screen before launching exported applications or running GUI programs via `phub run`.

MCP clients can list window IDs, focus a window, request a PNG, click within the screenshot, type UTF-8 text, and press keys with modifiers. `gui_view` requests an optional host preview. [Private GUI operations](../MCP/README.md#private-gui)

## Serial, camera, HID, and USB devices

```sh
phub devices scan
phub devices attach robot /dev/ttyACM0
phub apply robot
phub devices detach robot /dev/ttyACM0
phub apply robot
```

The scanner reports supported devices and current host read/write access. The Podman runtime preserves supplementary groups through `crun`, so the host account and device rules determine access. Prefer a stable `/dev/serial/by-id/...` path when available. ProjectHub maps a symbolic device alias to the same path in the guest. Run `phub apply NAME` to refresh device mappings in an existing environment. Attaching validates the device and edits YAML, preserving the previous configuration as a backup when it changes. Detaching can remove entries for disconnected devices. Missing configured devices can block launch. For applications that enumerate the USB bus through libusb, enable `capabilities.usb_bus` to forward `/dev/bus/usb`.

## Editors and language servers

```sh
phub code robot --editor code --terminal-profile
phub lsp-shim robot --bin clangd --map-uris
```

The editor runs on the host against the host workspace. Available editor values are `code`, `cursor`, `zed`, and `nvim`. Code and Cursor support the optional workspace terminal profile. ProjectHub merges the profile into `.vscode/settings.json`, preserves the existing default profile, and backs up settings before a change.

The LSP shim is an executable host wrapper for a program already available in the guest. Use the emitted path as the editor's language server command. Use `--map-uris` for a stdio LSP server when the editor and guest use different workspace paths. ProjectHub maps standard file URIs under the workspace in both directions. Files outside the workspace use their original URIs. The wrapper forwards arguments and streams and is removed when the isolated environment is cleaned.

### Attach VS Code to the project container

Install Microsoft Visual Studio Code and the Dev Containers extension. The extension uses the Docker CLI by default. If you configure a different compatible CLI in the extension, it must be able to access rootless Podman. Then run:

```sh
phub code robot --attach-podman
```

ProjectHub starts the project, opens its configured guest workspace path, and starts the rootless `podman.socket` user unit if needed. The connection uses the current user's local Podman socket. This gives Dev Containers access to that user's Podman resources. Use this mode with a trusted editor and extension. ProjectHub leaves the socket running so the editor can reconnect.

The first attach can take time while VS Code downloads and installs its guest server. VS Code uses the container's development tools and extensions in this mode. Install tools such as `clangd` in the project image or setup and install the relevant VS Code extensions in the attached container. The Dev Containers server has its own guest OS requirements. The host-editor profile remains available for images that cannot run the server.

## Desktop application launchers

```sh
phub export-app robot --bin rviz2 --label 'RViz 2'
phub exported-apps robot
phub app launch robot rviz2
phub app list robot
phub app logs robot rviz2
phub app stop robot rviz2
phub unexport-app robot rviz2
```

The executable runs in the guest when opened from the host application menu. Pass application arguments after `--`. Use either `--icon PATH` for a host file or `--container-icon PATH` for an absolute guest path. ProjectHub tracks the entries and icons for later removal. `phub app` manages tmux-backed background launches. A GUI app uses the configured host display or the project's running private screen. Desktop launch depends on the guest toolkit and its graphics libraries. [MCP application tools](../MCP/README.md#operations)
