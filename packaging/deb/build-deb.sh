#!/usr/bin/env bash
set -euo pipefail

if (( $# < 4 || $# > 5 )); then
    printf 'Usage: %s VERSION ARCH PHUB_BIN PHUB_MCP_BIN [OUTPUT_DEB]\n' "$0" >&2
    exit 1
fi

version=$1
arch=$2
phub_bin=$3
phub_mcp_bin=$4
output=${5:-"projecthub_${version}_${arch}.deb"}

[[ -x "$phub_bin" ]] || { printf 'Missing phub binary: %s\n' "$phub_bin" >&2; exit 1; }
[[ -x "$phub_mcp_bin" ]] || { printf 'Missing phub-mcp binary: %s\n' "$phub_mcp_bin" >&2; exit 1; }
command -v dpkg-deb >/dev/null || { printf 'dpkg-deb is required to build .deb packages\n' >&2; exit 1; }

stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT

install -Dm755 -- "$phub_bin" "$stage/usr/bin/phub"
install -Dm755 -- "$phub_mcp_bin" "$stage/usr/bin/phub-mcp"
if [[ -f LICENSE ]]; then
    install -Dm644 LICENSE "$stage/usr/share/doc/projecthub/copyright"
fi
if [[ -f README.md ]]; then
    install -Dm644 README.md "$stage/usr/share/doc/projecthub/README.md"
fi

mkdir -p "$stage/DEBIAN"
installed_size=$(du -ks "$stage/usr" | awk '{print $1}')

cat >"$stage/DEBIAN/control" <<EOF
Package: projecthub
Version: ${version}
Section: devel
Priority: optional
Architecture: ${arch}
Maintainer: ProjectHub Contributors <https://github.com/aToom13/ProjectHub>
Homepage: https://github.com/aToom13/ProjectHub
Installed-Size: ${installed_size}
Depends: libc6
Recommends: podman, crun, tmux, passt, uidmap, jq, tar, curl
Suggests: python3-gi, gir1.2-gtk-vnc-2.0
Description: Manage isolated Linux project environments with rootless Podman
 ProjectHub runs trusted project workspaces inside rootless Podman containers
 with isolated per-project HOME directories, configurable security capabilities,
 tmux session persistence, and an optional local MCP server (phub-mcp).
EOF

dpkg-deb --build --root-owner-group "$stage" "$output"
printf 'Built %s\n' "$output"
