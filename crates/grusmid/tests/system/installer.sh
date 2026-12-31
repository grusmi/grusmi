#!/bin/bash
. /opt/grusmi/common.sh

systemctl is-system-running --wait >/dev/null || true
prepare_people
setup=/home/ana/setup
broken_package() {
    rm -rf /home/ana/broken
    cp -a "$setup" /home/ana/broken
}

rm -rf /etc/sysusers.d /etc/tmpfiles.d
cat >/usr/sbin/restorecon <<'SH'
#!/bin/sh
for path; do
    [ "$path" = -R ] || [ -e "$path" ] || exit 1
    echo "$path" >>/tmp/labelled
done
SH
chmod 0755 /usr/sbin/restorecon
generate "$setup"

step 'a credential is checked before anything changes'
refuses 'systemd-creds encrypt --name=openai' installer "$setup"
create_credential other
refuses 'cannot be read' installer "$setup"
create_credential openai

step 'only the reviewed files are copied, and never through a link'
install -d -o agent -g agent /home/agent/trap
printf 'u evilroot 0 "evil" /root /bin/sh\n' >/home/agent/trap/grusmi.conf
broken_package
rm -r /home/ana/broken/sysusers.d
ln -s /home/agent/trap /home/ana/broken/sysusers.d
refuses 'goes through a link' installer /home/ana/broken
for file in grusmid.service daemon.toml sysusers.d/grusmi.conf tmpfiles.d/grusmi.conf; do
    broken_package
    echo '# added' >>"/home/ana/broken/$file"
    refuses "$file is not the file that was reviewed" installer /home/ana/broken
done
mv /home/ana/bin/grusmid /home/ana/bin/kept
mkfifo /home/ana/bin/grusmid
refuses 'is not a regular file' installer "$setup"
rm /home/ana/bin/grusmid
mv /home/ana/bin/kept /home/ana/bin/grusmid

step 'a folder others can change is refused'
cp -r "$setup" /opt/open
chmod 1777 /opt/open
refuses 'another user can change' installer /opt/open
chmod 0755 /opt/open
chmod 0666 /opt/open/grusmid.service
refuses 'another user can change' installer /opt/open
usermod -a -G ana agent
chmod 0775 "$setup"
refuses 'another user can change' installer "$setup"
gpasswd -d agent ana >/dev/null
setfacl -m u:agent:rwx "$setup"
refuses 'another user can change' installer "$setup"
setfacl -b "$setup"
chmod 0775 "$setup" "$setup/sysusers.d"

step 'what is already there has to belong to the service'
ln -s /home/agent /var/lib/grusmi
refuses '/var/lib/grusmi' installer "$setup"
rm /var/lib/grusmi
install -d -o agent /var/lib/grusmi
refuses '/var/lib/grusmi' installer "$setup"
rmdir /var/lib/grusmi
useradd -m grusmi
refuses 'there is already a user grusmi' installer "$setup"
userdel -r grusmi 2>/dev/null
for name in nobody grusmi; do
    broken_package
    sed -i "s/^operators=.*/operators='$name'/" /home/ana/broken/install.sh
    refuses "$name cannot be an operator" installer /home/ana/broken
done

step 'a first install whose service does not answer leaves nothing behind'
printf '[operators]\ngroup = "ghosts"\n' >/etc/grusmi/daemon.toml
refuses 'this machine is as it was' installer "$setup"
says 'ghosts'
rm /etc/grusmi/daemon.toml
printf 'broken = true\n' >/etc/grusmi/daemon.toml
refuses 'does not accept /etc/grusmi/daemon.toml' installer "$setup"
rm /etc/grusmi/daemon.toml

step 'a private group of the caller is not another user'
rm -f /tmp/labelled
expect 0 installer "$setup"
for path in /usr/local/bin/grusmid /usr/local/bin/grusmi-launcher "$unit" /etc/sysusers.d/grusmi.conf \
    /etc/tmpfiles.d/grusmi.conf /etc/grusmi /etc/grusmi/daemon.toml /etc/grusmi/credentials /srv/grusmi/files; do
    grep -qx "$path" /tmp/labelled || fail "$path was not labelled"
done
expect 0 installer "$setup"
says 'grusmid is running as the user grusmi'
is "$(systemctl is-enabled grusmid)" enabled
is "$(systemctl is-active grusmid)" active
is "$(sha256sum </usr/local/bin/grusmid)" "$(sha256sum </home/ana/bin/grusmid)"

step 'done'
