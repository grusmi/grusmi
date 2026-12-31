#!/bin/sh
set -eu

folder='@FOLDER@'
access='u:grusmi:@RIGHTS@,u:@OWNER@:rwX'
inherited='d:u::rwx,d:u:grusmi:@RIGHTS@,d:u:@OWNER@:rwX'

fail() {
    printf 'share.sh: %s\n' "$1" >&2
    exit 1
}

me=$(id -u)
[ "$me" != 0 ] || fail 'run it as the owner of the folder, without sudo'
for tool in getfacl setfacl; do
    command -v "$tool" >/dev/null || fail "$tool is not installed"
done
[ -d "$folder" ] && [ "$(readlink -f -- "$folder")" = "$folder" ] ||
    fail "$folder is not a folder or goes through a link"

find "$folder" -uid "$me" ! -type l -exec sh -c '
    for path; do
        case $(getfacl -cp -- "$path") in
            *"#effective"*)
                getfacl -cp -- "$path" |
                    sed "s/^\(.*:\)...[[:space:]]*#effective:\(...\)$/\1\2/" |
                    setfacl --set-file=- -- "$path"
                ;;
        esac
    done' sh {} +
find "$folder" -uid "$me" -type d -exec sh -c '
    access=$1
    inherited=$2
    shift 2
    for path; do
        closed=
        [ -n "$(getfacl -cdp -- "$path")" ] || closed=,d:g::---,d:o::---
        setfacl -m "$access,$inherited$closed" -- "$path"
    done' sh "$access" "$inherited" {} +
find "$folder" -uid "$me" ! -type d ! -type l -exec setfacl -m "$access" -- {} +
printf 'the user grusmi can use %s\n' "$folder"
