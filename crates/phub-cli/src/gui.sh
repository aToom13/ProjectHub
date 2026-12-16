set -eu
umask 077
cd /run/phub-gui
exec 9>>session.lock
flock -w 2 9 || exit 1
rm -f -- display ipc vnc control wayvncctl wayland-1 wayland-1.lock
exec > session.log 2>&1

export XDG_RUNTIME_DIR=/run/phub-gui SWAYSOCK=/run/phub-gui/ipc
export WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=1
unset DISPLAY WAYLAND_DISPLAY

sway_pid=
sway_copy=
cleanup() {
    trap - EXIT
    if [ -n "$sway_pid" ]; then kill "$sway_pid" 2>/dev/null || :; fi
    wait
    rm -f -- display ipc vnc control wayvncctl wayland-1 wayland-1.lock
    if [ -n "$sway_copy" ]; then rm -f -- "$sway_copy"; fi
}
trap cleanup EXIT
trap 'exit 0' HUP INT TERM

# Keep the lock with the supervisor so it covers both server processes.
cat > sway.conf <<'EOF'
xwayland force
output HEADLESS-1 mode --custom 1280x720
exec sh -c 'tmp=$(mktemp /run/phub-gui/display.XXXXXX) && printf "%s\n" "$DISPLAY" > "$tmp" && mv -f "$tmp" /run/phub-gui/display'
EOF
sway_bin=$(command -v sway)
# Some packages grant Sway CAP_SYS_NICE, which rootless containers cannot acquire.
if ! "$sway_bin" --version >/dev/null 2>&1; then
    sway_copy=$(mktemp /tmp/phub-sway.XXXXXXXX)
    install -m 700 "$sway_bin" "$sway_copy"
    sway_bin=$sway_copy
fi
"$sway_bin" --config /run/phub-gui/sway.conf 9>&- &
sway_pid=$!
status=0
wait "$sway_pid" || status=$?
sway_pid=
exit "$status"
