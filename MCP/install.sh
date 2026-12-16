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
use_static=false
profile=
while (($#)); do
    case "$1" in
        --source) mode=source ;;
        --release) mode=release ;;
        --codex) register=true ;;
        --static) use_static=true ;;
        --profile)
            shift
            (($#)) || fail 'Provide a profile after --profile.'
            profile=$1
            ;;
        --profile=*) profile=${1#*=} ;;
        --bin-dir)
            shift
            (($#)) || fail 'Provide a directory after --bin-dir.'
            bin_dir=$1
            ;;
        -h|--help)
            printf 'Usage: install.sh [--source | --release] [--static] [--profile PROFILE] [--bin-dir DIRECTORY] [--codex]\n'
            exit 0
            ;;
        *) fail "Unknown option $1." ;;
    esac
    shift
done

if [[ -n "$profile" ]]; then
    case "$profile" in
        all|core|agent|web|gui|robotics) ;;
        *) fail "Invalid --profile '$profile' (expected all, core, agent, web, gui, robotics)." ;;
    esac
fi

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
    release=https://github.com/aToom13/ProjectHub/releases/latest/download
    download_verified_mcp() {
        local target_asset=$1
        curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
            --connect-timeout 10 --max-time 120 --max-filesize 4096 \
            --output "$stage/$target_asset.sha256" "$release/$target_asset.sha256"
        curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
            --connect-timeout 10 --max-time 120 --max-filesize 67108864 \
            --output "$stage/$target_asset" "$release/$target_asset"
        local checksum
        read -r checksum _ <"$stage/$target_asset.sha256"
        [[ "$checksum" =~ ^[0-9a-fA-F]{64}$ ]] || fail 'Invalid release checksum.'
        printf '%s  %s\n' "$checksum" "$stage/$target_asset" | sha256sum --check --status ||
            fail 'Release checksum verification failed.'
        install -m 755 -- "$stage/$target_asset" "$stage/phub-mcp"
    }
    if "$use_static"; then
        download_verified_mcp phub-mcp-linux-x86_64-musl
        version=$("$stage/phub-mcp" --version) || fail 'The static release binary cannot run on this host.'
    else
        download_verified_mcp phub-mcp-linux-x86_64
        if ! version=$("$stage/phub-mcp" --version 2>/dev/null); then
            printf 'Host glibc is incompatible with phub-mcp-linux-x86_64; falling back to static musl build…\n'
            download_verified_mcp phub-mcp-linux-x86_64-musl
            version=$("$stage/phub-mcp" --version) || fail 'The static release binary cannot run on this host.'
        fi
    fi
fi

if [[ -z "${version:-}" ]]; then
    version=$("$stage/phub-mcp" --version)
fi
[[ "$version" == 'phub '* ]] || fail 'The standalone binary did not identify itself as ProjectHub.'
mv -fT -- "$stage/phub-mcp" "$destination"
printf 'Installed %s at %s\n' "$version" "$destination"

if "$register"; then
    command -v codex >/dev/null || fail 'Install Codex or add the standalone executable to your MCP client.'
    local_args=("$destination")
    if [[ -n "$profile" && "$profile" != all ]]; then
        local_args+=(--profile "$profile")
    fi
    if codex mcp get projecthub --json >/dev/null 2>&1; then
        printf 'The Codex entry projecthub already exists. Review it with codex mcp get projecthub.\n'
    else
        codex mcp add projecthub -- "${local_args[@]}"
        printf 'Open a new Codex session to load ProjectHub.\n'
    fi
fi
