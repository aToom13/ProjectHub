#!/usr/bin/env bash
# Run as a regular user: bash tests/setup-mcp.sh target/debug/phub
set -euo pipefail

binary=$(realpath -- "${1:?Pass a built phub binary}")
setup=$(realpath -- "$(dirname -- "$0")/../setup.sh")
codex=$(command -v codex)
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
mkdir -p -- "$scratch/bin" "$scratch/user" "$scratch/release"
cp -- "$binary" "$scratch/release/phub-linux-x86_64"
sha256sum "$binary" >"$scratch/release/phub-linux-x86_64.sha256"

for program in bash jq uname realpath flock readlink rm cmp tar awk mkdir mktemp sha256sum \
    chmod ln mv cp timeout; do
    ln -s -- "$(command -v "$program")" "$scratch/bin/$program"
done
for program in crun pasta newuidmap newgidmap; do
    ln -s -- /usr/bin/true "$scratch/bin/$program"
done
ln -s -- "$codex" "$scratch/bin/codex"

cat >"$scratch/bin/curl" <<'EOF'
#!/bin/bash
while [[ $1 != --output ]]; do shift; done
cp -- "$PHUB_SETUP_FIXTURE/release/${3##*/}" "$2"
EOF
cat >"$scratch/bin/podman" <<'EOF'
#!/bin/bash
case "$2" in
    info) printf 'true crun\n' ;;
    unshare) printf '0 100000 65536\n' ;;
    *) exit 1 ;;
esac
EOF
cat >"$scratch/bin/tmux" <<'EOF'
#!/bin/bash
printf 'tmux 3.5\n'
EOF
cat >"$scratch/bin/sudo" <<'EOF'
#!/bin/bash
[[ "$*" == *' python-gobject gtk-vnc'* ]] || exit 1
ln -s -- /usr/bin/true "$PHUB_SETUP_FIXTURE/bin/python3"
EOF
chmod +x -- "$scratch/bin/"{curl,podman,tmux,sudo}

isolated() {
    env -i HOME="$scratch/user" PATH="$scratch/bin" PHUB_SETUP_FIXTURE="$scratch" "$@"
}

installer() {
    isolated bash -c '
        function . {
            if [[ $1 == /etc/os-release ]]; then ID=arch; else builtin . "$@"; fi
        }
        source "$@"
    ' bash "$setup" "$@" --yes
}

cd -- "$scratch"
launcher="$scratch/user/.local/bin/phub"
installer --install
[[ -x "$scratch/bin/python3" ]]
isolated codex mcp get projecthub --json |
    jq -e --arg launcher "$launcher" '.transport.command == $launcher and .transport.args == ["mcp"]' >/dev/null
installer --update
installer --remove
! isolated codex mcp get projecthub --json >/dev/null 2>&1
[[ ! -L "$launcher" ]]

isolated codex mcp add projecthub -- /custom/phub mcp
installer --install
installer --remove
isolated codex mcp get projecthub --json | jq -e '.transport.command == "/custom/phub"' >/dev/null
printf 'Setup install, update, MCP ownership and removal passed.\n'
