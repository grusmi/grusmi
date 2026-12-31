#!/usr/bin/env bash
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly repo
readonly triple="x86_64-unknown-linux-musl"
readonly programs=(grusmi grusmid grusmi-fake-model)

fail() {
  echo "package-release: $*" >&2
  exit 1
}

version_of() {
  sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' "$repo/Cargo.toml"
}

[[ $# -eq 1 ]] || {
  echo "usage: contrib/package-release.sh <folder>" >&2
  echo "builds the archive of a release and its checksum; it publishes nothing" >&2
  exit 2
}

command -v musl-gcc >/dev/null || fail "musl-gcc is missing: install musl-tools on Debian or Ubuntu, musl-gcc on Fedora"
export CC_x86_64_unknown_linux_musl=musl-gcc

version="$(version_of)"
[[ -n "$version" ]] || fail "Cargo.toml has no version"
grep --quiet "\"version\": \"$version\"" "$repo/site/src/project.json" || fail "site/src/project.json does not say $version"

mkdir -p "$1"
output="$(cd "$1" && pwd)"
name="grusmi-$version-x86_64-linux"
folder="$output/$name"
[[ ! -e "$folder" ]] || fail "$folder already exists"
mkdir -p "$folder/bin" "$folder/drivers"
target="$(cd "$repo" && realpath -m "${CARGO_TARGET_DIR:-target}")/static"

(cd "$repo" && cargo build --locked --release --target "$triple" --target-dir "$target" \
  -p grusmi-cli -p grusmid -p grusmi-fake-model)
for program in "${programs[@]}"; do
  install -m 0755 "$target/$triple/release/$program" "$folder/bin/$program"
done
"$repo/contrib/package-drivers.sh" "$folder/drivers" --release
mv "$folder/drivers/grusmi-launcher" "$folder/bin/"

cp "$repo/LICENSE" "$repo/NOTICE" "$folder/"
"$repo/contrib/third-party-licenses.py" >"$folder/THIRD-PARTY-LICENSES.txt"

while IFS= read -r -d '' program; do
  ! readelf --program-headers --wide "$program" | grep --quiet INTERP || fail "$program asks for a dynamic loader"
done < <(find "$folder/bin" "$folder/drivers" -type f -perm -u+x -print0)
[[ "$("$folder/bin/grusmi" --version)" == *"$version"* ]] || fail "grusmi does not say $version"

moment="$(git -C "$repo" log -1 --format=%ct)"
tar --create --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$moment" -C "$output" "$name" |
  gzip --no-name --best >"$output/$name.tar.gz"
(cd "$output" && sha256sum "$name.tar.gz" >"$name.tar.gz.sha256")
rm -r "$folder"
echo "$output/$name.tar.gz"
