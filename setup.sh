#!/usr/bin/env bash
set -euo pipefail

release_url=https://github.com/aToom13/ProjectHub/releases/latest/download
asset=phub-linux-x86_64
mode=
yes=false
stage=

fail() {
    printf 'ProjectHub setup: %s\n' "$*" >&2
    exit 1
}

usage() {
    printf '%s\n' 'ProjectHub setup' \
        'Usage: bash setup.sh [--install | --update | --remove] [--yes]' \
        'Without an action, open the interactive setup menu.'
}

for argument in "$@"; do
    case "$argument" in
        --install|--update|--remove)
            [[ -z "$mode" ]] || fail 'Choose one action.'
            mode=${argument#--}
            ;;
        --yes|-y) yes=true ;;
        --help|-h) usage; exit ;;
        *) fail "Unknown option: $argument" ;;
    esac
done

[[ ${HOME:-} == /* ]] || fail 'HOME must be an absolute path.'
(( EUID != 0 )) || fail 'Run setup as your regular user. It uses sudo for missing system packages.'
bin_dir="$HOME/.local/bin"
install_dir="$HOME/.local/lib/projecthub"
binary="$install_dir/phub"
launcher="$bin_dir/phub"
codex_profile=$(realpath -m -- "${CODEX_HOME:-$HOME/.codex}")
mcp_record="$install_dir/codex-mcp.sha256"
login_shell=${SHELL:-}
fish_conf="${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/projecthub-path.fish"
fish_path_line='contains -- "$HOME/.local/bin" $PATH; or set -gx PATH "$HOME/.local/bin" $PATH'
bash_path="$install_dir/path.sh"
bash_path_line='case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) export PATH="$HOME/.local/bin:$PATH";; esac'
bash_source_line='[ ! -r "$HOME/.local/lib/projecthub/path.sh" ] || . "$HOME/.local/lib/projecthub/path.sh"'

append_bash_source() {
    local profile=$1 line
    [[ ! -L "$profile" ]] || return 1
    if [[ -e "$profile" ]]; then
        [[ -f "$profile" && -O "$profile" && -w "$profile" ]] || return 1
        while IFS= read -r line || [[ -n "$line" ]]; do
            [[ "$line" != "$bash_source_line" ]] || return 0
        done <"$profile"
    fi
    printf '\n%s\n' "$bash_source_line" >>"$profile"
}

install_bash_path() {
    local login_profile="$HOME/.profile" candidate
    if [[ -e "$bash_path" || -L "$bash_path" ]]; then
        [[ -f "$bash_path" && ! -L "$bash_path" ]] &&
            cmp -s "$bash_path" <(printf '%s\n' "$bash_path_line") || return 1
    else
        (set -o noclobber; printf '%s\n' "$bash_path_line" >"$bash_path") || return 1
    fi
    for candidate in "$HOME/.bash_profile" "$HOME/.bash_login"; do
        if [[ -r "$candidate" ]]; then login_profile=$candidate; break; fi
    done
    append_bash_source "$HOME/.bashrc" && append_bash_source "$login_profile"
}

owned_link() {
    [[ -L "$launcher" && $(readlink -- "$launcher") == "$binary" ]]
}

has_terminal() {
    { true </dev/tty; } 2>/dev/null
}

read_choice() {
    printf '%s' "$1" >&2
    IFS= read -r choice </dev/tty || exit 1
}

if [[ -z "$mode" ]]; then
    if "$yes"; then
        mode=install
    else
        has_terminal || fail 'Use --install --yes for a non-interactive installation.'
        printf '\nProjectHub setup\n\n  1  Install or update\n  2  Remove ProjectHub\n  q  Exit\n\n'
        read_choice 'Choose an action [1]: '
        case "$choice" in
            ''|1) mode=install ;;
            2) mode=remove ;;
            q|Q) exit 0 ;;
            *) fail 'Unknown menu selection.' ;;
        esac
    fi
fi

lock_installation() {
    if [[ -e "$install_dir" || -L "$install_dir" ]]; then
        [[ -d "$install_dir" && -O "$install_dir" && ! -L "$install_dir" ]] ||
            fail "Unexpected installation directory: $install_dir"
    else
        mkdir -p -- "$install_dir"
    fi
    [[ ! -L "$install_dir/setup.lock" ]] || fail 'Unexpected installer lock.'
    exec 9>>"$install_dir/setup.lock"
    flock -x 9
}

codex_mcp_digest() {
    codex mcp get projecthub --json | jq -ceS --arg profile "$codex_profile" \
        '{profile: $profile, server: .}' | sha256sum
}

register_codex_mcp() {
    local registered record
    "$binary" mcp --help >/dev/null 2>&1 || return 0
    if ! command -v codex >/dev/null; then
        printf 'MCP is available via %s mcp. Rerun setup after installing Codex to register it automatically.\n' "$launcher"
        return
    fi
    if ! registered=$(codex mcp list --json | jq -r \
        'if type == "array" then any(.[]; .name == "projecthub") else error("Expected an MCP server array") end'); then
        printf 'Could not read Codex MCP configuration. Register ProjectHub with: codex mcp add projecthub -- %q mcp\n' "$launcher" >&2
        return
    fi
    if [[ "$registered" == true ]]; then
        printf 'Kept the existing ProjectHub MCP registration in Codex.\n'
    elif codex mcp add projecthub -- "$launcher" mcp && record=$(codex_mcp_digest); then
        printf '%s\n' "$record" >"$stage/codex-mcp.sha256"
        mv -fT -- "$stage/codex-mcp.sha256" "$mcp_record"
        printf 'Start a new Codex session to load the ProjectHub MCP tools.\n'
    else
        printf 'Could not finish automatic MCP registration. Check codex mcp list.\n' >&2
    fi
}

remove_codex_mcp() {
    local record
    [[ -f "$mcp_record" && ! -L "$mcp_record" ]] || return 0
    if command -v codex >/dev/null && command -v jq >/dev/null &&
        record=$(codex_mcp_digest 2>/dev/null) &&
        cmp -s "$mcp_record" <(printf '%s\n' "$record") &&
        codex mcp remove projecthub; then
        rm -f -- "$mcp_record"
    else
        printf 'Check codex mcp list for any remaining ProjectHub registration.\n' >&2
    fi
}

remove_installation() {
    owned_link || fail "No installer-managed ProjectHub at $launcher."
    if ! "$yes"; then
        has_terminal || fail 'Use --remove --yes for non-interactive removal.'
        read_choice 'Remove ProjectHub? Project files, containers and dependencies are kept. [y/N] '
        [[ "$choice" == [yY] ]] || exit 0
    fi
    lock_installation
    owned_link || fail 'The ProjectHub launcher changed during setup.'
    remove_codex_mcp
    rm -f -- "$launcher" "$binary"
    if [[ -f "$fish_conf" && ! -L "$fish_conf" ]] && cmp -s "$fish_conf" <(printf '%s\n' "$fish_path_line"); then
        rm -f -- "$fish_conf"
    fi
    if [[ -f "$bash_path" && ! -L "$bash_path" ]] && cmp -s "$bash_path" <(printf '%s\n' "$bash_path_line"); then
        rm -f -- "$bash_path"
    fi
    printf 'Removed ProjectHub. Project data and system packages were kept.\n'
}

if [[ "$mode" == remove ]]; then
    remove_installation
    exit
fi

[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] ||
    fail 'This release supports Linux x86-64.'
[[ -r /etc/os-release ]] || fail 'Cannot identify this Linux distribution.'
# shellcheck disable=SC1091
. /etc/os-release
case " ${ID:-} ${ID_LIKE:-} " in
    *' arch '*|*' cachyos '*) ;;
    *) fail "Automatic setup supports Arch and CachyOS. Detected: ${PRETTY_NAME:-Linux}." ;;
esac
printf 'Detected %s (x86-64).\n' "${PRETTY_NAME:-Arch Linux}"

if [[ "$mode" == update ]]; then
    owned_link && [[ -x "$binary" && ! -L "$binary" ]] ||
        fail 'No installer-managed ProjectHub to update. Run setup to install it.'
fi
if [[ -e "$launcher" || -L "$launcher" ]]; then
    owned_link || fail "Another executable or symlink is already at $launcher."
fi

packages=()
for pairing in podman:podman crun:crun tmux:tmux curl:curl tar:tar timeout:coreutils pasta:passt \
    newuidmap:shadow newgidmap:shadow jq:jq; do
    command -v "${pairing%:*}" >/dev/null || packages+=("${pairing#*:}")
done
if ! python3 -c 'import gi; gi.require_version("GtkVnc", "2.0"); from gi.repository import GtkVnc' >/dev/null 2>&1; then
    packages+=(python-gobject gtk-vnc)
fi
# ProjectHub uses tmux allow-passthrough and remain-on-exit settings.
if command -v tmux >/dev/null; then
    tmux_version=$(tmux -V)
    if [[ "$tmux_version" =~ ^tmux[[:space:]]([0-9]+)\.([0-9]+) ]] &&
        (( BASH_REMATCH[1] < 3 || (BASH_REMATCH[1] == 3 && BASH_REMATCH[2] < 3) )); then
        fail 'tmux 3.3 or later is required. Update your system packages and rerun setup.'
    fi
fi
if (( ${#packages[@]} )); then
    printf 'Missing system packages:'
    printf ' %s' "${packages[@]}"
    printf '\n'
    if ! "$yes"; then
        has_terminal || fail 'Use --yes to install missing dependencies without prompts.'
        read_choice 'Install the missing packages with pacman? [y/N] '
        [[ "$choice" == [yY] ]] || exit 0
    fi
    command -v sudo >/dev/null || fail 'Install the missing packages using an administrator account.'
    if has_terminal; then
        sudo pacman -S --needed --noconfirm -- "${packages[@]}" </dev/tty
    else
        sudo -n pacman -S --needed --noconfirm -- "${packages[@]}" ||
            fail 'Installing dependencies needs administrator access. Rerun in a terminal.'
    fi
fi

tar_version=$(tar --version) || fail 'GNU tar is required for project archives.'
[[ "$tar_version" == *'GNU tar'* ]] || fail 'GNU tar is required for project archives.'
printf 'Checking rootless Podman…\n'
runtime=$(podman --remote=false info --format '{{.Host.Security.Rootless}} {{.Host.OCIRuntime.Name}}') ||
    fail 'Podman initialization failed. Check your rootless Podman installation.'
[[ "$runtime" == 'true crun' ]] ||
    fail "ProjectHub requires rootless Podman with crun. Detected: $runtime."
for map in uid gid; do
    ranges=$(podman --remote=false unshare cat "/proc/self/${map}_map") ||
        fail "Cannot open a rootless ${map^^} namespace."
    awk '$3 > 1 { valid = 1 } END { exit !valid }' <<<"$ranges" ||
        fail "Missing subordinate ${map^^} range. Configure the account mapping in /etc/sub$map and refresh the Podman user namespace."
done

umask 077
lock_installation
if [[ "$mode" == update ]]; then
    owned_link && [[ -x "$binary" && ! -L "$binary" ]] ||
        fail 'ProjectHub was removed during setup. Run setup to install it.'
fi
mkdir -p -- "$bin_dir"
if [[ -e "$launcher" || -L "$launcher" ]]; then
    owned_link || fail "Another executable or symlink is already at $launcher."
fi
if [[ -e "$binary" || -L "$binary" ]]; then
    [[ -f "$binary" && ! -L "$binary" ]] && owned_link ||
        fail "Another executable or file is already at $binary."
fi

stage=$(mktemp -d "$install_dir/staging.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
download() {
    curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
        --connect-timeout 10 --max-time 180 --max-filesize "${2:-67108864}" --retry 2 \
        --output "$stage/$1" "$release_url/$1"
}
printf 'Downloading the latest ProjectHub release…\n'
download "$asset.sha256" 4096 && download "$asset" 67108864 ||
    fail 'Could not download the GitHub release.'
read -r checksum _ <"$stage/$asset.sha256" || fail 'Cannot read the release checksum.'
[[ "$checksum" =~ ^[0-9a-fA-F]{64}$ ]] || fail 'Invalid release checksum.'
printf '%s  %s\n' "$checksum" "$stage/$asset" | sha256sum --check --status ||
    fail 'Release checksum verification failed.'
chmod 755 -- "$stage/$asset"
version=$("$stage/$asset" --version) || fail 'This release binary cannot run on this host.'
[[ "$version" == 'phub '* ]] || fail 'The release did not identify itself as phub.'

owned_link || ln -s -- "$binary" "$launcher"
if [[ -f "$binary" ]] && cmp -s "$stage/$asset" "$binary"; then
    printf '%s is already current.\n' "$version"
else
    mv -fT -- "$stage/$asset" "$binary"
    printf 'Installed %s.\n' "$version"
fi

register_codex_mcp

case ":${PATH:-}:" in
    *":$bin_dir:"*) printf 'Run phub to open ProjectHub.\n' ;;
    *)
        if [[ ${login_shell##*/} == fish && ! -e "$fish_conf" && ! -L "$fish_conf" ]] &&
            mkdir -p -- "${fish_conf%/*}" &&
            (set -o noclobber; printf '%s\n' "$fish_path_line" >"$fish_conf"); then
            printf 'Open a new Fish terminal and run phub.\n'
        elif [[ ${login_shell##*/} == bash ]] && install_bash_path; then
            printf 'Open a new Bash terminal and run phub.\n'
        else
            printf 'Add %s to your shell PATH, or run %s.\n' "$bin_dir" "$launcher"
        fi
        ;;
esac
