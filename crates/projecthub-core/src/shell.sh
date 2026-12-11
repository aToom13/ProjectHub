PHUB_SHELL_MODE=$1
PHUB_SHELL_FLAVOR=$2
if [ "$#" -eq 4 ]; then
    PHUB_PROJECT=$3
    case "$PHUB_PROJECT" in *[!a-z0-9_-]*) PHUB_PROJECT= ;; esac
    PHUB_PROJECTS=$4
    export PHUB_PROJECT PHUB_PROJECTS
    PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
    unset BASH_ENV ENV XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME
fi
PATH=$PATH:/usr/local/lib/projecthub
case "${TERM:-}" in
    dumb|linux|vt100|xterm|xterm-256color) ;;
    *)
        if ! command -v infocmp >/dev/null 2>&1 ||
            ! infocmp -- "${TERM:-dumb}" >/dev/null 2>&1; then
            TERM=xterm-256color
        fi
        ;;
esac
[ -n "${TERM:-}" ] || TERM=xterm-256color
export TERM PHUB_SHELL_MODE PHUB_SHELL_FLAVOR PATH

case "$PHUB_SHELL_FLAVOR" in
    auto)
        if [ -x /bin/bash ]; then
            exec /bin/bash --rcfile /etc/projecthub.shellrc -i
        fi
        ;;
    bash)
        exec bash --rcfile /etc/projecthub.shellrc -i
        ;;
    fish)
        exec fish -i --init-command 'source /etc/projecthub.fish'
        ;;
esac
ENV=/etc/projecthub.shellrc
export ENV
exec /bin/sh -i
