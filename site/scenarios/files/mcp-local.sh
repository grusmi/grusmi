set -euo pipefail
files="$HOME/.site/scenarios/files"
bash "$files/prepare.sh" start
digest="$({ "$CTL" driver install "$HOME/drivers/mcp" --json || true; } | python3 -c 'import json, sys; print(json.load(sys.stdin)["error"]["digest"])')"
"$CTL" driver install "$HOME/drivers/mcp" --digest "$digest" >/dev/null
cp "$HOME/drivers/stock-mcp/stock-mcp" "$HOME/examples/cake-order/stock-mcp"
cp -r "$HOME/examples/cake-order/bakery" "$HOME/bakery"
