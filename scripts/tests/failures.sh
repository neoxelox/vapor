#!/usr/bin/env bash
set -euo pipefail

# A case that fails must say why, also when the command that ended it
# wrote nothing. This runs cases that fail on purpose, in a script of
# their own, and reads what `run_cases` prints about them.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT

cat >"$fixture/sample.sh" <<'SAMPLE'
set -euo pipefail
source "$1"
silent() {
  sh -c 'exit 7'
}
case_silent_command() {
  silent
}
case_silent_substitution() {
  local got
  got="$(silent 2>/dev/null)"
  echo "not reached: $got"
}
case_assertion() {
  fail "the two differ"
}
case_silent_pipeline() {
  sh -c 'exit 7' | grep x
}
case_early_end() {
  exit 0
}
case_green() {
  if silent; then echo "not reached"; fi
  echo "a green case"
}
run_cases sample "$2" case_silent_command case_silent_substitution case_assertion case_silent_pipeline case_early_end case_green
SAMPLE

expect() {
  [[ "$said" == *"$1"* ]] || fail "want [$1] in: $said"
}

# The bash of macOS gives the line where the function starts.
line=4
((BASH_VERSINFO[0] > 3)) || line=3

# Runs the sample in the folder $1 and checks what it says about each case.
check() {
  local said
  if bash "$1/sample.sh" "$ROOT_DIR/scripts/tests/cases.sh" "$1" >"$1/said" 2>&1; then
    fail "a run with cases that fail passed"
  fi
  said="$(cat "$1/said")"

  expect "[sample] case_silent_command failed with status 7:
status 7 from: sh -c 'exit 7'
  at sample.sh:$line, in silent
  at sample.sh:7, in case_silent_command
"
  expect "[sample] case_silent_substitution failed with status 7:
status 7 from: sh -c 'exit 7'
  at sample.sh:$line, in silent
  at sample.sh:11, in case_silent_substitution
status 7 from: got="
  expect "[sample] case_assertion failed with status 1:
FAIL: the two differ
  at sample.sh:15, in case_assertion
"
  expect "[sample] case_silent_pipeline failed with status 1:
status 1 from: grep x (statuses of the pipeline: 7 1)
  at sample.sh:"
  expect "[sample] case_early_end failed with status 0:
the case ended before its last step"
  [[ "$said" != *green* && "$said" != *"not reached"* ]] || fail "more than the cases that fail: $said"
}

check "$fixture"

# A `wait` that knows none of the pids, as on Windows when a later case got
# the pid of an earlier one: the green case passes, and each other one has
# its own status.
mkdir "$fixture/lost"
sed 's/^run_cases /wait() { builtin wait "$@" || true; return 127; }; &/' "$fixture/sample.sh" >"$fixture/lost/sample.sh"
grep -q '^wait()' "$fixture/lost/sample.sh" || fail "the sample keeps its wait"
check "$fixture/lost"

# A green case that is not in the list makes the run red.
mkdir "$fixture/unlisted"
sed 's/^run_cases .*/case_nobody_lists() { :; }\
run_cases sample "$2" case_green/' "$fixture/sample.sh" >"$fixture/unlisted/sample.sh"
for name in case_silent_command case_silent_substitution case_assertion case_silent_pipeline case_early_end; do
  echo "s/^$name() {/un$name() {/"
done >"$fixture/unlisted/names.sed"
sed -f "$fixture/unlisted/names.sed" "$fixture/unlisted/sample.sh" >"$fixture/unlisted/one.sh"
if bash "$fixture/unlisted/one.sh" "$ROOT_DIR/scripts/tests/cases.sh" "$fixture/unlisted" >"$fixture/unlisted/said" 2>&1; then
  fail "a case that is in no list went by with no notice"
fi
said="$(cat "$fixture/unlisted/said")"
[[ "$said" == "[sample] case_nobody_lists is a case that is not in the list" ]] ||
  fail "want the one case that is not in the list, got: $said"

echo "[failures-test] OK"
