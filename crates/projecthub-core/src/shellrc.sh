if [ -n "${BASH_VERSION:-}" ]; then
    if [ -r "$HOME/.bashrc" ]; then
        . "$HOME/.bashrc"
    fi
    if [ "$TERM" != dumb ] && [ -z "${NO_COLOR+x}" ]; then
        PS1='\[\033[1;36m\][phub:$PHUB_PROJECT]\[\033[0m\] \u@\h:\[\033[34m\]\w\[\033[0m\]\$ '
    else
        PS1='[phub:$PHUB_PROJECT] \u@\h:\w\$ '
    fi
    __phub_complete() {
        local candidates= candidate index=0
        unset COMPREPLY
        case "$COMP_CWORD" in
            1)
                if [ "$PHUB_SHELL_MODE" = dashboard ]; then
                    candidates=$(printf '%s\n' list switch shell tui close stop sudo help --help)
                else
                    candidates=$(printf '%s\n' sudo help --help)
                fi
                ;;
            2)
                case "$PHUB_SHELL_MODE:$3" in
                    dashboard:switch|dashboard:shell) candidates=${PHUB_PROJECTS:-} ;;
                esac
                ;;
        esac
        while IFS= read -r candidate; do
            case "$candidate" in
                '') ;;
                "$2"*)
                    COMPREPLY[index]=$candidate
                    index=$((index + 1))
                    ;;
            esac
        done <<EOF
$candidates
EOF
    }
    complete -F __phub_complete phub
else
    case "${PS1:-}" in
        "[phub:$PHUB_PROJECT] "*) ;;
        *) PS1="[phub:$PHUB_PROJECT] ${PS1:-\\$ }" ;;
    esac
fi
if [ "$PHUB_SHELL_MODE" = dashboard ]; then
    __phub_exit() {
        [ "$#" -gt 0 ] || set -- 0
        command exit "$@"
    }
    alias exit=__phub_exit
fi
if [ "$TERM" != dumb ] && [ -z "${NO_COLOR+x}" ] &&
    command ls --color=auto -d . >/dev/null 2>&1; then
    alias ls >/dev/null 2>&1 || alias ls='ls --color=auto'
fi
export PS1
