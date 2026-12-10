set -eu

uid=$1 gid=$2 username=$3
home=/home/$username runtime=/run/user/$uid
shell=/bin/sh
[ ! -x /bin/bash ] || shell=/bin/bash
export uid gid username home shell

marker=/etc/.projecthub-bootstrapped
previous_uid= previous_gid= previous_user=
if [ -f "$marker" ]; then
    IFS=: read -r previous_uid previous_gid previous_user < "$marker" || :
    if [ "$previous_uid:$previous_gid:$previous_user" = "$uid:$gid:$username" ]; then
        exit 0
    fi
    # Faz 1 wrote an empty marker. Confirm the account before upgrading it.
    if [ ! -s "$marker" ] && awk -F: '$1 == ENVIRON["username"] && $3 == ENVIRON["uid"] && $4 == ENVIRON["gid"] && $6 == ENVIRON["home"] {found=1} END {exit !found}' /etc/passwd; then
        printf '%s:%s:%s\n' "$uid" "$gid" "$username" > "$marker"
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

if command -v sudo >/dev/null 2>&1; then
    mkdir -p /etc/sudoers.d
    (umask 077; printf '%s ALL=(ALL) NOPASSWD:ALL\n' "$username" > /etc/sudoers.d/99-projecthub)
    chmod 0440 /etc/sudoers.d/99-projecthub
fi

cat > /etc/projecthub.bashrc <<'BASHRC'
if [ -r ~/.bashrc ]; then
    . ~/.bashrc
fi
PS1="[phub:$PHUB_PROJECT] ${PS1:-\\u@\\h:\\w\\$ }"
BASHRC

printf '%s:%s:%s\n' "$uid" "$gid" "$username" > "$marker"
