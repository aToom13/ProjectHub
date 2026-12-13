set -eu

gui_ready() {
    for program in sway swaymsg Xwayland wayvnc grim wtype flock; do
        command -v "$program" >/dev/null || return 1
    done
}

gui_ready && exit 0
printf 'Installing virtual GUI dependencies inside the project container…\n'

if command -v apt-get >/dev/null; then
    export DEBIAN_FRONTEND=noninteractive
    set -- -o Acquire::Retries=1 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15
    apt-get "$@" -o APT::Update::Error-Mode=any update
    apt-get "$@" install -y --no-install-recommends \
        sway xwayland wayvnc grim wtype util-linux
elif command -v pacman >/dev/null; then
    pacman -Syu --needed --noconfirm sway xorg-xwayland wayvnc grim wtype util-linux
elif command -v apk >/dev/null; then
    apk add --no-cache --timeout 15 sway xwayland wayvnc grim wtype flock
else
    printf 'Include sway, swaymsg, Xwayland, wayvnc, grim, wtype and flock in this guest image.\n' >&2
    exit 1
fi

gui_ready || { printf 'The installed packages did not provide all GUI commands.\n' >&2; exit 1; }
