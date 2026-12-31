#!/bin/sh
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
LC_ALL=C
export PATH LC_ALL

unit=/etc/systemd/system/grusmid.service
drop_ins=/etc/systemd/system/grusmid.service.d
state=/var/lib/grusmi

fail() {
    printf 'uninstall.sh: %s\n' "$1" >&2
    exit 1
}

uid_of_the_service() {
    getent passwd grusmi | while IFS=: read -r _ _ uid _ _ home _; do
        [ "$home" != "$state" ] || printf '%s\n' "$uid"
    done
}

running_as() {
    for process in /proc/[0-9]*; do
        [ "$(stat -c %u -- "$process" 2>/dev/null)" != "$1" ] || printf ' %s' "${process#/proc/}"
    done
}

check_drop_ins() {
    find "$drop_ins" -mindepth 1 -maxdepth 1 2>/dev/null | while IFS= read -r found; do
        case ${found##*/} in
            folder-*.conf)
                fail "a folder is still shared: its owner runs its unshare.sh, then delete $found and try again"
                ;;
            *) fail "$found was not written by grusmi: move it or delete it, and try again" ;;
        esac
    done
}

check_groups() {
    for group in grusmi grusmi-operators; do
        gid=$(getent group "$group" | cut -d : -f 3)
        [ -n "$gid" ] || continue
        getent passwd | while IFS=: read -r name _ _ primary _; do
            [ "$primary" != "$gid" ] || [ "$name" = grusmi ] ||
                fail "$group is the main group of $name: change it with sudo usermod -g <another group> $name, and try again"
        done
    done
}

purge=
[ "$#" -le 1 ] || fail 'the only option is --purge'
case ${1:-} in
    '') ;;
    --purge) purge=yes ;;
    *) fail 'the only option is --purge' ;;
esac
[ "$(id -u)" = 0 ] || fail 'it needs root: run it with sudo'
uid=$(uid_of_the_service)

if [ -n "$purge" ]; then
    check_drop_ins
    check_groups
fi

if [ -e "$unit" ]; then
    systemctl disable --now grusmid.service
else
    systemctl stop grusmid.service 2>/dev/null || :
fi
if [ -n "$purge" ] && [ -n "$uid" ]; then
    running=$(running_as "$uid")
    [ -z "$running" ] ||
        fail "the service is stopped and nothing was deleted, because these processes still run as grusmi:$running"
fi

rm -f -- "$unit" /etc/sysusers.d/grusmi.conf /etc/tmpfiles.d/grusmi.conf \
    /usr/local/bin/grusmid /usr/local/bin/grusmi-launcher
systemctl daemon-reload
systemctl reset-failed grusmid.service 2>/dev/null || :
printf 'the service, its binaries and its files in /etc/sysusers.d and /etc/tmpfiles.d are gone\n'

if [ -z "$purge" ]; then
    printf 'kept: /var/lib/grusmi (jobs and programs), /etc/grusmi (configuration and credentials),\n'
    printf '  /srv/grusmi (files), /etc/systemd/system/grusmid.service.d (shared folders),\n'
    printf '  the user grusmi and the group grusmi-operators\n'
    printf 'if a folder was shared, run its unshare.sh first; then delete all of the above with:\n'
    printf '  sudo sh uninstall.sh --purge\n'
    exit 0
fi

left=
for folder in "$drop_ins" /etc/grusmi "$state" /srv/grusmi; do
    rm -rf --one-file-system -- "$folder" || left="$left $folder"
done
[ -z "$left" ] || fail "these could not be deleted, and the accounts are as they were:$left"
systemctl daemon-reload
if getent group grusmi-operators >/dev/null; then
    groupdel grusmi-operators
fi
printf 'the state, the configuration, the files and the group grusmi-operators are gone too\n'
if [ -n "$uid" ]; then
    usermod --lock --shell /usr/sbin/nologin grusmi
    printf 'the user grusmi is locked and not deleted, because a new account could get its uid %s\n' "$uid"
    printf 'and with it the files that programs left in the folders that were shared\n'
    printf 'to delete it, look for them in every disk with: sudo find / -xdev -uid %s\n' "$uid"
    printf 'and when there are none, run: sudo userdel grusmi\n'
fi
