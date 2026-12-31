#!/bin/bash
. /opt/grusmi/common.sh

groupadd -g 970 grusmi-operators
useradd -u 990 -M -d /var/lib/grusmi -s /sbin/nologin -G grusmi-operators grusmi
useradd -u 1001 -m -G grusmi-operators ana
useradd -u 1002 -m agent
install -d -o grusmi -g grusmi -m 0700 /var/lib/grusmi
install -d -o grusmi -g grusmi -m 0755 /run/grusmi
install -d -m 0755 /etc/grusmi /data
install -d -o ana -g ana -m 0755 /data/ana
install -d -o ana -g ana -m 0700 /data/ana/notes
write_programs
start_core /tmp/seen

configure() {
    cat >/etc/grusmi/daemon.toml
    cat >>/etc/grusmi/daemon.toml <<'TOML'

[users.cli]
capabilities = ["tool:*", "resource:*"]
profile = "guarded"

[profiles.guarded]
[[profiles.guarded.rules]]
name = "ask-writes"
op = "notes.write"
action = "ask"
timeout = "10m"

[[nodes]]
name = "fake"
driver = "openai"
class = "core"
max_confidentiality = "confidential"
[nodes.settings]
base_url = "http://127.0.0.1:18080/v1"
model = "fake"
[nodes.core]
TOML
}

daemon=
stop_daemon() {
    if [ -n "$daemon" ]; then
        kill "$daemon"
        wait "$daemon" || true
        daemon=
    fi
}

start_daemon() {
    stop_daemon
    setpriv --reuid grusmi --regid grusmi --init-groups env -i HOME=/var/lib/grusmi PATH=/usr/bin \
        prlimit --nofile=512 "$bin/grusmid" --config /etc/grusmi/daemon.toml --state-dir /var/lib/grusmi \
        --socket "$control" --api-socket "$api" >>/tmp/daemon.log 2>&1 &
    daemon=$!
    until_ready test -S "$api"
}

mode_of() {
    stat -c '%a %U %G' "$1"
}

step 'a group of operators: linux and the daemon agree'
configure <<<$'[operators]\ngroup = "grusmi-operators"'
start_daemon
is "$(mode_of "$control")" '660 grusmi grusmi-operators'
is "$(mode_of "$api")" '666 grusmi grusmi'
is "$(mode_of /var/lib/grusmi)" '700 grusmi grusmi'
for command in 'ps' 'inbox' 'program install /programs/hello.grus --digest 00'; do
    expect 3 as agent grusmi $command
    says 'E_SOCKET_DENIED'
    says 'ask an operator'
done
expect 2 as agent ls /var/lib/grusmi
says 'Permission denied'
expect 0 as ana grusmi ps

step 'the daemon itself is not an operator'
expect 3 as grusmi "$bin/grusmi" ps
says 'uid 990 is not an operator'

step 'an operator installs, runs, approves and allows'
expect 3 as agent grusmi driver install "$bin/openai"
says 'E_SOCKET_DENIED'
install_openai ana
install_program ana /programs/hello.grus
install_program ana /programs/other.grus
expect 0 as ana grusmi run hello
says 'finished'
expect 0 as ana grusmi program allow hello --uid 1002
expect 0 as ana grusmi program allow hello --uid 1001
expect 0 as ana grusmi program allow hello --exe "$bin/api"
says 'this daemon cannot see which executable uid 1001 runs'

step 'an agent launches what it was allowed and nothing else'
expect 0 as ana api "$api" launch hello same-id
ana_job=$output
expect 0 as agent api "$api" launch hello same-id
agent_job=$output
[ "$ana_job" != "$agent_job" ] || fail 'two uids shared one request id'
expect 0 as agent api "$api" wait "$agent_job"
says 'JOB_STATE_DONE'
expect 1 as agent api "$api" status "$ana_job"
says 'NotFound'
expect 1 as agent api "$api" launch other ''
says 'client uid 1002 is not allowed to describe'
expect 1 as nobody api "$api" launch hello ''
says 'PermissionDenied'

step 'removing a person from the group applies to the next connection'
still_in_the_group() {
    setpriv --reuid ana --regid ana --groups 970 env -i HOME=/home/ana "$bin/grusmi" ps
}
expect 0 still_in_the_group
gpasswd -d ana grusmi-operators >/dev/null
expect 3 still_in_the_group
says 'uid 1001 is not an operator'
gpasswd -a ana grusmi-operators >/dev/null
expect 0 still_in_the_group

step 'a list of uids: only the daemon decides, before reading'
configure <<<$'[operators]\nuids = [1001]'
start_daemon
is "$(mode_of "$control")" '666 grusmi grusmi'
expect 0 as agent python3 "$bin/raw.py" "$control" ''
refusal=$output
says 'uid 1002 is not an operator of this grusmid, so it cannot approve, install or control jobs'
is "$(wc -l <<<"$refusal")" 1
for sent in '{"jsonrpc":"2.0","id":1,"method":"ps"}' '{ broken' '{"jsonrpc":"2.0","id":2,"method":"inbox"}'; do
    expect 0 as agent python3 "$bin/raw.py" "$control" "$sent"$'\n'
    is "$output" "$refusal"
done
expect 3 as agent grusmi inbox
says 'E_SOCKET_DENIED'
expect 0 as nobody python3 "$bin/raw.py" "$control" ''
says 'uid 65534 is not an operator'
expect 0 as ana grusmi ps
expect 0 "$bin/grusmi" --socket "$control" ps
is "$(grep -c '"event":"refused".*"uid":1002' /var/lib/grusmi/drivers/audit.jsonl)" 1

step 'other uids cannot lock the operators out of the daemon'
cat >/tmp/hold.py <<'PY'
import socket
import sys
import time

held = []
for _ in range(600):
    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    client.connect(sys.argv[1])
    held.append(client)
print("held", flush=True)
time.sleep(60)
PY
holders=
for uid in 1002 5001 5002 5003 5004 5005; do
    setpriv --reuid "$uid" --regid "$uid" --clear-groups python3 /tmp/hold.py "$api" >"/tmp/held.$uid" &
    holders="$holders $!"
done
for uid in 1002 5001 5002 5003 5004 5005; do
    until_ready grep -q held "/tmp/held.$uid"
done
an_operator_is_served() {
    timeout 10 setpriv --reuid ana --regid ana --init-groups env -i HOME=/home/ana "$bin/grusmi" ps
}
expect 0 an_operator_is_served
kill $holders
until_ready as ana api "$api" status "$ana_job"
expect 0 as agent api "$api" subscribe 400
is "$output" '16 open, ResourceExhausted'
expect 0 setpriv --reuid 5001 --regid 5001 --clear-groups "$bin/api" "$api" subscribe 400
is "$output" '0 open, PermissionDenied'
cat >/tmp/knock.py <<'PY'
import socket
import sys
import time

end = time.time() + 6
while time.time() < end:
    try:
        socket.socket(socket.AF_UNIX, socket.SOCK_STREAM).connect(sys.argv[1])
    except OSError:
        time.sleep(0.01)
PY
holders=
for uid in 1002 5001 5002; do
    setpriv --reuid "$uid" --regid "$uid" --clear-groups python3 /tmp/knock.py "$control" &
    holders="$holders $!"
done
for _ in 1 2 3 4 5; do
    expect 0 an_operator_is_served
done
wait $holders
until_ready as ana api "$api" status "$ana_job"

step 'a folder of a person is shared without giving more than it'
groupadd -g 1500 team
usermod -a -G team agent
chmod 0755 /data/ana/notes
as ana sh -c 'umask 022; cd /data/ana/notes; for file in note narrow sealed; do echo mine >$file.txt; done; chmod 600 narrow.txt; chmod 400 sealed.txt; echo mine >limited.txt; setfacl -m u:agent:rw limited.txt; chmod 600 limited.txt; echo secret >/data/ana/secret.txt; chmod 600 /data/ana/secret.txt'
install -d -o ana -g team -m 2750 /data/ana/notes/team
install -o ana -g ana -m 0640 /dev/null /data/ana/notes/team/plan.txt
expect 1 as agent cat /data/ana/notes/team/plan.txt
expect 0 as ana grusmi daemon share /data/ana/notes --name notes --out /home/ana/share
says 'nothing was shared yet'
expect 2 as agent grusmi daemon share /data/ana/notes --name notes --out /home/agent/share
says 'only its owner can share it'
expect 3 as ana grusmi node add /home/ana/share/notes.toml
expect 0 as ana grusmi node add /home/ana/share/notes.toml --digest "$(digest_of)"
folder_is_hidden() {
    as ana grusmi node list --json | grep -q 'the folder /data/ana/notes is not visible to grusmid (uid 990); share it with: grusmi daemon share'
}
chmod 0700 /data/ana/notes
until_ready as ana grusmi ps
start_daemon
until_ready folder_is_hidden
expect 1 as ana grusmi doctor
says 'grusmi daemon share <folder> --name notes --out <dir>'
chmod 0755 /data/ana/notes
expect 0 as ana sh /home/ana/share/share.sh
expect 1 as agent cat /data/ana/notes/limited.txt
start_daemon
write_note() {
    local file=$1
    install_writer ana notes "$file"
    expect 0 as ana grusmi run writer --detach
    waits_for_approval() {
        as ana grusmi inbox --json | grep -oE 'approval-[A-Za-z0-9_-]+' | head -1 | grep .
    }
    until_ready waits_for_approval
    request=$(waits_for_approval)
    expect 3 as agent grusmi inbox answer "$request" --approve
    ! grep -qs 'written by a program' "/data/ana/notes/$file" || fail 'a program wrote before the approval'
    expect 0 as ana grusmi inbox answer "$request" --approve
    until_ready grep -q 'written by a program' "/data/ana/notes/$file"
    is "$(stat -c %U "/data/ana/notes/$file")" grusmi
}
for file in note.txt narrow.txt; do
    write_note "$file"
    expect 0 as ana sh -c "printf '\nedited\n' >>/data/ana/notes/$file && tail -1 /data/ana/notes/$file"
    is "$output" edited
done
expect 0 as agent cat /data/ana/notes/note.txt

step 'a file a program writes is not readable by anyone new'
for file in narrow.txt limited.txt sealed.txt team/plan.txt new.txt sub/new.txt; do
    [ "$file" = narrow.txt ] || write_note "$file"
    expect 1 as agent cat "/data/ana/notes/$file"
    says 'Permission denied'
    expect 0 as ana cat "/data/ana/notes/$file"
    is "$(find "/data/ana/notes/$file" -perm /111)" ''
done
expect 0 as grusmi cat /data/ana/notes/sealed.txt
is "$(stat -c %A /data/ana/notes/sealed.txt | cut -c 1-4)" '-r--'
expect 1 as grusmi cat /data/ana/secret.txt

step 'unshare says exactly what remains and how to take it back'
expect 1 as ana sh /home/ana/share/unshare.sh
says 'grusmi still has access'
says '/data/ana/notes/sub'
says '/data/ana/notes/new.txt'
says 'sudo chown -R -h --from=grusmi ana: -- /data/ana/notes'
never_says 'can no longer use'
expect 0 chown -R -h --from=grusmi ana: -- /data/ana/notes
expect 0 as ana sh /home/ana/share/unshare.sh
says 'can no longer use'
never_says 'still has access'
is "$(getfacl -R -p /data/ana/notes | grep grusmi)" ''
as ana sh -c 'umask 077; echo later >/data/ana/notes/sub/later.txt'
expect 1 as grusmi cat /data/ana/notes/sub/later.txt
expect 1 as grusmi cat /data/ana/notes/narrow.txt
expect 1 as agent cat /data/ana/notes/narrow.txt
expect 1 as agent cat /data/ana/notes/limited.txt

stop_daemon
is "$(drivers_alive)" ''
step 'done'
