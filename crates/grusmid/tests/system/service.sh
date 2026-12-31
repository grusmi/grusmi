#!/bin/bash
. /opt/grusmi/common.sh

systemctl is-system-running --wait >/dev/null || true
prepare_people
write_programs
start_core /tmp/seen
setup=/home/ana/setup

is_untouched() {
    for path in /usr/local/bin/grusmid /usr/local/bin/grusmi-launcher /srv/grusmi \
        /etc/systemd/system/grusmid.service /etc/sysusers.d/grusmi.conf /etc/tmpfiles.d/grusmi.conf; do
        [ ! -e "$path" ] || fail "a refused install left $path"
    done
    if getent passwd grusmi ghost || getent group grusmi-operators; then
        fail 'a refused install left an account'
    fi
}

refuses() {
    local reason=$1
    shift
    expect 1 "$@"
    says "$reason"
    is_untouched
}

generate "$setup"
says "next: review $setup, then run: sudo sh $setup/install.sh"

step 'the installer refuses before it changes anything'
refuses 'needs root' as ana sh "$setup/install.sh"
refuses 'systemd-creds encrypt --name=openai' installer "$setup"
[ ! -e /etc/grusmi ] || fail 'a refused install created /etc/grusmi'
create_credential openai

cp -r "$setup" /home/agent/setup
chown -R agent:agent /home/agent/setup
refuses 'another user can change' installer /home/agent/setup

as ana mv "$setup/grusmid.service" "$setup/kept"
as ana ln -s /etc/shadow "$setup/grusmid.service"
refuses 'is not a regular file' installer "$setup"
as ana mv "$setup/kept" "$setup/grusmid.service"

as ana cp /home/ana/bin/grusmid /home/ana/kept
as ana sh -c 'echo x >>/home/ana/bin/grusmid'
refuses 'is not the file that was reviewed' installer "$setup"
as ana cp /home/ana/kept /home/ana/bin/grusmid

generate /home/ana/ghost --operator ghost
refuses 'there is no user ghost' installer /home/ana/ghost

chown agent /etc/grusmi
refuses 'is not a folder that only root can change' installer "$setup"
chown root /etc/grusmi
ln -s /etc/shadow /etc/grusmi/daemon.toml
refuses 'is not a file that only root can change' installer "$setup"
rm /etc/grusmi/daemon.toml
is "$(find /usr/local/bin /etc/systemd/system /etc/sysusers.d /etc/tmpfiles.d -name '*grusmi*')" ''

step 'the installer leaves a running service'
expect 0 installer "$setup"
says 'grusmid is running as the user grusmi'
sed -i -e 's/localhost:11434/127.0.0.1:18080/' \
    -e '0,/^max_confidentiality.*/s//&\nsecrets = ["openai"]/' /etc/grusmi/daemon.toml
expect 0 systemctl restart grusmid
until_ready as ana grusmi ps
expect 0 systemctl is-active grusmid
is "$(stat -c '%a %U %G' /usr/local/bin/grusmid)" '755 root root'
is "$(stat -c '%a %U %G' /usr/local/bin/grusmi-launcher)" '755 root root'
is "$(stat -c '%a %U %G' /srv/grusmi/files)" '2770 grusmi grusmi-operators'
is "$(stat -c '%a %U' /var/lib/grusmi)" '700 grusmi'
is "$(stat -c '%a %G' "$control")" '660 grusmi-operators'
expect 3 as agent grusmi ps
says 'E_SOCKET_DENIED'

step 'a driver travels from a home that the service cannot see'
inside=/proc/$(systemctl show -p MainPID --value grusmid)/root
expect 1 as ana grusmi doctor
says 'driver "openai" is not installed'
says 'fix: grusmi driver install <folder>'
install_openai ana
is "$(stat -c '%a' /home/ana)" 700
[ -f /home/ana/openai/openai ] || fail 'there is no package to look for'
[ ! -e "$inside/home/ana" ] || fail 'the service sees the home of ana'
pinned=/var/lib/grusmi/drivers/blobs/$(sha256sum </home/ana/openai/openai | cut -d ' ' -f 1)
is "$(sha256sum <"$pinned")" "$(sha256sum </home/ana/openai/openai)"
is "$(stat -c '%a %U' "$pinned")" '400 grusmi'
rm -r /home/ana/openai

step 'doctor and the daemon commands know the service'
expect 0 as ana grusmi doctor
says 'operators: group grusmi-operators'
says 'sealed memory, system calls, limits'
says 'landlock'
expect 0 as ana grusmi daemon status
says 'journalctl -u grusmid'
expect 0 as ana grusmi daemon start
says 'already accepts you'
expect 2 as ana grusmi daemon stop
says 'sudo systemctl stop grusmid'
expect 0 systemctl is-active grusmid

step 'the credential reaches the model and nothing else'
install_program ana /programs/hello.grus
expect 0 as ana grusmi run hello
says 'finished'
is "$(sort -u /tmp/seen)" 'Bearer top-secret-value'
expect 0 as ana grusmi node show ollama-small
says 'ready, generation 1'
says 'landlock'
driver=$(drivers_alive)
is "$(stat -c %U "/proc/$driver/environ")" root
is "$(awk '/^Uid:/ { print $2 }' "/proc/$driver/status")" "$(id -u grusmi)"
try sh -c "systemctl show grusmid; journalctl -u grusmid; cat /etc/grusmi/daemon.toml; tr '\\0' '\\n' </proc/\$(systemctl show -p MainPID --value grusmid)/environ; grep -r . $setup"
never_says 'top-secret-value'
expect 1 grep -rq 'top-secret-value' /var/lib/grusmi

step 'an agent of another uid is served though the daemon cannot see its process'
expect 0 as ana grusmi program allow hello --uid 1002
expect 0 as agent api "$api" launch hello same-id
expect 0 as agent api "$api" wait "$output"
says 'JOB_STATE_DONE'
as_the_service() {
    setpriv --reuid grusmi --regid grusmi --init-groups "$@"
}
expect 0 as_the_service sh -c "ls -d $inside/proc/[0-9]* | wc -l"
seen=$output
[ "$seen" -lt "$(ls -d /proc/[0-9]* | wc -l)" ] || fail "the service sees $seen processes, which is all of them"
expect 1 as_the_service touch "$inside/srv/grusmi/file"
says 'Read-only file system'
expect 0 as_the_service touch "$inside/srv/grusmi/files/file"

step 'files of the shared folder belong to the operators too'
as ana sh -c 'echo from-ana >/srv/grusmi/files/ana.txt'
is "$(stat -c %G /srv/grusmi/files/ana.txt)" grusmi-operators
expect 2 as agent ls /srv/grusmi/files

step 'a second install keeps the configuration and the jobs'
echo '# edited' >>/etc/grusmi/daemon.toml
expect 0 installer "$setup"
says 'kept /etc/grusmi/daemon.toml'
is "$(tail -1 /etc/grusmi/daemon.toml)" '# edited'
expect 0 as ana grusmi ps
says 'hello'

step 'a person left out of a second install is named, not hidden'
useradd -u 1003 -m bea
generate /home/ana/with-bea --operator ana --operator bea
expect 0 installer /home/ana/with-bea
says 'operators: root ana bea'
expect 0 installer "$setup"
says 'operators: root ana bea'
says 'gpasswd -d bea grusmi-operators'
expect 0 gpasswd -d bea grusmi-operators
expect 0 installer "$setup"
never_says 'gpasswd -d'

step 'a second install works where /srv is a link of root'
systemctl stop grusmid
is "$(drivers_alive)" ''
mv /srv /var/srv
ln -s var/srv /srv
expect 0 installer "$setup"
systemctl stop grusmid
rm /srv
mv /var/srv /srv
expect 0 installer "$setup"

step 'uninstalling keeps the state, and purging leaves nothing'
expect 1 as ana sh "$setup/uninstall.sh"
expect 0 sh "$setup/uninstall.sh"
expect 0 sh "$setup/uninstall.sh"
[ ! -e /usr/local/bin/grusmid ] && [ ! -e /usr/local/bin/grusmi-launcher ] || fail 'a binary is still there'
[ -f /var/lib/grusmi/wal.jsonl ] || fail 'the state is gone'
is "$(tail -1 /etc/grusmi/daemon.toml)" '# edited'
expect 0 installer "$setup"
expect 0 as ana grusmi ps
as ana sh -c 'mkdir /home/ana/notes; echo mine >/home/ana/notes/note.txt'
ln -s /home/ana /srv/grusmi/files/link
install -d /etc/systemd/system/grusmid.service.d
touch /etc/systemd/system/grusmid.service.d/folder-archive.conf

refuses_to_purge() {
    local reason=$1
    expect 1 sh "$setup/uninstall.sh" --purge
    says "$reason"
    [ -f /var/lib/grusmi/wal.jsonl ] && [ -d /etc/grusmi ] && [ -d /srv/grusmi/files ] ||
        fail 'a refused purge deleted something'
}

expect 1 sh "$setup/uninstall.sh" --purge extra
says 'the only option is --purge'
refuses_to_purge 'folder-archive.conf'
rm /etc/systemd/system/grusmid.service.d/folder-archive.conf
ln -s /nowhere /etc/systemd/system/grusmid.service.d/folder-gone.conf
refuses_to_purge 'folder-gone.conf'
rm /etc/systemd/system/grusmid.service.d/folder-gone.conf
echo '[Service]' >/etc/systemd/system/grusmid.service.d/override.conf
refuses_to_purge 'override.conf was not written by grusmi'
rm /etc/systemd/system/grusmid.service.d/override.conf
useradd -M -g grusmi-operators carl
refuses_to_purge 'grusmi-operators is the main group of carl'
userdel carl
[ -f /etc/systemd/system/grusmid.service ] || fail 'a refused purge removed the service'
expect 0 systemctl is-active grusmid
setpriv --reuid grusmi --regid grusmi --clear-groups sleep 300 &
sleeper=$!
refuses_to_purge "still run as grusmi: $sleeper"
kill "$sleeper"
expect 0 sh "$setup/uninstall.sh" --purge
says 'sudo userdel grusmi'
expect 0 sh "$setup/uninstall.sh" --purge
is "$(find / -xdev -name '*grusmi*' -not -path '/proc/*' -not -path '/home/*' -not -path '/opt/*' -not -path '/tmp/*' -not -path '/var/log/*' 2>/dev/null)" ''
is "$(getent group grusmi-operators)" ''
is "$(getent passwd grusmi | cut -d : -f 6,7)" '/var/lib/grusmi:/usr/sbin/nologin'
is "$(getent shadow grusmi | cut -d : -f 2 | cut -c 1)" '!'
[ -f /home/ana/notes/note.txt ] || fail 'purging followed a link'

step 'a machine that was purged can be installed again'
create_credential openai
expect 0 installer "$setup"
expect 0 as ana grusmi ps

step 'done'
