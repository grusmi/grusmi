set -euo pipefail

bin=/opt/grusmi
control=/run/grusmi/grusmi.sock
api=/run/grusmi/grusmi-api.sock
code=0
output=

fail() {
    printf 'FAILED: %s\n--- last output (exit %s)\n%s\n' "$1" "$code" "$output" >&2
    exit 1
}

step() {
    printf '== %s\n' "$1"
}

as() {
    local user=$1
    shift
    setpriv --reuid "$user" --regid "$user" --init-groups env -i \
        HOME="/home/$user" PATH="$bin:/usr/bin:/usr/sbin" "$@"
}

try() {
    code=0
    output=$("$@" 2>&1) || code=$?
}

expect() {
    local wanted=$1
    shift
    try "$@"
    [ "$code" = "$wanted" ] || fail "expected exit $wanted from: $*"
}

says() {
    grep -qF -- "$1" <<<"$output" || fail "expected to read: $1"
}

never_says() {
    if grep -qF -- "$1" <<<"$output"; then
        fail "expected not to read: $1"
    fi
}

is() {
    [ "$1" = "$2" ] || fail "expected \`$2\` and found \`$1\`"
}

until_ready() {
    local tries=0
    until "$@" >/dev/null 2>&1; do
        tries=$((tries + 1))
        [ "$tries" -lt 150 ] || fail "it never happened: $*"
        sleep 0.1
    done
}

write_programs() {
    mkdir -p /programs
    printf 'Program hello\n\nSay hello, into greeting\nReturn greeting\n' >/programs/hello.grus
    printf 'Program other\n\nSay goodbye, into farewell\nReturn farewell\n' >/programs/other.grus
}

digest_of() {
    grep -oE '[0-9a-f]{64}' <<<"$output" | head -1
}

install_program() {
    local user=$1 file=$2
    expect 3 as "$user" grusmi program install "$file"
    expect 0 as "$user" grusmi program install "$file" --digest "$(digest_of)"
}

install_writer() {
    local user=$1 node=$2 path=$3
    printf 'Program writer\n\nSave "written by a program" to %s, using %s\nReturn "saved"\n' "$path" "$node" \
        >/programs/writer.grus
    install_program "$user" /programs/writer.grus
}

install_openai() {
    local user=$1
    as "$user" cp -r "$bin/openai" "/home/$user/openai"
    expect 3 as "$user" grusmi driver install "/home/$user/openai"
    expect 0 as "$user" grusmi driver install "/home/$user/openai" --digest "$(digest_of)"
    says 'driver openai approved'
}

drivers_alive() {
    grep -l '[g]rusmi-driver:' /proc/[0-9]*/cmdline 2>/dev/null | cut -d / -f 3
}

start_core() {
    python3 "$bin/core.py" 18080 "$1" &
    until_ready python3 -c 'import socket; socket.create_connection(("127.0.0.1", 18080))'
}

prepare_people() {
    useradd -u 1001 -m ana
    useradd -u 1002 -m agent
    as ana mkdir /home/ana/bin
    as ana cp "$bin/grusmi" "$bin/grusmid" "$bin/grusmi-launcher" /home/ana/bin/
}

generate() {
    local out=$1
    shift
    expect 0 as ana /home/ana/bin/grusmi daemon system-files --out "$out" --credential openai "$@"
}

installer() {
    SUDO_UID=1001 timeout 100 sh "$1/install.sh"
}

create_credential() {
    install -d -m 0700 /etc/grusmi /etc/grusmi/credentials
    printf 'top-secret-value' | systemd-creds encrypt --name="$1" - /etc/grusmi/credentials/openai.cred 2>/dev/null
}

unit=/etc/systemd/system/grusmid.service

snapshot() {
    find /etc /usr/local /srv /var/lib -ignore_readdir_race -xdev \( -path /var/lib/systemd -o -path /var/lib/dnf \) -prune -o \
        ! -name '*-' ! -name '.pwd.lock' ! -name '.updated' ! -name '*.sqlite-journal' -printf '%p %y %m %U:%G %l\n' | sort
    cat /etc/passwd /etc/group /etc/shadow /etc/gshadow
    sha256sum /etc/grusmi/daemon.toml "$unit" /usr/local/bin/grusmid 2>/dev/null || true
    systemctl is-enabled grusmid 2>&1 || true
}

unchanged() {
    snapshot >/tmp/after
    if ! grep -vxFf /tmp/before /tmp/after >/tmp/changes; then
        grep -vxFf /tmp/after /tmp/before >/tmp/changes || return 0
    fi
    fail "the machine changed: $(head -20 /tmp/changes)"
}

refuses() {
    local reason=$1
    shift
    snapshot >/tmp/before
    expect 1 "$@"
    says "$reason"
    unchanged
}
