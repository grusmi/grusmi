set -euo pipefail
files="$HOME/.site/scenarios/files"
mkdir -p "$HOME/.config/grusmi" "$HOME/.local/share/grusmi"
cp "$HOME/tutorial/daemon.toml" "$HOME/.config/grusmi/daemon.toml"
cp -r "$files/root" "$HOME/.local/share/grusmi/files"
"$CTL-fake-model" "$files/replies.json" >"$HOME/model.log" 2>&1 &
sleep 0.5
if [ "${1:-}" = "start" ]; then
  "$CTL" daemon start >/dev/null
  digest="$({ "$CTL" driver install "$HOME/drivers/openai" --json || true; } | python3 -c 'import json, sys; print(json.load(sys.stdin)["error"]["digest"])')"
  "$CTL" driver install "$HOME/drivers/openai" --digest "$digest" >/dev/null
fi
