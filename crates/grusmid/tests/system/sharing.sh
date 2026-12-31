#!/bin/bash
. /opt/grusmi/common.sh

systemctl is-system-running --wait >/dev/null || true
prepare_people
write_programs
start_core /tmp/seen
setup=/home/ana/setup
generate "$setup"
create_credential openai
expect 0 installer "$setup"
sed -i 's/localhost:11434/127.0.0.1:18080/' /etc/grusmi/daemon.toml
expect 0 systemctl restart grusmid
until_ready as ana grusmi ps
install_openai ana

step 'the service sees no home until a folder is shared'
as ana sh -c 'chmod 755 /home/ana; mkdir -m 755 /home/ana/notes /home/ana/archive; echo mine >/home/ana/notes/note.txt; echo mine >/home/ana/archive/old.txt'
is_degraded() {
    as ana grusmi node list --json | grep -q "the folder $1 is not visible to grusmid"
}
share() {
    local folder=$1 name=$2
    shift 2
    expect 0 as ana grusmi --json daemon share "$folder" --name "$name" --out "/home/ana/share-$name" "$@"
    printf '%s' "$output" >"/tmp/$name.json"
    expect 3 as ana grusmi node add "/home/ana/share-$name/$name.toml"
    expect 0 as ana grusmi node add "/home/ana/share-$name/$name.toml" --digest "$(digest_of)"
    until_ready is_degraded "$folder"
}
run_step() {
    python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]][int(sys.argv[3])].replace("sudo ", ""))' "$@"
}
share /home/ana/notes notes
share /home/ana/archive archive --read-only
for name in notes archive; do
    expect 0 as ana sh -c "$(run_step "/tmp/$name.json" steps 0)"
    expect 0 sh -c "$(run_step "/tmp/$name.json" steps 1)"
done
until_ready as ana grusmi ps
expect 1 is_degraded /home/ana
expect 0 as ana grusmi doctor
install_writer ana notes note.txt
expect 0 as ana grusmi run writer
is "$(cat /home/ana/notes/note.txt)" 'written by a program'
expect 0 as ana sh -c 'echo edited >>/home/ana/notes/note.txt'
install_writer ana archive old.txt
expect 1 as ana grusmi run writer
expect 0 grep -q 'Read-only file system' /var/lib/grusmi/wal.jsonl
is "$(cat /home/ana/archive/old.txt)" mine

step 'a folder that disappears does not stop the service'
as ana rm -rf /home/ana/archive
expect 0 systemctl restart grusmid
until_ready is_degraded /home/ana/archive
expect 0 systemctl is-active grusmid

step 'a shared folder that became a link is refused'
as ana sh -c 'mkdir -p /home/ana/private/notes; echo private >/home/ana/private/notes/key.txt; chmod -R go+rX /home/ana/private'
as ana sh -c 'mv /home/ana/notes /home/ana/aside; ln -s private /home/ana/notes'
expect 0 systemctl restart grusmid
is_a_link() {
    as ana grusmi node list --json | grep -q 'the folder /home/ana/notes is or crosses a symbolic link'
}
until_ready is_a_link
expect 0 systemctl is-active grusmid
as ana sh -c 'rm /home/ana/notes; mv /home/ana/aside /home/ana/notes'
expect 0 systemctl restart grusmid
until_ready as ana grusmi ps
expect 1 is_a_link

step 'undoing a share'
expect 0 as ana sh -c "$(run_step /tmp/notes.json undo 0)"
expect 0 sh -c "$(run_step /tmp/notes.json undo 1)"
expect 1 as ana sh -c "$(run_step /tmp/notes.json undo 2)"
says '  /home/ana/notes/note.txt'
expect 0 chown -R -h --from=grusmi ana: -- /home/ana/notes
expect 0 as ana sh -c "$(run_step /tmp/notes.json undo 2)"
is "$(getfacl -R -p /home/ana/notes | grep grusmi)" ''
[ ! -e /etc/systemd/system/grusmid.service.d/folder-notes.conf ] || fail 'the drop-in is still there'

step 'done'
