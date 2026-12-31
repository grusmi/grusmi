#!/bin/sh
set -eu

folder='@FOLDER@'
access='u:grusmi,u:@OWNER@'
inherited='d:u:grusmi,d:u:@OWNER@'

fail() {
    printf 'unshare.sh: %s\n' "$1" >&2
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
    access=$1
    inherited=$2
    shift 2
    named="^\(user\|group\):[^:]"
    for path; do
        case $(getfacl -cp -- "$path") in
            *"#effective"*)
                getfacl -cp -- "$path" |
                    sed "s/^\(.*:\)...[[:space:]]*#effective:\(...\)$/\1\2/" |
                    setfacl --set-file=- -- "$path"
                ;;
        esac
        gone=$access
        [ ! -d "$path" ] || gone=$access,$inherited
        setfacl -x "$gone" -- "$path"
        getfacl -cap -- "$path" | grep -q "$named" || setfacl -x m -- "$path"
        [ -d "$path" ] || continue
        case $(getfacl -cdp -- "$path" | sed "/^mask::/d" | tr "\n" " ") in
            "" | " ") ;;
            "user::rwx group::--- other::--- "*) setfacl -k -- "$path" ;;
            *) getfacl -cdp -- "$path" | grep -q "$named" || setfacl -x d:m -- "$path" ;;
        esac
    done' sh "$access" "$inherited" {} +

remains=$(find "$folder" ! -uid "$me" ! -type l -exec sh -c '
    for path; do
        case $(stat -c %U -- "$path") in
            grusmi) printf "  %s\n" "$path" ;;
            *) ! getfacl -cp -- "$path" | grep -q "^\(default:\)\{0,1\}user:grusmi:" ||
                printf "  %s, of the user %s\n" "$path" "$(stat -c %U -- "$path")" ;;
        esac
    done' sh {} +) || fail "some folders inside $folder cannot be read, so grusmi may still have access to them"
if [ -z "$remains" ]; then
    printf 'the user grusmi can no longer use %s\n' "$folder"
    exit 0
fi
printf 'the user grusmi still has access to these, because they are not yours:\n%s\n' "$remains"
printf 'to take them back, run these three:\n'
printf '  sudo chown -R -h --from=grusmi @OWNER@: -- %s\n' "$folder"
printf '  sudo setfacl -R -P -x u:grusmi,d:u:grusmi -- %s\n' "$folder"
printf '  sh %s\n' "$0"
exit 1
