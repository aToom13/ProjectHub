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

## Serial, camera, HID, and USB devices

```sh
phub devices scan
phub devices attach robot /dev/ttyACM0
phub apply robot
phub devices detach robot /dev/ttyACM0
phub apply robot
```

The scanner reports supported devices and current host read/write access. The Podman runtime preserves supplementary groups through `crun`, so the host account and device rules determine access. Prefer a stable `/dev/serial/by-id/...` path when available. Attaching validates the device and edits YAML, preserving the previous configuration as a backup when it changes. Detaching can remove entries for disconnected devices. Missing configured devices can block launch. For applications that enumerate the USB bus through libusb, enable `capabilities.usb_bus` to forward `/dev/bus/usb`.

## Editors and language servers

```sh
phub code robot --editor code --terminal-profile
phub lsp-shim robot --bin clangd
```

The editor runs on the host against the host workspace. Available editor values are `code`, `cursor`, `zed`, and `nvim`. Code and Cursor support the optional workspace terminal profile. ProjectHub merges the profile into `.vscode/settings.json`, preserves the existing default profile, and backs up settings before a change.

The LSP shim is an executable host wrapper for a program already available in the guest. Use the emitted path as the editor's language server command. Match the server and client's workspace paths if the editor uses absolute file URIs. The wrapper forwards arguments and streams and is removed when the isolated environment is cleaned.

## Desktop application launchers

```sh
phub export-app robot --bin rviz2 --label 'RViz 2'
phub exported-apps robot
phub unexport-app robot rviz2
```

The executable runs in the guest when opened from the host application menu. Pass application arguments after `--`. Use either `--icon PATH` for a host file or `--container-icon PATH` for an absolute guest path. ProjectHub tracks the generated entries and associated icons for later removal. Desktop launch still depends on the active graphical session and the guest's toolkit and GPU libraries.
