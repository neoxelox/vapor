#!/usr/bin/env bash
# scripts/changelog.sh keeps the lines of the next version in a file for each pull
# request, and puts them into CHANGELOG.md at a release.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# Git tells a hook that runs this test which repository it is in.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true)
unset GITHUB_ACTIONS GITHUB_EVENT_NAME
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "${TEST_ROOT:?}"' EXIT
mkdir "$TEST_ROOT/logs"

# A repository with a changelog, on the branch `main`, which is `origin/main` too.
prepare() {
  here="$TEST_ROOT/$1"
  mkdir -p "$here/scripts" "$here/.changelogs" "$here/core/daemon/src"
  cp "$ROOT_DIR/scripts/changelog.sh" "$here/scripts/"
  git init --quiet --initial-branch=main "$here"
  cd "$here"
  echo "How to write one." >.changelogs/README.md
  echo 1.0.0 >VERSION
  echo "fn main() {}" >core/daemon/src/main.rs
  cat >CHANGELOG.md <<'TEXT'
# Changelog

All notable changes.

## [Unreleased]

What the next version has.

### Added

- An old line that waits.

### Fixed

- Another old line.

## [1.0.0] - 2026-01-01

### Added

- The first one.
TEXT
  commit start
  on_main
}

commit() { git add -A && git commit --quiet -m "$1"; }
on_main() { git update-ref refs/remotes/origin/main HEAD; }

changelog() { # what the script prints, and `status`
  status=0
  out="$(./scripts/changelog.sh "$@" 2>&1)" || status=$?
}

# The checkout of a pull request: the merge of the branch into `main`.
as_a_pull_request() {
  local head
  head="$(git rev-parse HEAD)"
  git checkout --quiet --detach origin/main
  git merge --quiet --no-ff --no-edit "$head"
  status=0
  out="$(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=pull_request ./scripts/changelog.sh check 2>&1)" || status=$?
}

is() { [[ "$status" == "$1" ]] || fail "status $status and not $1: $out"; }
says() { [[ "$out" == *"$1"* ]] || fail "it does not say \`$1\`: $out"; }

case_a_file_with_a_wrong_form_is_red() {
  prepare form
  local wrong right
  for right in $'### Fixed\n\n- A line.\n' $'### Added\n- One.\n- Two.\n\n### Removed\n\n- Three.' \
    'Nothing that a user notices: the tests alone changed.'; do
    printf '%s' "$right" >.changelogs/a-change.md
    changelog check
    is 0
  done
  for wrong in '' '- A line with no section.' $'### Fixed\n' $'### Fixed\n\nNo dash.' $'### Bugs\n\n- A line.' \
    $'## Fixed\n\n- A line.' $'### Fixed\n\n### Added\n\n- A line.' $'### Fixed\n- A.\n### Fixed\n- B.' \
    'Nothing that a user notices:' "$(printf '### Fixed\n- %0301d' 0)"; do
    printf '%s' "$wrong" >.changelogs/a-change.md
    changelog check
    is 1
    says ".changelogs/a-change.md: "
    says "A file has \`### Added\`"
  done
  printf '### Fixed\n- %0300d' 0 >.changelogs/a-change.md
  changelog check
  is 0
  rm .changelogs/a-change.md
  for wrong in A-Change.md a_change.md a-change.txt .hidden.md; do
    printf '### Fixed\n- A line.' >".changelogs/$wrong"
    changelog check
    is 1
    rm ".changelogs/$wrong"
  done
  # What an editor and the Finder leave is no line.
  touch .changelogs/.a-change.md.swp .changelogs/.DS_Store
  changelog check
  is 0
}

case_a_change_of_what_ships_needs_a_file() {
  prepare needs
  git switch --quiet -c work
  echo "// more" >>core/daemon/src/main.rs
  commit change
  # The change is not complete yet, so a commit only hears of it.
  changelog check
  is 0
  says "before the pull request opens: this changes what ships (core/daemon/src/main.rs)"
  as_a_pull_request
  is 1
  says "this changes what ships (core/daemon/src/main.rs)"

  git switch --quiet work
  echo "Nothing that a user notices: a comment." >.changelogs/work.md
  commit "say so"
  changelog check
  is 0
  [[ -z "$out" ]] || fail "it says something: $out"
  as_a_pull_request
  is 0

  # A file that is gone is none.
  on_main
  git switch --quiet -c later
  git rm --quiet .changelogs/work.md
  echo "// again" >>core/daemon/src/main.rs
  commit "take it out"
  as_a_pull_request
  is 1
}

case_a_test_a_document_or_a_script_needs_none() {
  prepare others
  git switch --quiet -c work
  local file
  for file in core/daemon/tests/one.rs core/daemon/src/runtime_late_tests.rs core/providers/src/gdrive/tests.rs \
    core/platform/src/fs_watch/contract.rs core/platform/src/fs_watch/fake.rs \
    core/providers/src/gdrive/tests/twins.rs core/daemon/README.md apps/macos/Tests/One.swift docs/one.md scripts/try.sh \
    assets/source/one.png assets/web/head.html assets/github/one.png assets/README.md; do
    mkdir -p "$(dirname "$file")"
    echo one >"$file"
  done
  commit change
  as_a_pull_request
  is 0
  for file in apps/macos/Sources/Vapor/One.swift core/daemon/Cargo.toml core/shared/src/contests.rs scripts/build.sh \
    assets/locales/en.json assets/macos/Vapor.icon/icon.json; do
    git switch --quiet work
    mkdir -p "$(dirname "$file")"
    echo one >"$file"
    commit "$file"
    as_a_pull_request
    is 1
    says "$file"
    git switch --quiet work
    git reset --quiet --hard HEAD^
  done
}

# For now it counts like a file. When `A_LINE_THERE_COUNTS` goes, the first half of
# this case goes too.
case_a_line_in_the_changelog_itself() {
  prepare direct
  git switch --quiet -c work
  echo "// more" >>core/daemon/src/main.rs
  python3 - <<'PY'
text = open("CHANGELOG.md").read()
open("CHANGELOG.md", "w").write(text.replace("- Another old line.", "- Another old line.\n- A new line."))
PY
  commit direct
  as_a_pull_request
  is 0
  git switch --quiet work
  grep -qx "A_LINE_THERE_COUNTS = True" scripts/changelog.sh || fail "the script has no such line"
  sed 's/^A_LINE_THERE_COUNTS = True$/A_LINE_THERE_COUNTS = False/' "$ROOT_DIR/scripts/changelog.sh" >scripts/changelog.sh
  commit later
  as_a_pull_request
  is 1
  says "and not into CHANGELOG.md"
  says "this changes what ships"
  # A correction of a version that is out is no new line.
  git switch --quiet work
  git reset --quiet --hard origin/main
  cp "$ROOT_DIR/scripts/changelog.sh" scripts/
  python3 - <<'PY'
text = open("CHANGELOG.md").read()
open("CHANGELOG.md", "w").write(text.replace("- The first one.", "- The very first one.").replace("What the next", "All that the next"))
PY
  sed 's/^A_LINE_THERE_COUNTS = True$/A_LINE_THERE_COUNTS = False/' "$ROOT_DIR/scripts/changelog.sh" >scripts/changelog.sh
  commit correct
  as_a_pull_request
  is 0
}

# A file that is there belongs to another change, and a line in two places comes
# out two times.
case_a_file_of_another_change_is_no_file() {
  prepare another
  printf '### Added\n\n- The line of the first change.\n' >.changelogs/keep-awake.md
  commit first
  on_main
  git switch --quiet -c fix/keep-awake
  echo "// more" >>core/daemon/src/main.rs
  printf '### Fixed\n\n- The line of the second change.\n' >.changelogs/keep-awake.md
  echo "More words." >>.changelogs/README.md
  commit second
  as_a_pull_request
  is 1
  says "has no file under .changelogs/"

  git switch --quiet fix/keep-awake
  git checkout --quiet main -- .changelogs
  printf '### Fixed\n\n- The line of the second change.\n' >.changelogs/keep-awake-again.md
  commit "a file of its own"
  as_a_pull_request
  is 0
  git switch --quiet fix/keep-awake
  python3 - <<'PY'
text = open("CHANGELOG.md").read()
open("CHANGELOG.md", "w").write(text.replace("- Another old line.", "- Another old line.\n- The line of the second change."))
PY
  commit "and in the old place"
  as_a_pull_request
  is 1
  says "a release has it two times"
}

case_a_checkout_with_no_parents_is_red() {
  prepare shallow
  status=0
  out="$(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=pull_request ./scripts/changelog.sh check 2>&1)" || status=$?
  is 1
  says "both parents"
  # A push to `main` and a tag have no pull request to look at.
  status=0
  out="$(GITHUB_ACTIONS=true GITHUB_EVENT_NAME=push ./scripts/changelog.sh check 2>&1)" || status=$?
  is 0
}

# Three changes, merged in another order than the one of their names.
three_changes() {
  printf '### Fixed\n\n- From b, the first merge.\n' >.changelogs/b.md
  commit b
  printf '### Fixed\n\n- From c.\n\n### Removed\n\n- Gone.\n' >.changelogs/c.md
  commit c
  printf '### Fixed\n\n- From a, the last merge.\n\n### Changed\n\n- Changed.\n' >.changelogs/a.md
  echo "Nothing that a user notices: tests." >.changelogs/d.md
  commit a
}

case_a_release_collects_the_files_in_the_order_of_the_merges() {
  prepare collect
  three_changes
  changelog show
  is 0
  says $'- Another old line.\n- From b, the first merge.\n- From c.\n- From a, the last merge.'
  changelog collect 1.1.0 2026-02-03
  is 0
  says "5 lines of 4 files"
  [[ "$(ls .changelogs)" == README.md ]] || fail "files are left: $(ls .changelogs)"
  [[ "$(cat CHANGELOG.md)" == "$(cat <<'TEXT'
# Changelog

All notable changes.

## [Unreleased]

What the next version has.

## [1.1.0] - 2026-02-03

### Added

- An old line that waits.

### Changed

- Changed.

### Fixed

- Another old line.
- From b, the first merge.
- From c.
- From a, the last merge.

### Removed

- Gone.

## [1.0.0] - 2026-01-01

### Added

- The first one.
TEXT
)" ]] || fail "$(cat CHANGELOG.md)"
  # With nothing new there is no section to make.
  changelog collect 1.2.0
  is 1
  says "nothing changed since the last version"
}

case_a_section_that_a_person_began_keeps_its_text() {
  prepare begun
  three_changes
  changelog collect 1.1.0 2026-02-03
  python3 - <<'PY'
text = open("CHANGELOG.md").read()
text = text.replace("## [1.1.0] - 2026-02-03\n", "## [1.1.0] - 2026-02-04\n\n**A sentence for the reader.**\n\n### Known limits\n\nSome.\n")
open("CHANGELOG.md", "w").write(text)
PY
  # One more change came in after that.
  printf '### Fixed\n\n- The late one.\n' >.changelogs/late.md
  changelog collect 1.1.0
  is 0
  # Their part stays where they put it.
  [[ "$(sed -n '/^## \[1.1.0\]/,/^## \[1.0.0\]/s/^### //p' CHANGELOG.md | tr '\n' ' ')" == "Known limits Added Changed Fixed Removed " ]] ||
    fail "another order: $(cat CHANGELOG.md)"
  grep -c '^## \[1.1.0\]' CHANGELOG.md | grep -qx 1 || fail "two sections: $(cat CHANGELOG.md)"
  out="$(cat CHANGELOG.md)"
  says "## [1.1.0] - 2026-02-04"
  says "**A sentence for the reader.**"
  says $'### Known limits\n\nSome.'
  says $'- From a, the last merge.\n- The late one.\n'
}

# The gate was red, so the version is prepared again: `main` still has each file, and
# CHANGELOG.md comes back from the release commit. A stop between the write and the
# removal leaves the same state.
case_a_version_that_is_prepared_again_has_each_line_one_time() {
  prepare again
  three_changes
  changelog collect 1.1.0 2026-02-03
  local first
  first="$(cat CHANGELOG.md)"
  git checkout --quiet HEAD -- .changelogs
  changelog collect 1.1.0
  is 0
  [[ "$(cat CHANGELOG.md)" == "$first" ]] || fail "the second time gives: $(cat CHANGELOG.md)"
  [[ "$(ls .changelogs)" == README.md ]] || fail "files are left: $(ls .changelogs)"
}

# No text of a person goes away, however they wrote the section.
case_a_section_of_any_form_loses_nothing() {
  prepare anyform
  python3 - <<'PY'
text = open("CHANGELOG.md").read()
text = text.replace("### Fixed\n\n- Another old line.\n", "### Fixed\n\n- Another old line.\n\n### Docs\n\n- A waiting document.\n")
text = text.replace("## [1.0.0]", """## [1.1.0] - 2026-02-04

### Fixed

<details>

- A line
  that goes on.

</details>

### Docs

- A document.

### Fixed

- The second list.

## [1.0.0]""")
open("CHANGELOG.md", "w").write(text)
PY
  printf '### Fixed\n\n- The new one.\n' >.changelogs/new.md
  changelog collect 1.1.0
  is 0
  out="$(cat CHANGELOG.md)"
  says $'- A line\n  that goes on.\n- Another old line.\n- The new one.\n\n</details>'
  says $'### Docs\n\n- A document.\n- A waiting document.\n'
  says $'### Fixed\n\n- The second list.\n'
  [[ "$(sed -n '/Unreleased/,/1.1.0/p' <<<"$out" | grep -c '^- ')" == 0 ]] || fail "lines still wait: $out"
}

case_what_waits() {
  prepare waits
  changelog waits
  [[ "$status $out" == "0 yes" ]] || fail "two old lines wait: $status $out"
  changelog collect 1.1.0
  changelog waits
  [[ "$status $out" == "0 no" ]] || fail "nothing waits: $status $out"
  printf '### Fixed\n\n- A line.\n' >.changelogs/one.md
  changelog waits
  [[ "$status $out" == "0 yes" ]] || fail "a file waits: $status $out"
}

case_a_wrong_file_stops_the_release() {
  prepare stops
  printf 'no form\n' >.changelogs/one.md
  before="$(cat CHANGELOG.md)"
  changelog collect 1.1.0
  is 1
  [[ -e .changelogs/one.md && "$(cat CHANGELOG.md)" == "$before" ]] || fail "it changed something"
}

# The pull request of a release writes CHANGELOG.md, and leaves no file.
case_the_pull_request_of_a_release() {
  prepare release
  three_changes
  on_main
  git switch --quiet -c release/v1.1.0
  ./scripts/changelog.sh collect 1.1.0 2026-02-03 >/dev/null
  echo 1.1.0 >VERSION
  commit "release: v1.1.0"
  as_a_pull_request
  is 0
  git switch --quiet release/v1.1.0
  printf '### Fixed\n\n- Too late.\n' >.changelogs/late.md
  commit late
  as_a_pull_request
  is 1
  says "a release leaves no file under .changelogs/: late.md"

  # A revert brings the files back, and that is right.
  git switch --quiet release/v1.1.0
  git reset --quiet --hard HEAD^
  on_main
  git switch --quiet -c revert
  git revert --no-edit HEAD >/dev/null
  as_a_pull_request
  is 0
  # Another number in VERSION makes no release, so the change needs its line.
  git switch --quiet -c number origin/main
  echo 9.9.9 >VERSION
  echo "// more" >>core/daemon/src/main.rs
  commit number
  as_a_pull_request
  is 1
  says "this changes what ships"
}

# Who calls the script: each form of lint, and the workflow at a tag.
case_nobody_forgets_it() {
  prepare callers
  grep -Fxq '  "$ROOT_DIR/scripts/changelog.sh" check' "$ROOT_DIR/scripts/lint.sh" || fail "lint.sh does not ask"
  python3 -I - "$ROOT_DIR/.github/workflows/release.yml" >step.py <<'PY'
import re, sys, textwrap
text = open(sys.argv[1], encoding="utf-8").read()
step = text[text.index("- name: Validate changelog section matches tag") :]
print(textwrap.dedent(re.search(r"python3 - <<'PY'\n(.*?)\n +PY\n", step, re.S)[1]))
PY
  RELEASE_VERSION=1.0.0 python3 step.py || fail "the step at a tag refuses a clean release"
  printf '### Fixed\n\n- A line.\n' >.changelogs/one.md
  status=0
  out="$(RELEASE_VERSION=1.0.0 python3 step.py 2>&1)" || status=$?
  is 1
  says "one.md"
}

case_a_wrong_call() {
  prepare calls
  local call
  for call in "" "check now" "collect" "publish" "collect 1.1.0 today"; do
    # shellcheck disable=SC2086
    changelog $call
    [[ "$status" != 0 ]] || fail "\`$call\` passed: $out"
  done
}

run_cases changelog "$TEST_ROOT/logs" \
  case_a_file_with_a_wrong_form_is_red \
  case_a_change_of_what_ships_needs_a_file \
  case_a_test_a_document_or_a_script_needs_none \
  case_a_line_in_the_changelog_itself \
  case_a_checkout_with_no_parents_is_red \
  case_a_release_collects_the_files_in_the_order_of_the_merges \
  case_a_section_that_a_person_began_keeps_its_text \
  case_a_version_that_is_prepared_again_has_each_line_one_time \
  case_a_section_of_any_form_loses_nothing \
  case_what_waits \
  case_a_wrong_file_stops_the_release \
  case_the_pull_request_of_a_release \
  case_nobody_forgets_it \
  case_a_file_of_another_change_is_no_file \
  case_a_wrong_call
echo "[changelog] all cases passed"
