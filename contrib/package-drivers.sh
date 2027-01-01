#!/usr/bin/env bash
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly repo
readonly drivers=(openai gemini anthropic http mail mcp)

usage() {
  echo "usage: contrib/package-drivers.sh <folder> [--release]" >&2
  echo "builds the static launcher and one package per bundled driver; it installs nothing" >&2
  exit 2
}

folder=""
profile="debug"
options=()
for argument in "$@"; do
  case "$argument" in
    --release)
      profile="release"
      options=(--release)
      ;;
    -*) usage ;;
    *)
      [[ -z "$folder" ]] || usage
      folder="$argument"
      ;;
  esac
done
[[ -n "$folder" ]] || usage

mkdir -p "$folder"
folder="$(cd "$folder" && pwd)"
triple="$(uname -m)-unknown-linux-musl"
target="$(cd "$repo" && realpath -m "${CARGO_TARGET_DIR:-target}")/static"
built="$target/$triple/$profile"
export CARGO_PROFILE_DEV_DEBUG=0

build() {
  (cd "$repo" && cargo build --locked --quiet --target "$triple" --target-dir "$target" \
    --package "$1" --bin "$2" "${options[@]}")
}

build grusmi-launcher grusmi-launcher
install -m 0755 "$built/grusmi-launcher" "$folder/grusmi-launcher"
for driver in "${drivers[@]}"; do
  build "grusmi-driver-$driver" "$driver"
  mkdir -p "$folder/$driver"
  install -m 0755 "$built/$driver" "$folder/$driver/$driver"
  "$built/$driver" --manifest >"$folder/$driver/driver.toml"
done
echo "$folder: grusmi-launcher ${drivers[*]}"
