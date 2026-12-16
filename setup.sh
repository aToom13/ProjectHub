#!/usr/bin/env bash
set -euo pipefail

release_url=https://github.com/aToom13/ProjectHub/releases/latest/download
asset=phub-linux-x86_64
musl_asset=phub-linux-x86_64-musl
mode=
yes=false
use_static=false
with_gui=false
skip_deps=false
modify_path=true
register_codex=true
mcp_profile=
stage=

fail() {
    printf 'ProjectHub setup: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
ProjectHub setup
Usage: bash setup.sh [--install | --update | --remove] [OPTIONS]

Actions:
  --install               Install or update ProjectHub (default with --yes)
  --update                Update an existing installer-managed ProjectHub
  --remove                Uninstall ProjectHub (keeps project data and system packages)

Options:
  --yes, -y               Confirm prompts without interactive confirmation
  --static                Prefer the statically linked musl binary
  --with-gui              Also install optional python-gobject / gtk-vnc packages for private GUI VNC viewer
  --skip-deps             Skip automatic distro package installation
  --no-modify-path        Do not add ~/.local/bin to shell startup files
  --no-codex              Do not auto-register ProjectHub in Codex MCP
  --mcp-profile PROFILE   Pass --profile PROFILE (all|core|agent|web|gui|robotics) to Codex MCP
  --help, -h              Show this help message

Without an action or --yes, opens the interactive setup menu.
EOF
}

while (($#)); do
    case "$1" in
        --install|--update|--remove)
            [[ -z "$mode" ]] || fail 'Choose one action.'
            mode=${1#--}
            ;;
        --yes|-y) yes=true ;;
        --static) use_static=true ;;
        --with-gui) with_gui=true ;;
        --skip-deps) skip_deps=true ;;
        --no-modify-path) modify_path=false ;;
        --no-codex) register_codex=false ;;
        --mcp-profile)
            shift
            (($#)) || fail 'Provide a profile after --mcp-profile.'
            mcp_profile=$1
            ;;
        --mcp-profile=*) mcp_profile=${1#*=} ;;
        --help|-h) usage; exit ;;
        *) fail "Unknown option: $1" ;;
    esac
    shift
done

if [[ -n "$mcp_profile" ]]; then
    case "$mcp_profile" in
        all|core|agent|web|gui|robotics) ;;
        *) fail "Invalid --mcp-profile '$mcp_profile' (expected all, core, agent, web, gui, robotics)." ;;
    esac
fi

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
    if ! "$register_codex"; then
        return 0
    fi
    "$binary" mcp --help >/dev/null 2>&1 || return 0
    local mcp_args=("$launcher" mcp)
    if [[ -n "$mcp_profile" && "$mcp_profile" != all ]]; then
        mcp_args+=(--profile "$mcp_profile")
    fi
    if ! command -v codex >/dev/null; then
        printf 'MCP is available via %s. Rerun setup after installing Codex to register it automatically.\n' "${mcp_args[*]}"
        return
    fi
    if ! registered=$(codex mcp list --json | jq -r \
        'if type == "array" then any(.[]; .name == "projecthub") else error("Expected an MCP server array") end'); then
        printf 'Could not read Codex MCP configuration. Register ProjectHub with: codex mcp add projecthub -- %s\n' "${mcp_args[*]}" >&2
        return
    fi
    if [[ "$registered" == true ]]; then
        printf 'Kept the existing ProjectHub MCP registration in Codex.\n'
    elif codex mcp add projecthub -- "${mcp_args[@]}" && record=$(codex_mcp_digest); then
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

[[ $(uname -s) == Linux ]] || fail 'This release supports Linux.'
arch=$(uname -m)
case "$arch" in
    x86_64)
        asset=phub-linux-x86_64
        musl_asset=phub-linux-x86_64-musl
        ;;
    aarch64)
        asset=phub-linux-aarch64-musl
        musl_asset=phub-linux-aarch64-musl
        ;;
    *) fail "Unsupported architecture '$arch' (expected x86_64 or aarch64)." ;;
esac

distro_family=generic
distro_name=Linux
if [[ -r /etc/os-release ]]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    distro_name=${PRETTY_NAME:-${NAME:-Linux}}
    case " ${ID:-} ${ID_LIKE:-} " in
        *' arch '*|*' cachyos '*|*' endeavouros '*|*' manjaro '*) distro_family=arch ;;
        *' ubuntu '*|*' debian '*|*' pop '*|*' linuxmint '*) distro_family=debian ;;
        *' fedora '*|*' rhel '*|*' centos '*|*' rocky '*|*' almalinux '*|*' nobara '*) distro_family=fedora ;;
        *' opensuse '*|*' suse '*) distro_family=suse ;;
    esac
fi
printf 'Detected %s (%s, %s).\n' "$distro_name" "$distro_family" "$arch"

if [[ "$mode" == update ]]; then
    owned_link && [[ -x "$binary" && ! -L "$binary" ]] ||
        fail 'No installer-managed ProjectHub to update. Run setup to install it.'
fi
if [[ -e "$launcher" || -L "$launcher" ]]; then
    owned_link || fail "Another executable or symlink is already at $launcher."
fi

install_distro_packages() {
    local mgr=$1
    shift
    local missing=("$@")
    printf 'Missing system packages (%s):' "$mgr"
    printf ' %s' "${missing[@]}"
    printf '\n'
    if ! "$yes"; then
        has_terminal || fail 'Use --yes to install missing dependencies without prompts.'
        read_choice "Install the missing packages with $mgr? [y/N] "
        [[ "$choice" == [yY] ]] || exit 0
    fi
    command -v sudo >/dev/null || fail 'Install the missing packages using an administrator account.'
    local -a cmd
    case "$mgr" in
        pacman) cmd=(pacman -S --needed --noconfirm -- "${missing[@]}") ;;
        apt-get)
            if has_terminal; then
                sudo apt-get update </dev/tty
            else
                sudo -n apt-get update || fail 'Installing dependencies needs administrator access. Rerun in a terminal.'
            fi
            cmd=(apt-get install -y -- "${missing[@]}")
            ;;
        dnf) cmd=(dnf install -y -- "${missing[@]}") ;;
        zypper) cmd=(zypper install -y --no-confirm -- "${missing[@]}") ;;
        *) fail "Unsupported package manager: $mgr" ;;
    esac
    if has_terminal; then
        sudo "${cmd[@]}" </dev/tty
    else
        sudo -n "${cmd[@]}" ||
            fail 'Installing dependencies needs administrator access. Rerun in a terminal.'
    fi
}

check_and_install_deps() {
    local -a packages=()
    local -a missing_cmds=()
    local pairing cmd pkg
    local -a spec=()
    case "$distro_family" in
        arch)
            spec=(podman:podman crun:crun tmux:tmux curl:curl tar:tar timeout:coreutils pasta:passt newuidmap:shadow newgidmap:shadow jq:jq)
            ;;
        debian)
            spec=(podman:podman crun:crun tmux:tmux curl:curl tar:tar timeout:coreutils pasta:passt newuidmap:uidmap newgidmap:uidmap jq:jq)
            ;;
        fedora)
            spec=(podman:podman crun:crun tmux:tmux curl:curl tar:tar timeout:coreutils pasta:passt newuidmap:shadow-utils newgidmap:shadow-utils jq:jq)
            ;;
        suse)
            spec=(podman:podman crun:crun tmux:tmux curl:curl tar:tar timeout:coreutils pasta:passt newuidmap:shadow newgidmap:shadow jq:jq)
            ;;
        generic)
            spec=(podman:podman crun:crun tmux:tmux curl:curl tar:tar timeout:coreutils pasta:passt newuidmap:uidmap/shadow newgidmap:uidmap/shadow jq:jq)
            ;;
    esac

    for pairing in "${spec[@]}"; do
        cmd=${pairing%:*}
        pkg=${pairing#*:}
        if ! command -v "$cmd" >/dev/null; then
            missing_cmds+=("$cmd")
            if [[ ! " ${packages[*]} " == *" $pkg "* ]]; then
                packages+=("$pkg")
            fi
        fi
    done

    if ! python3 -c 'import gi; gi.require_version("GtkVnc", "2.0"); from gi.repository import GtkVnc' >/dev/null 2>&1; then
        if "$with_gui"; then
            case "$distro_family" in
                arch) packages+=(python-gobject gtk-vnc) ;;
                debian) packages+=(python3-gi gir1.2-gtk-vnc-2.0) ;;
                fedora) packages+=(python3-gobject gtk-vnc2) ;;
                suse) packages+=(python3-gobject typelib-1_0-GtkVnc-2_0) ;;
            esac
        else
            printf 'Note: optional GtkVnc GUI viewer packages were skipped (use --with-gui to install them).\n'
        fi
    fi

    if (( ${#packages[@]} )); then
        case "$distro_family" in
            arch) install_distro_packages pacman "${packages[@]}" ;;
            debian) install_distro_packages apt-get "${packages[@]}" ;;
            fedora) install_distro_packages dnf "${packages[@]}" ;;
            suse) install_distro_packages zypper "${packages[@]}" ;;
            generic)
                fail "Missing required commands on $distro_name: ${missing_cmds[*]}. Install them (packages: ${packages[*]}) or rerun with --skip-deps."
                ;;
        esac
    fi
}

if ! "$skip_deps"; then
    check_and_install_deps
fi

# ProjectHub uses tmux allow-passthrough and remain-on-exit settings.
if command -v tmux >/dev/null; then
    tmux_version=$(tmux -V)
    if [[ "$tmux_version" =~ ^tmux[[:space:]]([0-9]+)\.([0-9]+) ]] &&
        (( BASH_REMATCH[1] < 3 || (BASH_REMATCH[1] == 3 && BASH_REMATCH[2] < 3) )); then
        fail 'tmux 3.3 or later is required. Update your system packages and rerun setup.'
    fi
fi

for required_cmd in podman crun tmux curl tar timeout pasta jq; do
    command -v "$required_cmd" >/dev/null ||
        fail "Missing required command '$required_cmd'. Install dependencies and rerun setup."
done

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
download_verified_asset() {
    local target_asset=$1
    printf 'Downloading %s…\n' "$target_asset"
    download "$target_asset.sha256" 4096 && download "$target_asset" 67108864 || return 1
    local checksum
    read -r checksum _ <"$stage/$target_asset.sha256" || fail 'Cannot read the release checksum.'
    [[ "$checksum" =~ ^[0-9a-fA-F]{64}$ ]] || fail 'Invalid release checksum.'
    printf '%s  %s\n' "$checksum" "$stage/$target_asset" | sha256sum --check --status ||
        fail 'Release checksum verification failed.'
    chmod 755 -- "$stage/$target_asset"
}

install_release_binary() {
    local primary_asset=$1 static_asset=$2 dest=$3 label=$4
    local chosen=$primary_asset ver
    if "$use_static"; then
        chosen=$static_asset
        download_verified_asset "$chosen" || fail "Could not download the static GitHub release for $label."
        ver=$("$stage/$chosen" --version) || fail "This static release binary for $label cannot run on this host."
    else
        download_verified_asset "$chosen" || fail "Could not download the static GitHub release for $label."
        if ! ver=$("$stage/$chosen" --version 2>/dev/null); then
            printf 'Host glibc is incompatible with %s; falling back to static build %s…\n' "$chosen" "$static_asset"
            chosen=$static_asset
            download_verified_asset "$chosen" || fail "Could not download the static GitHub release for $label."
            ver=$("$stage/$chosen" --version) || fail "This static release binary for $label cannot run on this host."
        fi
    fi
    [[ "$ver" == 'phub '* ]] || fail "The release did not identify itself as $label."
    if [[ -f "$dest" ]] && cmp -s "$stage/$chosen" "$dest"; then
        printf '%s (%s) is already current.\n' "$label" "$ver"
    else
        mv -fT -- "$stage/$chosen" "$dest"
        printf 'Installed %s (%s).\n' "$label" "$ver"
    fi
}

owned_link || ln -s -- "$binary" "$launcher"
install_release_binary "$asset" "$musl_asset" "$binary" "phub"

mcp_bin="$bin_dir/phub-mcp"
if [[ -f "$mcp_bin" && ! -L "$mcp_bin" && -O "$mcp_bin" ]]; then
    install_release_binary "phub-mcp-${asset#phub-}" "phub-mcp-${musl_asset#phub-}" "$mcp_bin" "phub-mcp"
fi

register_codex_mcp

case ":${PATH:-}:" in
    *":$bin_dir:"*) printf 'Run phub to open ProjectHub.\n' ;;
    *)
        if ! "$modify_path"; then
            printf 'Add %s to your shell PATH, or run %s.\n' "$bin_dir" "$launcher"
        elif [[ ${login_shell##*/} == fish && ! -e "$fish_conf" && ! -L "$fish_conf" ]] &&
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
