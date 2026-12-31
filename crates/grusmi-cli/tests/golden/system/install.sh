#!/bin/sh
set -eu
umask 022
PATH=/usr/sbin:/usr/bin:/sbin:/bin
LC_ALL=C
export PATH LC_ALL
unset CDPATH

daemon='/home/ana/it'\''s here/grusmid'
daemon_sha256=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
launcher='/home/ana/it'\''s here/grusmi-launcher'
launcher_sha256=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
unit_sha256=74c50151a634002d68f26db2dbd9a60baec8b15c35a589be3403e4ad3aba249f
configuration_sha256=3cdc7a2ba48b40176020bd8293329e67facf7a315bddf12dee276135b17be4e4
sysusers_sha256=cbda509a61477b05afffc143cf968c0482d6751da0d24a3bddd3b05f5f6715f7
tmpfiles_sha256=dafb5c7327b5598e48fc4e23cd3e3b48f1d487fd0fbf8c096c1c80cfe0723c4b
operators='ana bea'
credentials='openai'

oldest_systemd=250
patience=30
most_restarts=5
largest_mib=512
nobody=65534
bin=/usr/local/bin
units=/etc/systemd/system
drop_ins=$units/grusmid.service.d
configuration=/etc/grusmi/daemon.toml
state=/var/lib/grusmi
folders="$bin $units /etc/sysusers.d /etc/tmpfiles.d /srv /etc/grusmi /etc/grusmi/credentials /srv/grusmi /srv/grusmi/files $state"
pieces='grusmid grusmi-launcher grusmid.service sysusers.conf tmpfiles.conf'

can_label=
stage=
draft=
changing=
restarted=
absent=
placed=
left=

fail() {
    printf 'install.sh: %s\n' "$1" >&2
    exit 1
}

quoted() {
    printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

is_absent() {
    [ ! -e "$1" ] && [ ! -L "$1" ]
}

is_folder() {
    [ -d "$1" ] && [ ! -L "$1" ]
}

is_file() {
    [ -f "$1" ] && [ ! -L "$1" ]
}

members_of() {
    entry=$(getent group "$1") || return 0
    gid=$(printf '%s\n' "$entry" | cut -d : -f 3)
    {
        printf '%s\n' "$entry" | cut -d : -f 4 | tr ',' '\n'
        getent passwd | while IFS=: read -r person _ _ primary _; do
            [ "$primary" != "$gid" ] || printf '%s\n' "$person"
        done
    } | sed '/^$/d' | sort -u
}

is_private_group() {
    account=$(getent passwd "$2") || return 1
    [ "$(printf '%s\n' "$account" | cut -d : -f 4)" = "$1" ] &&
        [ "$(members_of "$1")" = "${account%%:*}" ]
}

has_acl() {
    case $(ls -ld -- "$1") in
        ??????????+*) return 0 ;;
        *) return 1 ;;
    esac
}

only_they_can_change() {
    [ ! -L "$1" ] || return 1
    facts=$(stat -c '%u %g %a' -- "$1") || return 1
    owner=${facts%% *}
    mode=${facts##* }
    group=${facts#* }
    group=${group% *}
    [ "$owner" = 0 ] || [ "$owner" = "$2" ] || return 1
    [ $((0$mode & 02)) = 0 ] || return 1
    [ $((0$mode & 020)) != 0 ] || return 0
    ! has_acl "$1" && { is_private_group "$group" 0 || is_private_group "$group" "$2"; }
}

is_shared_by_root() {
    [ -n "$(find "$1" -maxdepth 0 -type d -uid 0 -perm -1000)" ]
}

is_protected() {
    only_they_can_change "$1" "$2" || return 1
    above=$1
    while [ "$above" != / ]; do
        above=$(dirname -- "$above")
        only_they_can_change "$above" "$2" || is_shared_by_root "$above" || return 1
    done
}

nearest() {
    at=$(readlink -m -- "$1")
    while [ ! -e "$at" ]; do
        at=$(dirname -- "$at")
    done
    printf '%s\n' "$at"
}

read_without_links() {
    parent=$(dirname -- "$1")
    name=./$(basename -- "$1")
    cd -P -- "$parent" && [ "$(pwd -P)" = "$parent" ] && is_file "$name" &&
        dd if="$name" iflag=nofollow,nonblock,fullblock bs=1M count="$largest_mib" of="$2" status=none
}

take() {
    (read_without_links "$1" "$stage/$3") ||
        fail "$1 is missing, is not a regular file or goes through a link"
    [ "$(sha256sum <"$stage/$3" | cut -d ' ' -f 1)" = "$2" ] ||
        fail "$1 is not the file that was reviewed: write these files again with grusmi daemon system-files"
    chmod "$4" -- "$stage/$3"
}

target_of() {
    case $1 in
        grusmid | grusmi-launcher) printf '%s\n' "$bin/$1" ;;
        grusmid.service) printf '%s\n' "$units/$1" ;;
        sysusers.conf) printf '/etc/sysusers.d/grusmi.conf\n' ;;
        tmpfiles.conf) printf '/etc/tmpfiles.d/grusmi.conf\n' ;;
        daemon.toml) printf '%s\n' "$configuration" ;;
    esac
}

put() {
    draft=$(mktemp -- "$2.XXXXXX") && cp --preserve=mode,ownership,timestamps -- "$1" "$draft" &&
        mv -fT -- "$draft" "$2" && draft= && { [ -z "$can_label" ] || restorecon "$2"; }
}

stays() {
    left="$left
  $1"
}

restore_files() {
    for piece in $placed; do
        target=$(target_of "$piece")
        if [ -e "$stage/before/$piece" ]; then
            put "$stage/before/$piece" "$target" || stays "the new $target"
        else
            rm -f -- "$target" || stays "$target"
        fi
    done
}

restore_accounts() {
    for person in $(members_of grusmi-operators); do
        case " $members_before " in
            *" $person "*) ;;
            *) gpasswd -d "$person" grusmi-operators ;;
        esac
    done
    [ -n "$had_user" ] || ! getent passwd grusmi || userdel grusmi
    [ -n "$had_group" ] || ! getent group grusmi || groupdel grusmi
    [ -n "$had_operators" ] || ! getent group grusmi-operators || groupdel grusmi-operators
}

check_accounts() {
    [ -n "$had_user" ] || ! getent passwd grusmi || stays 'the user grusmi'
    [ -n "$had_group" ] || ! getent group grusmi || stays 'the group grusmi'
    if [ -z "$had_operators" ]; then
        ! getent group grusmi-operators || stays 'the group grusmi-operators'
    elif [ "$(members_of grusmi-operators | tr '\n' ' ')" != "$members_before" ]; then
        stays 'the new members of the group grusmi-operators'
    fi
}

restore_folders() {
    for folder in $absent; do
        if is_absent "$folder"; then
            continue
        elif [ "$folder" = "$state" ]; then
            rm -rf --one-file-system -- "$folder"
        else
            rmdir -- "$folder"
        fi || stays "$folder"
    done
    while read -r mode owner folder; do
        { chown "$owner" -- "$folder" && chmod "$mode" -- "$folder"; } || stays "the new owner or mode of $folder"
    done <"$stage/folders"
}

restore() {
    set +e
    trap '' HUP INT TERM
    printf 'install.sh: undoing what was done\n' >&2
    if [ -n "$restarted" ]; then
        systemctl stop grusmid.service
        [ -n "$was_enabled" ] || systemctl disable grusmid.service
    fi >/dev/null 2>&1
    restore_files
    restore_accounts >/dev/null 2>&1
    check_accounts >/dev/null
    restore_folders 2>/dev/null
    systemctl daemon-reload
    systemctl reset-failed grusmid.service 2>/dev/null
    if [ -n "$restarted" ] && [ -n "$was_running" ]; then
        systemctl restart grusmid.service || stays 'the service, which was running and does not start now'
        case " $absent " in
            *" $state "*) ;;
            *) printf 'install.sh: the new version used %s, which stays as it left it\n' "$state" >&2 ;;
        esac
    fi
    if [ -z "$left" ]; then
        printf 'install.sh: nothing was installed, and this machine is as it was\n' >&2
    else
        printf 'install.sh: nothing was installed, but these stay:%s\n' "$left" >&2
    fi
}

leave() {
    status=$?
    trap - EXIT
    [ -z "$draft" ] || rm -f -- "$draft"
    if [ "$status" != 0 ] && [ -n "$changing" ]; then
        restore
    fi
    [ -z "$stage" ] || rm -rf -- "$stage"
    exit "$status"
}

check_machine() {
    [ "$(id -u)" = 0 ] || fail 'it needs root: run it with sudo'
    for tool in dd find getent gpasswd groupdel install mktemp readlink setpriv sha256sum stat systemctl \
        systemd-sysusers systemd-tmpfiles userdel; do
        command -v "$tool" >/dev/null || fail "$tool is not installed"
    done
    ! command -v restorecon >/dev/null || can_label=yes
    systemd=$(systemctl --version | sed -n '1s/^systemd \([0-9][0-9]*\).*/\1/p')
    [ "${systemd:-0}" -ge "$oldest_systemd" ] || fail "it needs systemd $oldest_systemd or later"
    [ -d /run/systemd/system ] || fail 'systemd does not manage this machine'
}

check_package() {
    here=$(cd -P -- "$(dirname -- "$0")" && pwd -P)
    caller=${SUDO_UID:-0}
    case $caller in
        '' | *[!0-9]*) fail 'SUDO_UID is not a number' ;;
    esac
    is_protected "$here" "$caller" ||
        fail "another user can change $here or a folder above it: copy it to a folder of root and run it there"
    for file in install.sh uninstall.sh grusmid.service daemon.toml sysusers.d sysusers.d/grusmi.conf \
        tmpfiles.d tmpfiles.d/grusmi.conf; do
        [ -e "$here/$file" ] || [ -L "$here/$file" ] || fail "$here/$file is missing"
        [ ! -L "$here/$file" ] || fail "$here/$file is not a regular file, because it goes through a link"
        only_they_can_change "$here/$file" "$caller" ||
            fail "another user can change $here/$file: write these files again with grusmi daemon system-files"
    done
}

check_operators() {
    for name in $operators; do
        [ "$name" != grusmi ] || fail 'grusmi cannot be an operator: it is the user of the service'
        uid=$(id -u -- "$name" 2>/dev/null) || fail "there is no user $name"
        [ "$uid" != 0 ] || fail "$name is root, which is always an operator"
        [ "$uid" != "$nobody" ] || fail "$name cannot be an operator: its uid stands for every unknown user"
    done
}

check_places() {
    for folder in "$bin" "$units" /etc/sysusers.d /etc/tmpfiles.d /srv /var/lib; do
        there=$(nearest "$folder")
        [ -d "$there" ] && is_protected "$there" 0 || fail "a user other than root can change $folder"
    done
    for piece in $pieces; do
        target=$(target_of "$piece")
        is_absent "$target" || is_file "$target" || fail "$target is not a regular file"
    done
    for folder in /etc/grusmi /etc/grusmi/credentials /srv/grusmi "$drop_ins"; do
        is_absent "$folder" || { is_folder "$folder" && is_protected "$(readlink -f -- "$folder")" 0; } ||
            fail "$folder is not a folder that only root can change"
    done
    is_absent /srv/grusmi/files || is_folder /srv/grusmi/files || fail '/srv/grusmi/files is not a folder'
    is_absent "$configuration" || { is_file "$configuration" && is_protected "$configuration" 0; } ||
        fail "$configuration is not a file that only root can change"
    if account=$(getent passwd grusmi); then
        own=$(printf '%s\n' "$account" | cut -d : -f 3)
        [ "$own" != 0 ] && [ "$(printf '%s\n' "$account" | cut -d : -f 6)" = "$state" ] ||
            fail 'there is already a user grusmi, and it is not the one of this service'
    else
        own=0
    fi
    is_absent "$state" || { is_folder "$state" && [ -n "$(find "$state" -maxdepth 0 \( -uid 0 -o -uid "$own" \))" ]; } ||
        fail "$state is not a folder of the user grusmi"
}

check_credentials() {
    missing=
    for name in $credentials; do
        is_file "/etc/grusmi/credentials/$name.cred" || missing="$missing $name"
    done
    if [ -n "$missing" ]; then
        printf 'create first, as root, what these commands ask for:\n' >&2
        printf '  install -d -m 0700 /etc/grusmi /etc/grusmi/credentials\n' >&2
        for name in $missing; do
            printf '  systemd-creds encrypt --name=%s - /etc/grusmi/credentials/%s.cred\n' "$name" "$name" >&2
        done
        fail "without these credentials the service cannot start:$missing"
    fi
    for name in $credentials; do
        file=/etc/grusmi/credentials/$name.cred
        systemd-creds decrypt --name="$name" "$file" - >/dev/null 2>"$stage/problem" ||
            fail "the credential $file cannot be read, so create it again with --name=$name: $(tail -n 1 "$stage/problem")"
    done
}

take_package() {
    mkdir "$stage/before"
    chmod 0700 "$stage/before"
    take "$daemon" "$daemon_sha256" grusmid 0755
    take "$launcher" "$launcher_sha256" grusmi-launcher 0755
    take "$here/grusmid.service" "$unit_sha256" grusmid.service 0644
    take "$here/daemon.toml" "$configuration_sha256" daemon.toml 0644
    take "$here/sysusers.d/grusmi.conf" "$sysusers_sha256" sysusers.conf 0644
    take "$here/tmpfiles.d/grusmi.conf" "$tmpfiles_sha256" tmpfiles.conf 0644
}

as_the_service() {
    if getent passwd grusmi >/dev/null; then
        setpriv --reuid=grusmi --regid=grusmi --init-groups --no-new-privs "$1" "$2" "$3" ${4:+"$4"}
    else
        setpriv --reuid="$nobody" --regid="$nobody" --clear-groups --no-new-privs "$1" "$2" "$3" ${4:+"$4"}
    fi
}

check_configuration() {
    read_from=$stage/daemon.toml
    if ! is_absent "$configuration"; then
        read_from=$configuration
        if ! getent passwd grusmi >/dev/null; then
            read_from=$stage/existing.toml
            install -m 0644 -- "$configuration" "$read_from"
        fi
    fi
    report=$(as_the_service "$stage/grusmid" --check-config --config "$read_from" 2>"$stage/problem") ||
        fail "the new grusmid does not run here or does not accept $configuration: $(tail -n 3 "$stage/problem")"
    loaded=$(find "$drop_ins" -name '*.conf' -exec sed -n 's/^\(Load\|Set\)Credential\(Encrypted\)\{0,1\}=\([^:]*\).*/\3/p' {} + \
        2>/dev/null | tr '\n' ' ' || :)
    lost=
    for name in $(printf '%s\n' "$report" | grep -o '"credential":"[^"]*"' | cut -d '"' -f 4 || :); do
        case " $credentials $loaded " in
            *" $name "*) ;;
            *) lost="$lost $name" ;;
        esac
    done
    [ -z "$lost" ] ||
        fail "$configuration uses the credential$lost, which this package does not load: write these files again with$(printf ' --credential %s' $credentials $lost)"
}

remember() {
    had_user=$(getent passwd grusmi || :)
    had_group=$(getent group grusmi || :)
    had_operators=$(getent group grusmi-operators || :)
    members_before=$(members_of grusmi-operators | tr '\n' ' ')
    case $(systemctl is-active grusmid.service || :) in
        active | activating | reloading) was_running=yes ;;
        *) was_running= ;;
    esac
    was_enabled=
    ! systemctl is-enabled --quiet grusmid.service 2>/dev/null || was_enabled=yes
    : >"$stage/folders"
    for folder in $folders; do
        if is_absent "$folder"; then
            absent="$folder $absent"
        else
            case $folder in
                *grusmi*) stat -c '%a %u:%g %n' -- "$folder" >>"$stage/folders" ;;
            esac
        fi
    done
    ! is_absent "$configuration" || pieces="$pieces daemon.toml"
    for piece in $pieces; do
        target=$(target_of "$piece")
        is_absent "$target" || cp --preserve=mode,ownership,timestamps -- "$target" "$stage/before/$piece"
    done
}

install_files() {
    for folder in $folders; do
        case $folder in
            /srv/grusmi/files | "$state") ;;
            *) [ -d "$folder" ] || install -d -m 0755 -- "$(readlink -m -- "$folder")" ;;
        esac
    done
    [ -z "$can_label" ] || restorecon /etc/sysusers.d /etc/tmpfiles.d
    for piece in $pieces; do
        placed="$placed $piece"
        put "$stage/$piece" "$(target_of "$piece")"
    done
    systemd-sysusers /etc/sysusers.d/grusmi.conf
    systemd-tmpfiles --create /etc/tmpfiles.d/grusmi.conf
    if [ -n "$can_label" ]; then
        restorecon /etc/grusmi /srv/grusmi /srv/grusmi/files
        restorecon -R /etc/grusmi/credentials
    fi
}

not_started() {
    journalctl -u grusmid.service -n 10 --no-pager -o cat >&2 || :
    fail 'grusmid does not answer: its last lines are above, and the rest is in journalctl -u grusmid'
}

answers() {
    systemctl is-active --quiet grusmid.service && [ -S /run/grusmi/grusmi-api.sock ] &&
        as_the_service "$bin/grusmid" --check-socket /run/grusmi/grusmi.sock 2>/dev/null
}

start_service() {
    systemctl daemon-reload
    systemctl reset-failed grusmid.service 2>/dev/null || :
    restarted=yes
    systemctl restart grusmid.service || not_started
    waited=0
    until answers; do
        [ "$waited" -lt "$patience" ] || not_started
        [ "$(systemctl show -p NRestarts --value grusmid.service)" -lt "$most_restarts" ] || not_started
        waited=$((waited + 1))
        sleep 1
    done
    systemctl enable grusmid.service || fail 'the service cannot be enabled'
}

tell() {
    printf 'grusmid is running as the user grusmi, and starts with the machine\n'
    case " $placed " in
        *' daemon.toml '*) ;;
        *) printf 'kept %s as it was\n' "$configuration" ;;
    esac
    members=$(members_of grusmi-operators | grep -vx grusmi || :)
    printf 'operators: root %s\n' "$(printf '%s' "$members" | tr '\n' ' ')"
    listed=$(getent group grusmi-operators | cut -d : -f 4)
    for name in $members; do
        case " $operators " in
            *" $name "*) continue ;;
        esac
        case ",$listed," in
            *",$name,"*) way="sudo gpasswd -d $name grusmi-operators" ;;
            *) way="sudo usermod -g <another group> $name" ;;
        esac
        printf '%s was an operator before and still is; to remove it: %s\n' "$name" "$way"
    done
    printf 'an operator who was just added has to log in again before using grusmi\n'
    printf 'then check it with: grusmi doctor\n'
    printf 'to undo it: sudo sh %s\n' "$(quoted "$here/uninstall.sh")"
}

main() {
    trap leave EXIT
    trap 'exit 1' HUP INT TERM
    check_machine
    check_package
    check_operators
    check_places
    stage=$(mktemp -d /var/lib/grusmi-install.XXXXXX)
    chmod 0711 "$stage"
    take_package
    check_credentials
    check_configuration
    remember
    changing=yes
    install_files
    start_service
    changing=
    tell
}

main
