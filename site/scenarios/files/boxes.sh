set -euo pipefail
podman load --quiet --input "$HOME/.site/.check/alpine.tar" >/dev/null
bash "$HOME/.site/scenarios/files/prepare.sh"
cp -r "$HOME/examples/fixer/files/src" "$HOME/.local/share/grusmi/files/src"
compare="$(podman build --quiet "$HOME/examples/metrics-watch/image")"
base="$(podman image inspect --format '{{.Id}}' docker.io/library/alpine:3.20)"
config="$HOME/.config/grusmi/daemon.toml"
{
  echo
  printf '[commands.compare]\nimage = "sha256:%s"\nrun = ["compare", "--days", "7"]\nmemory_mb = 64\nseconds = 20\n\n' "$compare"
  sed "s/<image>/$base/" "$HOME/examples/fixer/commands.toml"
} >>"$config"
"$CTL" daemon start >/dev/null
digest="$({ "$CTL" driver install "$HOME/drivers/openai" --json || true; } | python3 -c 'import json, sys; print(json.load(sys.stdin)["error"]["digest"])')"
"$CTL" driver install "$HOME/drivers/openai" --digest "$digest" >/dev/null
