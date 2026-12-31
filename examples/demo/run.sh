#!/usr/bin/env bash
set -euo pipefail

demo="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$demo/../.." && pwd)"
built="${GRUSMI_BIN:-$(cd "$repo" && realpath -m "${CARGO_TARGET_DIR:-target}")/debug}"
packages="${GRUSMI_PACKAGES:-}"
work="$demo/.demo"
bin="$work/bin"

if [[ ! -x "$built/grusmi" || ! -x "$built/grusmid" ]]; then
  echo "grusmi and grusmid are not in $built: run cargo build -p grusmi-cli -p grusmid first" >&2
  exit 1
fi

rm -rf "$work"
mkdir -p "$bin" "$work/config/grusmi" "$work/data/grusmi"
if [[ -z "$packages" ]]; then
  packages="$work/packages"
  "$repo/contrib/package-drivers.sh" "$packages"
fi
for binary in "$built/grusmi" "$built/grusmid" "$packages/grusmi-launcher"; do
  ln "$binary" "$bin/" 2>/dev/null || cp "$binary" "$bin/"
done
cp "$demo/daemon.toml" "$work/config/grusmi/daemon.toml"
cp -r "$demo/files" "$work/data/grusmi/files"

export XDG_CONFIG_HOME="$work/config"
export XDG_DATA_HOME="$work/data"
XDG_RUNTIME_DIR="$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/akdemo.XXXXXX")"
export XDG_RUNTIME_DIR
unset GRUSMI_SOCKET

core=""
finish() {
  "$bin/grusmi" daemon stop || true
  if [[ -n "$core" ]]; then
    kill "$core" 2>/dev/null || true
  fi
  rm -rf "$XDG_RUNTIME_DIR"
}
trap finish EXIT

step() {
  printf '\n$ %s\n' "$*"
}

digest_in() {
  python3 -c 'import json, sys; print(json.loads(sys.argv[1])["error"]["digest"])' "$1"
}

if grep -q '^base_url = "http://127.0.0.1:18080/v1"' "$demo/daemon.toml"; then
  python3 "$demo/fake_core.py" 18080 >"$work/port" &
  core=$!
  until [[ -s "$work/port" ]]; do
    if ! kill -0 "$core" 2>/dev/null; then
      echo "the scripted model did not start: is port 18080 in use?" >&2
      core=""
      exit 1
    fi
    sleep 0.05
  done
fi

step grusmi daemon start
"$bin/grusmi" daemon start

step grusmi driver install openai --json
pending="$("$bin/grusmi" driver install "$packages/openai" --json)" || true
echo "$pending"
digest="$(digest_in "$pending")"

step grusmi driver install openai --digest "$digest"
"$bin/grusmi" driver install "$packages/openai" --digest "$digest"

step grusmi run visit.grus --input file=visit.txt --json
set +e
pending="$("$bin/grusmi" run "$demo/visit.grus" --input file=visit.txt --json)"
code=$?
set -e
echo "$pending"
echo "exit $code"
digest="$(digest_in "$pending")"

step grusmi run visit.grus --input file=visit.txt --digest "$digest"
"$bin/grusmi" run "$demo/visit.grus" --input file=visit.txt --digest "$digest"

step grusmi run visit --input file=visit.txt
"$bin/grusmi" run visit --input file=visit.txt 2>/dev/null

step cat files/notes/summary.txt
cat "$work/data/grusmi/files/notes/summary.txt"
echo

step grusmi job trace 1
"$bin/grusmi" job trace 1

step grusmi inbox
"$bin/grusmi" inbox

echo
