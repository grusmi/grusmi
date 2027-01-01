#!/usr/bin/env bash
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly repo
readonly buf="github.com/bufbuild/buf/cmd/buf@v1.76.0"
readonly buf_found_a_break=100
readonly proto_dir="crates/grusmi-proto/proto"
readonly generated_dir="sdk/go/grusmiv1"
readonly reference_file="crates/grusmi-proto/compatible-since"
readonly from_the_start="start"
readonly package_limit=$((64 << 20))
readonly sandbox_image="docker.io/library/alpine:3.20"

usage() {
  echo "usage: scripts/check.sh <rust|go|e2e|packages|scripts|proto|podman|all>" >&2
  echo "all runs every part but podman" >&2
}

run() {
  printf '\n$ %s\n' "$*"
  "$@"
}

fail() {
  echo "check: $*" >&2
  exit 1
}

check_rust() {
  cd "$repo"
  run cargo fmt --all --check
  run cargo clippy --workspace --all-targets --locked -- -D warnings
  run cargo test --workspace --locked --no-fail-fast
}

check_go() {
  cd "$repo/sdk/go"
  local unformatted
  unformatted="$(gofmt -l .)"
  [[ -z "$unformatted" ]] || fail "gofmt has changes for: ${unformatted//$'\n'/ }"
  run go vet ./...
  run go vet -tags e2e ./...
  run go test -race ./...
}

check_e2e() {
  cd "$repo"
  run cargo build --locked -p grusmi-cli -p grusmid
  cd "$repo/sdk/go"
  run go test -count=1 -tags e2e ./e2e/...
  cd "$repo"
  run examples/demo/run.sh
}

check_static() {
  ! readelf --program-headers --wide "$1" | grep --quiet INTERP || fail "$1 asks for a dynamic loader"
}

check_packages() {
  cd "$repo"
  local folder driver
  mkdir -p target
  folder="$(mktemp -d "$repo/target/packages.XXXXXX")"
  trap "rm -r '$folder'" EXIT
  run contrib/package-drivers.sh "$folder" --release
  check_static "$folder/grusmi-launcher"
  for driver in openai gemini anthropic http mail mcp; do
    check_static "$folder/$driver/$driver"
    "$folder/$driver/$driver" --manifest | cmp - "$folder/$driver/driver.toml" || fail "$driver has another manifest"
    (($(stat --format %s "$folder/$driver/$driver") < package_limit)) || fail "$driver does not fit in a package"
  done
  check_template "$folder"
}

use_this_repository() {
  sed -E -i "s|^(grusmi-[a-z]+) = \{ git = .*|\1 = { path = \"$repo/crates/\1\" }|" "$1/Cargo.toml"
  if grep -q github.com/grusmi/grusmi "$1/Cargo.toml"; then
    fail "the template still asks for a published version"
  fi
}

check_template() {
  local folder="$1/template"
  cp -r "$repo/contrib/driver-template" "$folder"
  use_this_repository "$folder"
  (
    cd "$folder"
    export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repo/target}/template"
    run cargo fmt --check
    run cargo test
    run ./build.sh
  )
  check_static "$folder/x86_64-linux/words"
  run cargo run --locked --quiet -p grusmi-cli -- pack "$folder" --out "$1/template-dist"
}

commit_of() {
  git rev-parse --verify --quiet "$1^{commit}"
}

is_ancestor() {
  git merge-base --is-ancestor "$1" "$2"
}

published_commit() {
  local reference base
  if [[ -n "${BASE_REF:-}" ]]; then
    base="$(commit_of "$BASE_REF")" || fail "BASE_REF names no commit: $BASE_REF"
  else
    for reference in origin/main main HEAD; do
      base="$(commit_of "$reference")" && break
    done
  fi
  git merge-base HEAD "$base" || fail "HEAD and the published commit share no history"
}

commit_written() {
  if [[ "$1" == "$from_the_start" ]]; then
    git rev-list --first-parent --max-parents=0 HEAD
  else
    echo "$1"
  fi
}

compatible_since() {
  local since
  [[ -f "$reference_file" ]] || fail "$reference_file is missing; it names the commit since which the protos cannot break, or $from_the_start"
  since="$(commit_written "$(<"$reference_file")")"
  [[ "$since" =~ ^[0-9a-f]{40}$ ]] || fail "$reference_file must hold one full commit hash, or $from_the_start"
  if ! commit_of "$since" >/dev/null || ! is_ancestor "$since" HEAD; then
    fail "$since, written in $reference_file, is not in the history of HEAD"
  fi
  echo "$since"
}

versions_of_main() {
  local since="$1" base="$2"
  echo "$since"
  awk 'NR == FNR { of_main[$1]; next } $1 in of_main' \
    <(git rev-list --first-parent --parents "$since..$base" | tr ' ' '\n') \
    <(git rev-list --topo-order --reverse --ancestry-path "$since..$base")
}

distinct_at() {
  awk -v path="$1" '{ print $1 ":" path, $1 }' |
    git cat-file --batch-check='%(objecttype) %(objectname) %(rest)' |
    awk '($1 == "blob" || $1 == "tree") && !seen[$2]++ { print $2, $3 }'
}

check_reference_moves() {
  local since="$1" versions="$2" blob commit written
  while read -r blob commit; do
    written="$(commit_written "$(git cat-file blob "$blob")")"
    [[ "$written" != "$since" ]] || continue
    is_ancestor "$written" "$since" ||
      fail "$reference_file cannot move backwards: $(git log -1 --format=%h "$commit") had $written"
    echo "$reference_file moves forward from $written: what broke before $since is accepted"
  done < <(distinct_at "$reference_file" <<<"$versions")
}

breaks_an_earlier_one() {
  local version="$1" earlier output
  shift
  for earlier in "$@"; do
    output="$(go run "$buf" breaking "$version" --against "$earlier" 2>&1)" && continue
    grep --quiet --line-regexp "exit status $buf_found_a_break" <<<"$output" || fail "buf failed: $output"
    return 0
  done
  return 1
}

check_breaking() {
  local versions="$1" scratch="$2" tree commit name
  local kept=()
  while read -r tree commit; do
    mkdir "$scratch/$tree"
    git archive "$tree" | tar -x -C "$scratch/$tree"
    name="$(git log -1 --format='%h %s' "$commit")"
    printf '\npublished protos: %s\n' "$name"
    if run go run "$buf" breaking --against "$scratch/$tree" </dev/null; then
      kept+=("$scratch/$tree")
    elif breaks_an_earlier_one "$scratch/$tree" "${kept[@]}" </dev/null; then
      echo "it does not count: it broke an earlier version"
    else
      fail "the protos break what ${name%% *} published"
    fi
  done < <(distinct_at "$proto_dir" <<<"$versions")
}

check_proto() {
  cd "$repo"
  local base since versions scratch
  base="$(published_commit)"
  since="$(compatible_since)"
  versions="$(versions_of_main "$since" "$base")"
  check_reference_moves "$since" "$versions"
  run go run "$buf" lint
  mkdir -p target
  scratch="$(mktemp -d "$repo/target/published-protos.XXXXXX")"
  trap "rm -r '$scratch'" EXIT
  check_breaking "$versions" "$scratch"
  run sdk/go/generate.sh
  run git diff --exit-code HEAD -- "$generated_dir" || fail_generated
  [[ -z "$(git status --porcelain -- "$generated_dir")" ]] || fail_generated
}

fail_generated() {
  git status --short -- "$generated_dir" >&2
  fail "$generated_dir differs from what sdk/go/generate.sh writes; commit its output and nothing else"
}

check_scripts() {
  run "$repo/scripts/tests/proto.sh"
}

check_podman() {
  cd "$repo"
  command -v podman >/dev/null || fail "podman is not installed"
  run cargo build --locked -p grusmid -p grusmi-cli --bins --examples
  run cargo test --locked -p grusmid --test system_user -- --ignored --test-threads 1
  run podman pull --quiet "$sandbox_image"
  run cargo test --locked -p grusmi-sandbox --test container -- --ignored --test-threads 1
  run cargo test --locked -p grusmid --test examples --test boxes --test server_boxes -- --ignored --test-threads 1
}

case "${1:-}" in
  rust | go | e2e | packages | scripts | proto | podman)
    "check_$1"
    ;;
  all)
    for part in rust go e2e packages scripts proto; do
      "$repo/scripts/check.sh" "$part"
    done
    ;;
  *)
    usage
    exit 2
    ;;
esac
echo "check: $1 passed"
