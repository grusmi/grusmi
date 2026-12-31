#!/bin/bash
. /opt/grusmi/common.sh

systemctl is-system-running --wait >/dev/null || true
prepare_people
setup=/home/ana/setup
generate "$setup"
create_credential openai
expect 0 installer "$setup"
sed -i '0,/^max_confidentiality.*/s//&\nsecrets = ["openai"]/' /etc/grusmi/daemon.toml

step 'an update that would lose a credential in use stops first'
running=$(systemctl show -p MainPID --value grusmid)
expect 0 as ana /home/ana/bin/grusmi daemon system-files --out /home/ana/forgot
refuses 'uses the credential openai' installer /home/ana/forgot
says '--credential openai'
is "$(systemctl show -p MainPID --value grusmid)" "$running"
install -d /etc/systemd/system/grusmid.service.d
printf '[Service]\nLoadCredentialEncrypted=openai:/etc/grusmi/credentials/openai.cred\n' \
    >/etc/systemd/system/grusmid.service.d/keys.conf
expect 0 installer /home/ana/forgot
rm -r /etc/systemd/system/grusmid.service.d
expect 0 installer "$setup"

step 'an update whose service does not answer goes back to the old one'
useradd -m bea
cat >/home/ana/bin/grusmid <<'SH'
#!/bin/sh
case "$*" in
    *--check-config*) exec /opt/grusmi/grusmid "$@" ;;
esac
echo 'the new version is broken' >&2
exit 3
SH
expect 0 as ana /home/ana/bin/grusmi daemon system-files --out /home/ana/newer --credential openai \
    --operator ana --operator bea
refuses 'this machine is as it was' installer /home/ana/newer
says 'the new version is broken'
says '/var/lib/grusmi'
expect 0 as ana grusmi ps
is "$(id -nG bea)" bea
cp "$bin/grusmid" /home/ana/bin/grusmid

step 'every operator is named, and the way back can be pasted'
useradd -M -g grusmi-operators carl
cp -a "$setup" "/home/ana/it's my setup"
expect 0 installer "/home/ana/it's my setup"
says 'operators: root ana carl'
says 'sudo usermod -g'
says "sudo sh '/home/ana/it'\\''s my setup/uninstall.sh'"

step 'done'
