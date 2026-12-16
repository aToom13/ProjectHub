set -eu
export HOME=/root USER=root LOGNAME=root PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

uid=$1 gid=$2 username=$3
home=/home/$username runtime=/run/user/$uid
shell=/bin/sh
[ ! -x /bin/bash ] || shell=/bin/bash
export uid gid username home shell

marker=/etc/.projecthub-bootstrapped
write_shell_file() {
    target=$1 mode=$2 content=$3
    if [ ! -L "$target" ] && [ -f "$target" ] &&
        [ "$(stat -c '%u:%g:%a' "$target")" = "0:0:${mode#0}" ] &&
        printf '%s\n' "$content" | cmp -s "$target" -; then
        return
    fi
    temp=$(mktemp "${target}.XXXXXX")
    if printf '%s\n' "$content" > "$temp" && chown 0:0 "$temp" &&
        chmod "$mode" "$temp" && mv -fT "$temp" "$target"; then
        return
    fi
    rm -f "$temp"
    return 1
}
mkdir -p /usr/local/lib/projecthub
write_shell_file /etc/projecthub.shellrc 0644 "$4"
write_shell_file /usr/local/lib/projecthub/phub 0755 "$5"
write_shell_file /usr/local/lib/projecthub/project-shell 0644 "$6"
write_shell_file /etc/projecthub.fish 0644 "$7"

# Podman may omit the guest hostname from /etc/hosts with host networking.
# Repair it here so existing containers also resolve their name after reopening.
hostname=$(uname -n 2>/dev/null) || hostname=
case "$hostname" in
    *[!a-z0-9_-]*|phub-) ;;
    phub-*)
        if [ -f /etc/hosts ] && [ ! -L /etc/hosts ] && [ -w /etc/hosts ] &&
            awk -v name="$hostname" '
                { sub(/#.*/, ""); for (i = 2; i <= NF; i++) if ($i == name) found = 1 }
                END { exit found ? 1 : 0 }
            ' /etc/hosts; then
            printf '\n127.0.1.1\t%s\n' "$hostname" >> /etc/hosts ||
                echo 'phub: Could not add the project hostname to /etc/hosts.' >&2
        fi
        ;;
esac

install_sudo() {
    if command -v apt-get >/dev/null 2>&1; then
        export DEBIAN_FRONTEND=noninteractive
        echo 'phub: Downloading APT package indexes for sudo' >&2
        apt-get -o APT::Status-Fd=2 -o APT::Update::Error-Mode=any -o Acquire::Retries=0 -o Acquire::http::Timeout=10 update >&2 || return 1
        echo 'phub: Installing sudo' >&2
        apt-get -o APT::Status-Fd=2 -o Acquire::Retries=0 -o Acquire::http::Timeout=10 install -y --no-install-recommends sudo >&2
    elif command -v apk >/dev/null 2>&1; then
        echo 'phub: Installing sudo' >&2
        apk add --no-cache --timeout 10 sudo >&2
    elif [ -f /etc/arch-release ] && command -v pacman >/dev/null 2>&1; then
        echo 'phub: Installing sudo' >&2
        pacman -Syu --needed --noconfirm sudo >&2
    elif command -v dnf >/dev/null 2>&1; then
        echo 'phub: Installing sudo' >&2
        dnf install -y --setopt=install_weak_deps=False sudo >&2
    else
        return 1
    fi
}

configure_root() {
    policy=/etc/projecthub.sudoers
    protected=/etc/.projecthub-root-protected
    hash= inherited=
    if [ "$8" = configured ]; then
        IFS= read -r hash || { echo 'Cannot read container root password policy.' >&2; return 1; }
        case "$hash" in
            '!'|'$6$rounds=100000$'*) ;;
            *) echo 'Invalid container root password policy.' >&2; return 1 ;;
        esac
    elif [ -f "$protected" ]; then
        # A restored container snapshot carries its original root authentication.
        hash=$(awk -F: '$1 == "root" {print $2; exit}' /etc/shadow)
        case "$hash" in
            '$6$rounds=100000$'*) inherited=yes ;;
            *) echo 'Invalid root password in protected snapshot.' >&2; return 1 ;;
        esac
    fi
    if [ "${10:-allow-root}" = no-root ]; then
        rm -f "$policy" /etc/sudoers.d/99-projecthub
        if [ -f /etc/sudoers ]; then
            staged=$(mktemp /etc/sudoers.phub.XXXXXX)
            if awk -v line="#include $policy" '$0 != line { print }' /etc/sudoers > "$staged" &&
                visudo -cqf "$staged" && mv -f "$staged" /etc/sudoers; then
                :
            else
                rm -f "$staged"
            fi
        fi
        return 0
    fi
    if [ "$hash" = '!' ] && [ -f "$protected" ]; then
        printf 'root:!\n' | chpasswd -e
        rm -f "$protected"
    fi
    needs_auth=false
    if [ -n "$hash" ] && [ "$hash" != '!' ]; then needs_auth=true; fi
    if ! command -v sudo >/dev/null 2>&1; then
        if [ "${9:-batch}" != interactive ] && ! "$needs_auth"; then
            return 0
        fi
        if ! install_sudo; then
            echo 'phub: Install sudo in the container image or check its package repositories to enable phub sudo.' >&2
            if "$needs_auth"; then return 1; fi
            return 0
        fi
    fi
    if [ -n "$hash" ] && [ "$hash" != '!' ]; then
        write_shell_file "$policy" 0440 "Defaults:$username authenticate,rootpw,!targetpw,!runaspw,!exempt_group,timestamp_timeout=0
$username ALL=(ALL:ALL) PASSWD: ALL"
        if [ "$(awk -F: '$1 == "root" {print $2; exit}' /etc/shadow)" != "$hash" ]; then
            printf 'root:%s\n' "$hash" | chpasswd -e
        fi
        touch "$protected"
        if [ -n "$inherited" ]; then printf '%s\n' "$hash"; fi
    else
        write_shell_file "$policy" 0440 "$username ALL=(ALL:ALL) NOPASSWD: ALL"
    fi
    # Last matching rules take precedence, including custom image-wide grants.
    directive="#include $policy"
    if [ "$(tail -n 1 /etc/sudoers)" != "$directive" ]; then
        staged=$(mktemp /etc/sudoers.phub.XXXXXX)
        cp -p /etc/sudoers "$staged"
        if awk -v line="$directive" '$0 != line { print } END { print line }' /etc/sudoers > "$staged" &&
            visudo -cqf "$staged" && mv -f "$staged" /etc/sudoers; then
            :
        else
            rm -f "$staged"
            echo 'Could not activate ProjectHub sudoers policy.' >&2
            return 1
        fi
    fi
    rm -f /etc/sudoers.d/99-projecthub
}

previous_uid= previous_gid= previous_user=
if [ -f "$marker" ]; then
    IFS=: read -r previous_uid previous_gid previous_user < "$marker" || :
    if [ "$previous_uid:$previous_gid:$previous_user" = "$uid:$gid:$username" ]; then
        configure_root "$@"
        exit 0
    fi
    # Faz 1 wrote an empty marker. Confirm the account before upgrading it.
    if [ ! -s "$marker" ] && awk -F: '$1 == ENVIRON["username"] && $3 == ENVIRON["uid"] && $4 == ENVIRON["gid"] && $6 == ENVIRON["home"] {found=1} END {exit !found}' /etc/passwd; then
        printf '%s:%s:%s\n' "$uid" "$gid" "$username" > "$marker"
        configure_root "$@"
        exit 0
    fi
    if [ ! -s "$marker" ]; then
        previous_uid=$(awk -F: '$1 == ENVIRON["username"] && $6 == ENVIRON["home"] {print $3; exit}' /etc/passwd)
        [ -z "$previous_uid" ] || previous_user=$username
    fi
fi

old=$(awk -F: '$3 == ENVIRON["uid"] {print $1; exit}' /etc/passwd)
rebind=
if [ "$previous_user" = "$username" ] && [ "$previous_uid" != "$uid" ]; then
    rebind=$previous_uid
fi
export rebind
if awk -F: '$1 == ENVIRON["username"] && $3 != ENVIRON["uid"] && $3 != ENVIRON["rebind"] {found=1} END {exit !found}' /etc/passwd; then
    printf 'Image account %s already has another UID; cannot assign UID %s.\n' "$username" "$uid" >&2
    exit 1
fi
export old

# Retain the original account in passwd until references in shadow/group are updated.
rewrite() {
    target=$1
    program=$2
    temp=$(mktemp "${target}.phub.XXXXXX")
    if mode=$(stat -L -c '%a' "$target") && owner=$(stat -L -c '%u:%g' "$target") &&
        awk -F: -v OFS=: "$program" "$target" > "$temp" &&
        chown "$owner" "$temp" &&
        chmod "$mode" "$temp" &&
        mv -f "$temp" "$target"; then
        return
    fi
    rm -f "$temp"
    return 1
}

rewrite /etc/group '
    {
        if ($3 == ENVIRON["gid"]) found=1
        if ($1 == "phubgroup") named=1
        if (ENVIRON["old"] != "" && ENVIRON["old"] != ENVIRON["username"]) {
            n=split($4, members, ",")
            for (i=1; i<=n; i++) {
                if (members[i] == ENVIRON["old"]) members[i]=ENVIRON["username"]
            }
            if (n) {
                $4=members[1]
                for (i=2; i<=n; i++) $4=$4 "," members[i]
            }
        }
        print
    }
    END {
        if (!found) print (named ? "phubgroup-" ENVIRON["gid"] : "phubgroup"), "x", ENVIRON["gid"], ""
    }'

if [ -f /etc/shadow ]; then
    rewrite /etc/shadow '
        $1 == ENVIRON["username"] { target=$0; next }
        $1 == ENVIRON["old"] { $1=ENVIRON["username"]; previous=$0; next }
        { print }
        END {
            if (target != "") print target
            else if (previous != "") print previous
            else print ENVIRON["username"], "!", "0", "0", "99999", "7", "", "", ""
        }'
fi

rewrite /etc/passwd '
    ENVIRON["rebind"] != "" && $1 == ENVIRON["username"] && $3 == ENVIRON["rebind"] { next }
    $3 == ENVIRON["uid"] {
        $1=ENVIRON["username"]; $4=ENVIRON["gid"]; $6=ENVIRON["home"]; found=1
    }
    { print }
    END {
        if (!found) print ENVIRON["username"], "x", ENVIRON["uid"], ENVIRON["gid"], "", ENVIRON["home"], ENVIRON["shell"]
    }'

mkdir -p "$home" "$runtime"
chown "$uid:$gid" "$home" "$runtime"
chmod 0700 "$runtime"

configure_root "$@"
printf '%s:%s:%s\n' "$uid" "$gid" "$username" > "$marker"
