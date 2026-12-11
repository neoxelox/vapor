#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT

# A `gh` that knows one request, the read of the setting, and gives the
# answer of the case. It refuses each other request, so a gate that
# changes the setting fails every case.
mkdir -p "$TEST_ROOT/gh"
cat >"$TEST_ROOT/gh/gh" <<'GH'
#!/usr/bin/env bash
[[ "$*" == "api repos/{owner}/{repo}/immutable-releases --jq .enabled" ]] ||
  { echo "not the read of the setting: $*" >&2; exit 1; }
echo "$FAKE_ANSWER"
[[ -z "$FAKE_ERROR" ]] || { echo "$FAKE_ERROR" >&2; exit 1; }
GH
chmod +x "$TEST_ROOT/gh/gh"

# What the gate needs before its first leg, and no `gh`.
mkdir -p "$TEST_ROOT/no-gh"
for tool in bash dirname; do
  ln -s "$(command -v "$tool")" "$TEST_ROOT/no-gh/$tool"
done

# gate <case> <PATH> [<answer of gh>] [<error of gh>]
# Runs the gate that ships, in a tree where each leg only writes its
# name down. Sets `said`, `status`, and `legs`.
gate() {
  local tree="$TEST_ROOT/$1" leg
  mkdir -p "$tree/scripts"
  cp "$ROOT_DIR/scripts/release.sh" "$tree/scripts/release.sh"
  for leg in e2e format lint test soak perf vm; do
    cat >"$tree/scripts/$leg.sh" <<LEG
#!/usr/bin/env bash
echo "$leg \$*" >>"$tree/legs"
[[ "\$*" != "--providers" ]] || echo filesystem
LEG
    chmod +x "$tree/scripts/$leg.sh"
  done
  : >"$tree/legs"
  said="$(PATH="$2" FAKE_ANSWER="${3:-}" FAKE_ERROR="${4:-}" "$BASH" "$tree/scripts/release.sh" 2>&1)" && status=0 || status=$?
  legs="$(<"$tree/legs")"
}

refuses() {
  [[ "$status" == 1 ]] || fail "exit $status, expected 1: $said"
  [[ "$said" == *"$1"* ]] || fail "expected '$1' in: $said"
  [[ -z "$legs" ]] || fail "a leg ran after the refusal: $legs"
}

the_setting_on_passes() {
  gate on "$TEST_ROOT/gh:$PATH" true
  [[ "$status" == 0 ]] || fail "exit $status, expected 0: $said"
  [[ "$legs" == "e2e --drive-check"*$'\n'"vm "* ]] || fail "expected the legs from the first to the last: $legs"
}

the_setting_off_stops_the_gate() {
  gate off "$TEST_ROOT/gh:$PATH" false
  refuses "immutable releases is off"
}

# The answer of GitHub to a sign-in that is no admin, and, by its
# documents, also for a setting that is off. `gh` prints the body too.
a_404_stops_the_gate() {
  gate not-found "$TEST_ROOT/gh:$PATH" '{"message":"Not Found","status":"404"}' "gh: Not Found (HTTP 404)"
  refuses "gh: Not Found (HTTP 404)"
  refuses "the setting is off, or the sign-in of gh is not an admin"
}

no_sign_in_stops_the_gate() {
  gate no-sign-in "$TEST_ROOT/gh:$PATH" "" "To get started with GitHub CLI, please run:  gh auth login"
  refuses "gh auth login"
  refuses "cannot read the immutable releases setting"
}

no_gh_stops_the_gate() {
  gate no-command "$TEST_ROOT/no-gh"
  refuses "gh: command not found"
  refuses "cannot read the immutable releases setting"
}

run_cases release-test "$TEST_ROOT" \
  the_setting_on_passes \
  the_setting_off_stops_the_gate \
  a_404_stops_the_gate \
  no_sign_in_stops_the_gate \
  no_gh_stops_the_gate

echo "[release-test] OK"
