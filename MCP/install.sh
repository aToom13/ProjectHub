#!/usr/bin/env bash
set -euo pipefail

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

bin_dir="${HOME:?}/.local/bin"
source_dir=
mode=
register=false
while (($#)); do
    case "$1" in
        --source) mode=source ;;
        --release) mode=release ;;
        --codex) register=true ;;
        --bin-dir)
            shift
            (($#)) || fail 'Provide a directory after --bin-dir.'
            bin_dir=$1
            ;;
        -h|--help)
            printf 'Usage: install.sh [--source | --release] [--bin-dir DIRECTORY] [--codex]\n'
            exit 0
            ;;
        *) fail "Unknown option $1." ;;
    esac
    shift
done

if [[ -n ${BASH_SOURCE[0]:-} ]]; then
    script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
    if [[ -f "$script_dir/Cargo.toml" && -f "$script_dir/../Cargo.lock" ]]; then
        source_dir=$script_dir
    fi
fi
if [[ -z "$mode" ]]; then
    if [[ -n "$source_dir" ]]; then mode=source; else mode=release; fi
fi

[[ $(uname -s) == Linux && $(id -u) != 0 ]] || fail 'Run the installer on Linux as a regular user.'
mkdir -p -- "$bin_dir"
bin_dir=$(cd -- "$bin_dir" && pwd -P)
destination="$bin_dir/phub-mcp"
[[ ! -L "$destination" && ( ! -e "$destination" || -f "$destination" ) ]] ||
    fail "Unexpected launcher at $destination."
stage=$(mktemp -d -- "$bin_dir/.phub-mcp-install.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

if [[ "$mode" == source ]]; then
    [[ -n "$source_dir" ]] || fail 'Run --source from the MCP folder of a ProjectHub source checkout.'
    command -v cargo >/dev/null || fail 'Install Rust 1.100 or newer to build from source.'
    root=$(cd -- "$source_dir/.." && pwd -P)
    target_dir=${CARGO_TARGET_DIR:-"$root/target"}
    cargo install --locked --path "$source_dir" --bin phub-mcp --target-dir "$target_dir" --root "$stage"
    mv -- "$stage/bin/phub-mcp" "$stage/phub-mcp"
else
    [[ $(uname -m) == x86_64 ]] || fail 'The release supports x86-64 Linux. Use --source on this architecture.'
    command -v curl >/dev/null || fail 'Install curl to download the release.'
    asset=phub-mcp-linux-x86_64
    release=https://github.com/aToom13/ProjectHub/releases/latest/download
    for item in "$asset" "$asset.sha256"; do
        curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
            --connect-timeout 10 --max-time 120 --output "$stage/$item" "$release/$item"
    done
    read -r checksum _ <"$stage/$asset.sha256"
    [[ "$checksum" =~ ^[0-9a-fA-F]{64}$ ]] || fail 'Invalid release checksum.'
    printf '%s  %s\n' "$checksum" "$stage/$asset" | sha256sum --check --status ||
        fail 'Release checksum verification failed.'
    install -m 755 -- "$stage/$asset" "$stage/phub-mcp"
fi

version=$("$stage/phub-mcp" --version)
[[ "$version" == 'phub '* ]] || fail 'The standalone binary did not identify itself as ProjectHub.'
mv -fT -- "$stage/phub-mcp" "$destination"
printf 'Installed %s at %s\n' "$version" "$destination"

if "$register"; then
    command -v codex >/dev/null || fail 'Install Codex or add the standalone executable to your MCP client.'
    if codex mcp get projecthub --json >/dev/null 2>&1; then
        printf 'The Codex entry projecthub already exists. Review it with codex mcp get projecthub.\n'
    else
        codex mcp add projecthub -- "$destination"
        printf 'Open a new Codex session to load ProjectHub.\n'
    fi
fi
