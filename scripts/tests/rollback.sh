#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT

# A `gh` that answers from files: `releases.json` is the list, and
# `asset-<id>` is the content of an asset. It refuses everything but a
# read, so a script that changes a release fails every case.
mkdir -p "$TEST_ROOT/bin"
cat >"$TEST_ROOT/bin/gh" <<'GH'
#!/usr/bin/env bash
[[ "$1" == "api" ]] || { echo "not a read: $*" >&2; exit 1; }
for argument in "$@"; do
  case "$argument" in
    -X* | --method* | -f* | -F* | --field* | --raw-field* | --input*)
      echo "not a read: $*" >&2
      exit 1
      ;;
  esac
done
path="${*: -1}"
case "$path" in
  # Without the two flags GitHub answers with the first page only.
  */releases\?*)
    [[ " $* " == *" --paginate --slurp "* ]] || { echo "one page only: $*" >&2; exit 1; }
    file="$FAKE_GITHUB/releases.json"
    ;;
  */releases/assets/*) file="$FAKE_GITHUB/asset-${path##*/}" ;;
  *) file="" ;;
esac
[[ -f "$file" ]] || { echo "HTTP 404" >&2; exit 1; }
cat "$file"
GH
chmod +x "$TEST_ROOT/bin/gh"

INSTALLER_SHA="aaaa000000000000000000000000000000000000000000000000000000000000"
OTHER_SHA="bbbb000000000000000000000000000000000000000000000000000000000000"

# release <tag> <draft> <id of Checksums.txt, or -> [<asset> <sha256>]...
# `day` is the day of January on which it was published. A draft has no
# such time. A tag with a suffix is a prerelease.
release() {
  local tag="$1" draft="$2" checksums="$3" assets="" prerelease=false published_at="\"2026-01-${day:-01}T00:00:00Z\""
  shift 3
  [[ "$draft" == false ]] || published_at=null
  [[ "$tag" != *-* ]] || prerelease=true
  [[ "$checksums" == "-" ]] || assets="{\"id\": $checksums, \"name\": \"Checksums.txt\", \"digest\": \"sha256:cccc\"}"
  while (($# > 0)); do
    assets+="${assets:+, }{\"id\": 900, \"name\": \"$1\", \"digest\": \"sha256:$2\"}"
    shift 2
  done
  printf '{"tag_name": "%s", "draft": %s, "prerelease": %s, "published_at": %s, "assets": [%s]}' \
    "$tag" "$draft" "$prerelease" "$published_at" "$assets"
}

# check <files of the case> [<argument>]...
# Runs the check against the files. Sets `said` and `status`.
check() {
  said="$(PATH="$TEST_ROOT/bin:$PATH" FAKE_GITHUB="$1" bash "$ROOT_DIR/scripts/rollback.sh" "${@:2}" 2>&1)" && status=0 || status=$?
}

expect() {
  [[ "$status" == "$1" ]] || fail "exit $status, expected $1: $said"
  [[ "$said" == *"$2"* ]] || fail "expected '$2' in: $said"
}

github() {
  mkdir -p "$TEST_ROOT/$1"
  echo "$TEST_ROOT/$1"
}

nothing_published_passes() {
  local files
  files="$(github nothing)"
  echo '[[]]' >"$files/releases.json"
  check "$files"
  expect 0 "no release is published"
  [[ "$said" == "[rollback] reads the releases on GitHub; it changes and removes nothing"* ]] ||
    fail "the first line says what the script does not do: $said"

  # A draft is not for users, and its assets may still change.
  echo "[[$(release v0.3.0 true -)]]" >"$files/releases.json"
  check "$files"
  expect 0 "no release is published"
}

complete_releases_pass() {
  local files
  files="$(github complete)"
  # Two pages of the API.
  echo "[[$(release v0.3.0 false 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA" Vapor-linux-x64.deb "$OTHER_SHA")], [$(release v0.2.0 false 2 Vapor-macos-arm64.pkg "$OTHER_SHA")]]" >"$files/releases.json"
  printf '%s  %s\n' "$OTHER_SHA" Vapor-linux-x64.deb "$INSTALLER_SHA" Vapor-macos-arm64.pkg >"$files/asset-1"
  printf '%s  %s\n' "$OTHER_SHA" Vapor-macos-arm64.pkg >"$files/asset-2"
  check "$files"
  expect 0 "v0.3.0: every installer is there"
  expect 0 "v0.2.0: every installer is there"
}

# One good release next to a damaged one does not hide it.
damaged_releases_fail() {
  local files
  files="$(github damaged)"
  echo "[[$(release v0.6.0 false 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA"), \
    $(release v0.5.0 false 1), \
    $(release v0.4.0 false 1 Vapor-macos-arm64.pkg "$OTHER_SHA"), \
    $(release v0.3.0 false 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA" notes.txt "$OTHER_SHA"), \
    $(release v0.2.0 false - Vapor-macos-arm64.pkg "$INSTALLER_SHA"), \
    $(release v0.1.0 false 2)]]" >"$files/releases.json"
  printf '%s  %s\n' "$INSTALLER_SHA" Vapor-macos-arm64.pkg >"$files/asset-1"
  : >"$files/asset-2"
  check "$files"
  expect 1 "v0.6.0: every installer is there"
  expect 1 "v0.5.0: Vapor-macos-arm64.pkg is missing"
  expect 1 "v0.4.0: Vapor-macos-arm64.pkg does not match Checksums.txt"
  expect 1 "v0.3.0: notes.txt is not in Checksums.txt"
  expect 1 "v0.2.0: Checksums.txt is missing"
  expect 1 "v0.1.0: Checksums.txt names no installer"
}

# The draft of one tag, next to a draft and a published release that are
# damaged and do not count.
one_draft_is_checked() {
  local files
  files="$(github draft)"
  echo "[[$(release v0.4.0 true 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA"), \
    $(release v0.3.0 true 1), \
    $(release v0.2.0 false -)]]" >"$files/releases.json"
  printf '%s  %s\n' "$INSTALLER_SHA" Vapor-macos-arm64.pkg >"$files/asset-1"
  check "$files" --draft v0.4.0
  expect 0 "v0.4.0: every installer is there"
  check "$files" --draft v0.3.0
  expect 1 "v0.3.0: Vapor-macos-arm64.pkg is missing"
  expect 1 "do not publish this draft"
  # A published release is not a draft that can still be corrected.
  check "$files" --draft v0.2.0
  expect 1 "there is no draft of v0.2.0"
  check "$files" --draft
  expect 2 "usage:"
}

# The output is the tag alone, because the release gate reads it.
the_last_release_with_an_asset_is_named() {
  local files
  files="$(github last)"
  # The newest publish is a prerelease on the second page, and its tag
  # sorts as text below an older one. The release after it has no
  # installer, and the draft is not out.
  echo "[[$(release v0.12.0 true 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA"), \
    $(day=02 release v0.9.0 false 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA")], \
    [$(day=03 release v0.10.0-rc.1 false 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA"), \
    $(day=04 release v0.11.0 false 1 Vapor-macos.zip "$OTHER_SHA"), \
    $(day=01 release v0.8.0 false 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA")]]" >"$files/releases.json"
  check "$files" --last Vapor-macos-arm64.pkg
  [[ "$status" == 0 && "$said" == v0.10.0-rc.1 ]] || fail "exit $status, expected v0.10.0-rc.1 alone: $said"

  # No published release holds the asset.
  echo "[[$(release v0.5.0 true 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA"), \
    $(release v0.4.0 false 1 Vapor-macos.zip "$OTHER_SHA")]]" >"$files/releases.json"
  check "$files" --last Vapor-macos-arm64.pkg
  [[ "$status" == 0 && -z "$said" ]] || fail "exit $status, expected no output: $said"

  rm "$files/releases.json"
  check "$files" --last Vapor-macos-arm64.pkg
  expect 1 "cannot read the list of releases from GitHub: HTTP 404"
  check "$files" --last
  expect 2 "usage:"
}

an_unreadable_github_fails() {
  local files
  files="$(github unreadable)"
  check "$files"
  expect 1 "cannot read the list of releases from GitHub: HTTP 404"

  echo "[[$(release v0.2.0 false 1 Vapor-macos-arm64.pkg "$INSTALLER_SHA")]]" >"$files/releases.json"
  check "$files"
  expect 1 "cannot read Checksums.txt of v0.2.0 from GitHub: HTTP 404"
}

run_cases rollback-test "$TEST_ROOT" \
  nothing_published_passes \
  complete_releases_pass \
  damaged_releases_fail \
  one_draft_is_checked \
  the_last_release_with_an_asset_is_named \
  an_unreadable_github_fails

echo "[rollback-test] OK"
