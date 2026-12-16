#!/bin/sh
# PID 1 for environments with lifecycle tasks. Task arguments stay positional.
set -u
gate=$1
ros_exec=$2
stop_script=$3
shift 3
task_root=${PHUB_TASK_STATE_DIR:-/run/phub-tasks}
state=$task_root/status
done_dir=$task_root/done
if [ ! -d "$task_root" ]; then
    (umask 077; mkdir -p "$task_root") || exit 1
fi
mkdir -m 700 "$state" "$done_dir" || exit 1
supervisor_pid=$$
schedulers=
start_jobs=
start_seq=0
pause_pid=
in_pause=0
shutting_down=0
reap_flag=0

reap_starts() {
    reap_flag=0
    [ -n "$start_jobs" ] || return 0
    remaining=
    for job in $start_jobs; do
        seq=${job%%:*}
        pid=${job#*:}
        reaped=0
        if [ -e "$done_dir/$seq" ]; then
            reaped=1
        elif [ -r "/proc/$pid/stat" ]; then
            IFS= read -r proc_stat < "/proc/$pid/stat" 2>/dev/null || proc_stat=
            proc_stat=${proc_stat##*) }
            case "$proc_stat" in
                Z*|X*|x*) reaped=1 ;;
            esac
        fi
        if [ "$reaped" -eq 1 ]; then
            wait "$pid" 2>/dev/null || :
            rm -f "$done_dir/$seq"
        else
            remaining="$remaining $job"
        fi
    done
    start_jobs=${remaining# }
}

on_usr1() {
    reap_flag=1
    if [ -n "$pause_pid" ]; then
        kill "$pause_pid" 2>/dev/null || :
    fi
}

pause() {
    reap_starts
    [ "$reap_flag" -eq 0 ] || return 0
    in_pause=1
    sleep "$1" &
    pause_pid=$!
    in_pause=0
    if [ "$shutting_down" -eq 1 ]; then
        shutdown
    fi
    if [ "$reap_flag" -eq 0 ]; then
        wait "$pause_pid" 2>/dev/null || :
    fi
    if [ "$reap_flag" -ne 0 ]; then
        kill "$pause_pid" 2>/dev/null || :
        wait "$pause_pid" 2>/dev/null || :
    fi
    pause_pid=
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

sched_stop() {
    trap '' TERM INT
    sched_stopping=1
    if [ -n "$sched_sleep_pid" ]; then
        kill "$sched_sleep_pid" 2>/dev/null || :
        wait "$sched_sleep_pid" 2>/dev/null || :
        sched_sleep_pid=
        exit 0
    fi
}

sched_pause() {
    sched_stopping=0
    trap sched_stop TERM INT
    sleep "$1" &
    sched_sleep_pid=$!
    if [ "$sched_stopping" -eq 1 ]; then
        kill "$sched_sleep_pid" 2>/dev/null || :
        wait "$sched_sleep_pid" 2>/dev/null || :
        exit 0
    fi
    wait "$sched_sleep_pid" 2>/dev/null || :
    sched_sleep_pid=
    trap - TERM INT
}

schedule() {
    trap - TERM INT USR1
    sched_sleep_pid=
    sched_stopping=0
    name=$1 trigger=$2 timing=$3 zone=$4 command=$5 fingerprint=$6
    report "$name" waiting
    if [ "$trigger" = every ]; then
        started=$(uptime_seconds) || return
        next=$(( started + timing ))
        while :; do
            now=$(uptime_seconds) || return
            if [ "$next" -gt "$now" ]; then
                sched_pause "$(( next - now ))"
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
            sched_pause 5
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
                    start)
                        start_seq=$(( start_seq + 1 ))
                        (
                            trap - TERM INT USR1
                            run_task "$task_name" "$task_trigger" "$task_command"
                            : > "$done_dir/$start_seq" 2>/dev/null || :
                            kill -USR1 "$supervisor_pid" 2>/dev/null || :
                        ) &
                        start_jobs="$start_jobs $start_seq:$!"
                        ;;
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
    start_jobs=${start_jobs# }
}

shutdown() {
    trap '' TERM INT USR1
    shutting_down=1
    if [ "$in_pause" -eq 1 ] && [ -z "$pause_pid" ]; then
        return 0
    fi
    if [ -n "$pause_pid" ]; then
        kill "$pause_pid" 2>/dev/null || :
        wait "$pause_pid" 2>/dev/null || :
        pause_pid=
    fi
    for worker in $schedulers; do
        kill "$worker" 2>/dev/null || :
    done
    for worker in $schedulers; do
        wait "$worker" 2>/dev/null || :
    done
    if [ -f "$gate" ] && [ -n "$stop_script" ]; then
        /bin/sh -c "$stop_script" phub-stop "$ros_exec"
    fi
    exit 0
}

trap shutdown TERM INT
trap on_usr1 USR1
while [ ! -f "$gate" ]; do
    pause 1
done
launch "$@"
while :; do
    pause 3600
done
