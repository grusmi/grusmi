#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"
readonly binary="words"
readonly triple="x86_64-unknown-linux-musl"
readonly folder="x86_64-linux"

cargo build --release --target "$triple" "$@"
mkdir -p "$folder"
install -m 0755 "${CARGO_TARGET_DIR:-target}/$triple/release/$binary" "$folder/$binary"
"$folder/$binary" --manifest >"$folder/driver.toml"
echo "$folder: $binary and its driver.toml"
