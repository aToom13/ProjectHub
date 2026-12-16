#!/bin/sh
case "$#:${1:-}" in
    0:|1:--help|1:help)
        if [ "${PHUB_SHELL_MODE:-}" = dashboard ]; then
            printf '%s\n' 'phub list               Show projects' \
                'phub switch PROJECT     Switch project' 'phub tui                Return to dashboard' \
                'phub close              Close this shell' 'phub stop               Stop this project'
        fi
        printf '%s\n' 'phub sudo [COMMAND ...] Run a command or open a root shell in this container'
        exit
        ;;
esac
if [ "${1:-}" = sudo ]; then
    shift
    if [ "$#" -eq 0 ]; then
        set -- /bin/sh /usr/local/lib/projecthub/project-shell \
            "${PHUB_SHELL_MODE:-direct}" "${PHUB_SHELL_FLAVOR:-auto}" \
            "${PHUB_PROJECT:-}" "${PHUB_PROJECTS:-}"
    fi
    if [ ! -x /usr/bin/sudo ]; then
        printf '%s\n' 'Native sudo is unavailable. Install it in the project image and reopen the shell.' >&2
        exit 127
    fi
    exec /usr/bin/sudo -H -u root -- "$@"
fi

if [ "${PHUB_SHELL_MODE:-}" != dashboard ]; then
    printf '%s\n' 'Project shell controls are available in phub tui. Run host commands from a host terminal.' >&2
    exit 2
fi
case "${PHUB_CONTROL_TOKEN:-}" in
    '')
        printf '%s\n' 'Missing dashboard shell control token.' >&2
        exit 2
        ;;
    *[!A-Za-z0-9._-]*)
        printf '%s\n' 'Invalid dashboard shell control token.' >&2
        exit 2
        ;;
esac
emit_control() {
    if [ "${PHUB_TMUX:-}" = 1 ]; then
        printf '\033Ptmux;\033\033]777;projecthub;%s;%s\007\033\\' "$PHUB_CONTROL_TOKEN" "$1"
    else
        printf '\033]777;projecthub;%s;%s\007' "$PHUB_CONTROL_TOKEN" "$1"
    fi
}
case "$#:${1:-}" in
    1:tui|1:close|1:stop|1:list)
        emit_control "$1"
        ;;
    2:shell|2:switch)
        case "$2" in
            [a-z0-9]*)
                case "$2" in
                    *[!a-z0-9_-]*) printf '%s\n' 'Invalid project name.' >&2; exit 2 ;;
                esac
                ;;
            *) printf '%s\n' 'Invalid project name.' >&2; exit 2 ;;
        esac
        if [ "${#2}" -gt 48 ]; then
            printf '%s\n' 'Project names must be at most 48 characters.' >&2
            exit 2
        fi
        emit_control "switch;$2"
        ;;
    *) printf '%s\n' 'Run phub --help for shell controls.' >&2; exit 2 ;;
esac
