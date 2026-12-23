#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT

# A `gh` that knows two requests, the read of the setting and the read
# of the releases, and gives the answers of the case. It refuses each
# other request, so a gate that changes something fails every case.
mkdir -p "$TEST_ROOT/gh"
cat >"$TEST_ROOT/gh/gh" <<'GH'
#!/usr/bin/env bash
case "$*" in
  "api repos/{owner}/{repo}/immutable-releases --jq .enabled")
    echo "$FAKE_ANSWER"
    [[ -z "$FAKE_ERROR" ]] || { echo "$FAKE_ERROR" >&2; exit 1; }
    ;;
  "api --paginate --slurp repos/{owner}/{repo}/releases?per_page=100")
    [[ -n "$FAKE_RELEASES" ]] || { echo "gh: HTTP 503" >&2; exit 1; }
    echo "$FAKE_RELEASES"
    ;;
  *)
    echo "not a read of the gate: $*" >&2
    exit 1
    ;;
esac
GH
chmod +x "$TEST_ROOT/gh/gh"

# What the gate needs before its first leg, and no `gh`.
mkdir -p "$TEST_ROOT/no-gh"
for tool in bash dirname; do
  ln -s "$(command -v "$tool")" "$TEST_ROOT/no-gh/$tool"
done

# The releases of a repository with one published release, which holds
# an installer.
ONE_INSTALLER='[[{"tag_name": "v0.2.0", "draft": false, "published_at": "2026-01-01T00:00:00Z", "assets": [{"name": "Vapor-macos-arm64.pkg"}]}]]'

# gate <case> <PATH> [<setting>] [<error of its read>] [<releases>] [<option of the gate>]...
# Runs the gate that ships, in a tree where each leg only writes its
# name down. With no releases GitHub does not answer that read. Sets
# `said`, `status`, and `legs`.
gate() {
  local tree="$TEST_ROOT/$1" leg
  mkdir -p "$tree/scripts"
  cp "$ROOT_DIR/scripts/release.sh" "$ROOT_DIR/scripts/rollback.sh" "$tree/scripts/"
  # The legs of this tree do nothing, so the gate is no heavy job here.
  echo 'vapor_heavy_script() { :; }' >"$tree/scripts/heavy.sh"
  for leg in e2e format lint test soak perf vm; do
    cat >"$tree/scripts/$leg.sh" <<LEG
#!/usr/bin/env bash
echo "$leg \$*" >>"$tree/legs"
[[ "\$*" != "--providers" ]] || echo filesystem
LEG
    chmod +x "$tree/scripts/$leg.sh"
  done
  : >"$tree/legs"
  said="$(PATH="$2" FAKE_ANSWER="${3:-}" FAKE_ERROR="${4:-}" FAKE_RELEASES="${5:-}" \
    "$BASH" "$tree/scripts/release.sh" "${@:6}" 2>&1)" && status=0 || status=$?
  legs="$(<"$tree/legs")"
}

refuses() {
  [[ "$status" == 1 ]] || fail "exit $status, expected 1: $said"
  [[ "$said" == *"$1"* ]] || fail "expected '$1' in: $said"
  [[ -z "$legs" ]] || fail "a leg ran after the refusal: $legs"
}

# passes <options of the Tier VM leg>
passes() {
  [[ "$status" == 0 ]] || fail "exit $status, expected 0: $said"
  [[ "$legs" == "e2e --drive-check"*$'\n'"vm --e2e"$'\n'*$'\n'"vm $1" ]] ||
    fail "expected the legs from the first to 'vm --e2e' and 'vm $1': $legs"
}

# The setting is on, and no release has an installer yet.
the_first_installer_passes() {
  gate first "$TEST_ROOT/gh:$PATH" true "" '[[]]'
  passes ""
  [[ "$said" == *"Tier VM skipped its scenarios of an update"* ]] || fail "the skip has no name: $said"
}

an_installer_that_the_gate_lacks_stops_it() {
  gate lacks "$TEST_ROOT/gh:$PATH" true "" "$ONE_INSTALLER"
  refuses "gh release download v0.2.0 --pattern Vapor-macos-arm64.pkg --dir .context/previous --clobber"
  refuses "./scripts/release.sh --previous .context/previous/Vapor-macos-arm64.pkg"
}

# The gate has the file, so it does not read the releases.
the_installer_of_the_last_release_reaches_tier_vm() {
  local installer="$TEST_ROOT/Vapor-macos-arm64.pkg"
  : >"$installer"
  gate has "$TEST_ROOT/gh:$PATH" true "" "" --previous "$installer"
  passes "--previous $installer"
  [[ "$said" != *"skipped"* ]] || fail "nothing was skipped: $said"
}

unreadable_releases_stop_the_gate() {
  gate unreadable "$TEST_ROOT/gh:$PATH" true
  refuses "gh: HTTP 503"
  refuses "cannot read whether a published release holds an installer"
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
  the_first_installer_passes \
  an_installer_that_the_gate_lacks_stops_it \
  the_installer_of_the_last_release_reaches_tier_vm \
  unreadable_releases_stop_the_gate \
  the_setting_off_stops_the_gate \
  a_404_stops_the_gate \
  no_sign_in_stops_the_gate \
  no_gh_stops_the_gate

echo "[release-test] OK"
