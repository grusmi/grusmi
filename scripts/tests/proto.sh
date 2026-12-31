#!/usr/bin/env bash
set -uo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
readonly repo
readonly proto="crates/grusmi-proto/proto/grusmi/v1/kernel.proto"
readonly reference="crates/grusmi-proto/compatible-since"
readonly at_once=4

export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=check GIT_AUTHOR_EMAIL=check@localhost
export GIT_COMMITTER_NAME=check GIT_COMMITTER_EMAIL=check@localhost
unset BASE_REF

mkdir -p "$repo/target"
work="$(mktemp -d "$repo/target/check-tests.XXXXXX")"
readonly work
trap 'rm -rf "$work"' EXIT

write_proto() {
  local number=0 field
  {
    printf 'syntax = "proto3";\n\npackage grusmi.v1;\n\nmessage Job {\n'
    for field in "$@"; do
      number=$((number + 1))
      printf '  string %s = %d;\n' "$field" "$number"
    done
    printf '}\n'
  } >"$proto"
}

save() {
  git add --all
  git commit --quiet --allow-empty --message "$1"
}

publish() {
  local message="$1"
  shift
  write_proto "$@"
  save "$message"
}

mark_compatible_since() {
  git rev-parse "$1" >"$reference"
}

start_repository() {
  mkdir -p "$1" && cd "$1" || exit 1
  mkdir -p "$(dirname "$proto")" scripts sdk/go/grusmiv1
  cp "$repo/buf.yaml" .
  cp "$repo/scripts/check.sh" scripts/
  printf '/target\n' >.gitignore
  printf '#!/usr/bin/env bash\n' >sdk/go/generate.sh
  chmod +x sdk/go/generate.sh
  printf 'package grusmiv1\n' >sdk/go/grusmiv1/kernel.pb.go
  git init --quiet --initial-branch main
  publish "before the freeze" old_name
  publish "freeze" name
  mark_compatible_since HEAD
  save "mark the freeze"
}

passes() {
  scripts/check.sh proto
}

fails_with() {
  local output
  if output="$(scripts/check.sh proto 2>&1)"; then
    printf '%s\nit passed and had to fail with: %s\n' "$output" "$1"
    return 1
  fi
  grep --quiet --fixed-strings -- "$1" <<<"$output" && return 0
  printf '%s\nit failed without saying: %s\n' "$output" "$1"
  return 1
}

test_an_added_field_passes() {
  publish "add a field" name title
  passes
}

test_a_break_stays_visible_after_later_commits() {
  publish "add a field" name title
  publish "drop the field" name
  save "write a document"
  save "write another document"
  fails_with 'with name "title"' || return 1
  fails_with "the protos break what $(git log -1 --format=%h main~3) published"
}

test_undoing_a_break_passes() {
  publish "rename the field" headline
  save "write a document"
  fails_with 'from "name" to "headline"' || return 1
  publish "undo the rename" name
  save "write another document"
  passes
}

test_an_undone_break_does_not_excuse_another_one() {
  publish "add a field" name title
  publish "rename the field" name headline
  publish "undo the rename without the new field" name
  fails_with 'with name "title"'
}

test_an_uncommitted_break_fails_on_main() {
  publish "add a field" name title
  write_proto name
  fails_with 'with name "title"'
}

test_a_branch_may_change_what_it_did_not_publish() {
  git switch --quiet --create work
  publish "add a field" name title
  publish "rename the field" name headline
  BASE_REF=main passes
}

test_a_branch_cannot_break_what_main_published() {
  publish "add a field" name title
  git switch --quiet --create work
  publish "drop the field" name
  BASE_REF=main fails_with 'with name "title"'
}

test_a_break_is_not_hidden_by_moving_main_to_a_branch_that_merged_it() {
  git switch --quiet --create work
  save "start the work"
  git switch --quiet main
  publish "add a field" name title
  git switch --quiet work
  git merge --quiet --no-ff --no-commit main
  publish "take main without its field" name
  git switch --quiet main
  git merge --quiet --ff-only work
  save "write a document"
  fails_with 'with name "title"'
}

test_a_branch_from_before_the_freeze_can_be_merged() {
  git switch --quiet --create work main~2
  save "start before the freeze"
  git switch --quiet main
  git merge --quiet --no-ff --message "take the work" work
  passes
}

test_a_published_commit_from_before_the_freeze_is_not_compared() {
  BASE_REF=main~2 passes
}

test_a_break_since_the_freeze_fails_with_an_older_published_commit() {
  publish "rename the field" headline
  BASE_REF=main~3 fails_with 'from "name" to "headline"'
}

test_the_reference_cannot_be_deleted() {
  rm "$reference"
  fails_with "$reference is missing"
}

test_the_reference_cannot_move_backwards() {
  mark_compatible_since main~2
  fails_with "$reference cannot move backwards: $(git log -1 --format=%h main) had"
}

test_the_reference_cannot_come_back_older_after_a_delete() {
  rm "$reference"
  save "delete the reference"
  mark_compatible_since main~3
  save "write an older reference"
  fails_with "$reference cannot move backwards"
}

test_the_reference_must_be_a_commit_of_this_history() {
  printf 'main\n' >"$reference"
  fails_with "$reference must hold one full commit hash" || return 1
  printf '%040d\n' 7 >"$reference"
  fails_with "is not in the history of HEAD" || return 1
  git restore "$reference"
  git switch --quiet --create other main~1
  save "another history"
  git switch --quiet main
  mark_compatible_since other
  fails_with "is not in the history of HEAD"
}

start_again_from_one_commit() {
  rm -rf .git
  git init --quiet --initial-branch main
  printf 'start\n' >"$reference"
  save "publish everything"
}

test_start_means_the_first_commit() {
  start_again_from_one_commit
  passes || return 1
  publish "add a field" name title
  passes || return 1
  publish "drop the first field" title
  fails_with 'from "name" to "title"'
}

test_the_reference_can_move_forward_from_start() {
  start_again_from_one_commit
  publish "rename the field on purpose" headline
  fails_with 'from "name" to "headline"' || return 1
  mark_compatible_since HEAD
  save "accept the rename"
  passes
}

test_the_reference_cannot_move_back_to_start() {
  printf 'start\n' >"$reference"
  fails_with "$reference cannot move backwards"
}

test_moving_the_reference_forward_is_accepted_and_said() {
  publish "rename the field on purpose" headline
  git switch --quiet --create work
  mark_compatible_since main
  save "accept the rename"
  local output
  if output="$(BASE_REF=main passes 2>&1)" && grep --quiet "moves forward" <<<"$output"; then
    return 0
  fi
  echo "$output"
  return 1
}

test_a_new_file_next_to_the_generated_code_fails() {
  printf 'package grusmiv1\n' >sdk/go/grusmiv1/stray.go
  fails_with "sdk/go/grusmiv1 differs from what sdk/go/generate.sh writes"
}

test_a_changed_generated_file_fails() {
  printf 'package other\n' >sdk/go/grusmiv1/kernel.pb.go
  fails_with "sdk/go/grusmiv1 differs from what sdk/go/generate.sh writes"
}

run_test() {
  if (start_repository "$work/$1" && "$1") >"$work/$1.log" 2>&1; then
    touch "$work/$1.passed"
  fi
}

mapfile -t tests < <(compgen -A function test_)
for name in "${tests[@]}"; do
  while (($(jobs -rp | wc -l) >= at_once)); do
    wait -n
  done
  run_test "$name" &
done
wait

failed=0
for name in "${tests[@]}"; do
  if [[ -e "$work/$name.passed" ]]; then
    echo "ok   ${name#test_}"
    continue
  fi
  failed=$((failed + 1))
  echo "FAIL ${name#test_}"
  sed 's/^/     /' "$work/$name.log"
done
echo "$((${#tests[@]} - failed)) passed, $failed failed"
((failed == 0))
