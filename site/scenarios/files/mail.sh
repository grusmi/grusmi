set -euo pipefail
files="$HOME/.site/scenarios/files"
keys="$HOME/.config/grusmi"
mkdir -p "$keys" "$HOME/ca"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=example" -keyout "$HOME/ca/ca.key" -out "$keys/ca.pem" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout "$HOME/ca/key.pem" -out "$HOME/ca/request.pem" 2>/dev/null
printf 'subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\n' >"$HOME/ca/extension"
openssl x509 -req -in "$HOME/ca/request.pem" -CA "$keys/ca.pem" -CAkey "$HOME/ca/ca.key" -days 2 -extfile "$HOME/ca/extension" -out "$HOME/ca/cert.pem" 2>/dev/null
python3 "$files/smtp.py" "$HOME/ca/cert.pem" "$HOME/ca/key.pem" "$HOME/sent.txt" >"$HOME/smtp.log" 2>&1 &
printf 'not-a-real-key\n' >"$keys/smtp-key"
chmod 600 "$keys/smtp-key"
bash "$files/prepare.sh"
printf '\n[secrets.smtp]\nfrom_file = "%s"\n' "$keys/smtp-key" >>"$keys/daemon.toml"
"$CTL" daemon start >/dev/null
digest="$({ "$CTL" driver install "$HOME/drivers/openai" --json || true; } | python3 -c 'import json, sys; print(json.load(sys.stdin)["error"]["digest"])')"
"$CTL" driver install "$HOME/drivers/openai" --digest "$digest" >/dev/null
