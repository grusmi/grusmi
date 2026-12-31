#!/usr/bin/env bash
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
readonly repo
readonly drivers="$repo/target/drivers"
readonly static="x86_64-unknown-linux-musl"

fact() {
  node -p "require('$repo/site/src/project.json').$1"
}

cd "$repo"
cargo build --locked --release -p "$(fact ctl)" -p "$(fact daemon)" -p "$(fact fakeModel)"
contrib/package-drivers.sh "$drivers" --release
cargo build --locked --release --target "$static" -p tictactoe
mkdir -p "$drivers/tictactoe"
install -m 0755 "target/$static/release/tictactoe" "$drivers/tictactoe/tictactoe"
"$drivers/tictactoe/tictactoe" --manifest >"$drivers/tictactoe/driver.toml"
echo "ready: $repo/target/release and $drivers"
