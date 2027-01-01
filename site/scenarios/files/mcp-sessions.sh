set -euo pipefail
files="$HOME/.site/scenarios/files"
bash "$files/prepare.sh" start
office="$HOME/.office"
mkdir "$office"
key=(-newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes)
openssl req -x509 "${key[@]}" -keyout "$office/root.key" -out "$HOME/office.pem" -days 30 -subj "/CN=Office" 2>/dev/null
openssl req "${key[@]}" -keyout "$office/office.key" -out "$office/office.csr" -subj "/CN=localhost" 2>/dev/null
echo "subjectAltName=DNS:localhost" >"$office/names"
openssl x509 -req -in "$office/office.csr" -CA "$HOME/office.pem" -CAkey "$office/root.key" -days 30 -extfile "$office/names" -out "$office/office.pem" 2>/dev/null
python3 "$files/tracker.py" "$HOME/changed" >"$HOME/tracker.log" 2>&1 &
python3 "$files/office.py" "$office" >"$HOME/office.log" 2>&1 &
sleep 0.5
digest="$({ "$CTL" driver install "$HOME/drivers/mcp" --json || true; } | python3 -c 'import json, sys; print(json.load(sys.stdin)["error"]["digest"])')"
"$CTL" driver install "$HOME/drivers/mcp" --digest "$digest" >/dev/null
