#!/bin/sh
# PID 1 for environments with lifecycle tasks. Task arguments stay positional.
set -u
gate=$1
ros_exec=$2
stop_script=$3
shift 3
state=/run/phub-tasks/status
mkdir -m 700 "$state" || exit 1
schedulers=

pause() {
    sleep "$1" &
    wait "$!"
}

report() {
    printf '%s\n' "$2" > "$state/$1.tmp" && mv -f "$state/$1.tmp" "$state/$1"
}

uptime_seconds() {
    IFS=' ' read -r uptime _ < /proc/uptime || return
    printf '%s\n' "${uptime%%.*}"
}

run_task() {
    name=$1 trigger=$2 command=$3
    report "$name" running
    printf 'ProjectHub task %s started\n' "$name" >&2
    /bin/sh -c "$ros_exec" phub /bin/sh -c "$command"
    code=$?
    printf 'ProjectHub task %s exited with %s\n' "$name" "$code" >&2
    if [ "$trigger" = start ]; then
        report "$name" "exited ($code)"
    else
        report "$name" "waiting (last exit $code)"
    fi
}

schedule() {
    name=$1 trigger=$2 timing=$3 zone=$4 command=$5 fingerprint=$6
    report "$name" waiting
    if [ "$trigger" = every ]; then
        started=$(uptime_seconds) || return
        next=$(( started + timing ))
        while :; do
            now=$(uptime_seconds) || return
            if [ "$next" -gt "$now" ]; then
                sleep "$(( next - now ))" || return
            fi
            run_task "$name" "$trigger" "$command"
            now=$(uptime_seconds) || return
            next=$(( started + ((now - started) / timing + 1) * timing ))
        done
    else
        clock_state="$HOME/.local/state/projecthub/task-clock"
        (umask 077; mkdir -p "$clock_state") || {
            report "$name" "could not persist schedule"
            return
        }
        stamp_file="$clock_state/$fingerprint"
        last=
        if [ -f "$stamp_file" ]; then
            IFS= read -r last < "$stamp_file" || :
        fi
        while :; do
            stamp=$(TZ=":/run/phub-zoneinfo/$zone" date '+%Y-%m-%d %H:%M') || return
            clock=${stamp##* }
            slot=${stamp% *}
            if [ "$trigger" = hourly ]; then
                slot="$slot ${clock%:*}"
                clock=${clock##*:}
            fi
            if [ "$clock" = "$timing" ] && [ "$slot" != "$last" ]; then
                last=$slot
                if (umask 077; printf '%s\n' "$slot" > "$stamp_file.tmp") &&
                    mv -f "$stamp_file.tmp" "$stamp_file"; then
                    run_task "$name" "$trigger" "$command"
                else
                    report "$name" "could not persist schedule"
                fi
            fi
            sleep 5
        done
    fi
}

launch() {
    field=0
    for value do
        case "$field" in
            0) task_name=$value ;;
            1) task_trigger=$value ;;
            2) task_time=$value ;;
            3) task_zone=$value ;;
            4) task_command=$value ;;
            5)
                case "$task_trigger" in
                    start) run_task "$task_name" "$task_trigger" "$task_command" & ;;
                    every|daily|hourly)
                        schedule "$task_name" "$task_trigger" "$task_time" "$task_zone" "$task_command" "$value" &
                        schedulers="$schedulers $!"
                        ;;
                    stop) report "$task_name" "on stop" ;;
                esac
                ;;
        esac
        field=$(( (field + 1) % 6 ))
    done
}

shutdown() {
    trap '' TERM INT
    for worker in $schedulers; do
        kill "$worker" 2>/dev/null || :
    done
    if [ -f "$gate" ] && [ -n "$stop_script" ]; then
        /bin/sh -c "$stop_script" phub-stop "$ros_exec"
    fi
    exit 0
}

trap shutdown TERM INT
while [ ! -f "$gate" ]; do
    pause 1
done
launch "$@"
while :; do
    pause 3600
done
