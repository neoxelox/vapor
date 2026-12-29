#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SOURCE_SCRIPT="$ROOT_DIR/scripts/version.sh"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# These tests build isolated fixture repos via `git init`. When the test runs
# inside a parent `git` operation (e.g. the project's pre-commit hook), git
# exports GIT_DIR / GIT_WORK_TREE / GIT_INDEX_FILE / etc. into the hook's
# environment. Those override `git -C "$repo"` and cause `git init` to
# "re-init" the parent repo instead of the temp dir, which breaks every
# fixture-based assertion. Drop them so child `git` invocations resolve
# their repo from the cwd / -C path like a fresh shell would.
# Git has the list of those variables; the names after it are for a
# git that has none.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true) \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_COMMON_DIR GIT_NAMESPACE GIT_PREFIX GIT_CONFIG_PARAMETERS \
  GIT_CONFIG_COUNT

# Isolate config-driven git behavior too: a contributor's global
# `commit.gpgsign = true` (without a usable key) or a `core.hooksPath`
# that rejects these commits would fail every fixture commit, and thus
# the required `./scripts/test.sh` gate, for reasons unrelated to the
# code under test. (git >= 2.32 honors these overrides.)
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

export GIT_AUTHOR_NAME="Vapor Test"
export GIT_AUTHOR_EMAIL="vapor-tests@example.com"
export GIT_COMMITTER_NAME="$GIT_AUTHOR_NAME"
export GIT_COMMITTER_EMAIL="$GIT_AUTHOR_EMAIL"

# The fixtures are made in command substitutions, which are subshells:
# one directory made here holds them all, so the cleanup sees each one.
TEST_ROOT="$(mktemp -d)"

cleanup() {
  rm -rf "$TEST_ROOT"
}

trap cleanup EXIT

assert_equals() {
  local actual="$1"
  local expected="$2"
  local context="$3"

  if [[ "$actual" != "$expected" ]]; then
    fail "$context: expected '$expected' but got '$actual'"
  fi
}

assert_contains() {
  local haystack="$1"
  local needle="$2"
  local context="$3"

  if [[ "$haystack" != *"$needle"* ]]; then
    fail "$context: missing '$needle'"
  fi
}

assert_not_contains() {
  local haystack="$1"
  local needle="$2"
  local context="$3"

  if [[ "$haystack" == *"$needle"* ]]; then
    fail "$context: unexpected '$needle'"
  fi
}

# Each fixture is a work repository in a directory of its own, so a
# bare repository can stand next to it as its origin.
#
# Bash turns off errexit in a command substitution, so a helper that runs
# in one turns it on again: else a failed step goes unseen.
make_repo() {
  set -e
  local version="$1"
  local base repo

  base="$(mktemp -d "$TEST_ROOT/repo.XXXXXX")"
  repo="$base/work"

  mkdir -p "$repo/scripts"
  cp "$SOURCE_SCRIPT" "$repo/scripts/version.sh"
  cp "$ROOT_DIR/scripts/changelog.sh" "$repo/scripts/"
  chmod +x "$repo/scripts/version.sh"

  cat > "$repo/VERSION" <<EOF
$version
EOF

  cat > "$repo/Cargo.toml" <<EOF
[workspace]
members = []
resolver = "2"

[workspace.package]
version = "$version"
EOF

  cat > "$repo/CHANGELOG.md" <<'EOF'
# Changelog

## [Unreleased]
EOF

  git -C "$repo" init -b main >/dev/null
  git -C "$repo" add VERSION Cargo.toml CHANGELOG.md scripts
  git -C "$repo" commit -m "chore: seed version test fixture" >/dev/null

  printf '%s\n' "$repo"
}

# A bare repository as the origin of the fixture, which stands in for
# GitHub. Only a test that reaches a release step needs it.
add_origin() {
  local repo="$1"
  git init -q --bare -b main "$(origin_of "$repo")"
  git -C "$repo" remote add origin "$(origin_of "$repo")"
  git -C "$repo" push -q origin HEAD:refs/heads/main
}

make_published_repo() {
  set -e
  local repo
  repo="$(make_repo "$1")"
  add_origin "$repo"
  printf '%s\n' "$repo"
}

origin_of() {
  printf '%s/origin.git\n' "$(dirname "$1")"
}

# Prints a tree: tree-ish $2 with the file $3 set to the text $4. A
# temporary index builds it, so no checkout is needed.
tree_with_file() {
  set -e
  local repo="$1" base="$2" path="$3" text="$4" index blob tree
  index="$(dirname "$repo")/index.tmp"
  rm -f "$index"
  GIT_INDEX_FILE="$index" git -C "$repo" read-tree "$base"
  blob="$(printf '%s\n' "$text" | git -C "$repo" hash-object -w --stdin)"
  GIT_INDEX_FILE="$index" git -C "$repo" update-index --add --cacheinfo "100644,$blob,$path"
  tree="$(GIT_INDEX_FILE="$index" git -C "$repo" write-tree)"
  rm -f "$index"
  printf '%s\n' "$tree"
}

# Lands one commit on origin's main that sets the file $2 to the text
# $3, with the subject $4, and prints it. The fixtures act as GitHub
# with plumbing, which costs a fraction of a second clone.
land_commit() {
  set -e
  local repo="$1" path="$2" text="$3" subject="$4" tree commit
  git -C "$repo" fetch -q --no-tags origin
  tree="$(tree_with_file "$repo" refs/remotes/origin/main "$path" "$text")"
  commit="$(git -C "$repo" commit-tree "$tree" -p refs/remotes/origin/main -m "$subject")"
  git -C "$repo" push -q origin "$commit:refs/heads/main"
  printf '%s\n' "$commit"
}

# Lands a commit of another pull request on origin's main, and prints it.
land_other_change() {
  land_commit "$1" "other-$2.txt" "$2" "fix: another change (#$2)"
}

# Merges the release branch into origin's main as GitHub squashes a
# pull request: one commit on top of main, whose subject is the title
# and the number. Prints that commit. With a fourth argument, VERSION
# holds that text in the merged commit.
squash_merge() {
  set -e
  local repo="$1" version="$2" number="$3" merged_version="${4:-}"
  local branch="release/v$version" tree commit
  git -C "$repo" fetch -q --no-tags origin
  tree="$(git -C "$repo" merge-tree --write-tree refs/remotes/origin/main "refs/heads/$branch")" \
    || fail "the squash merge of $branch does not apply"
  if [[ -n "$merged_version" ]]; then
    tree="$(tree_with_file "$repo" "$tree" VERSION "$merged_version")"
  fi
  commit="$(git -C "$repo" commit-tree "$tree" -p refs/remotes/origin/main -m "release: v$version (#$number)")"
  git -C "$repo" push -q origin "$commit:refs/heads/main"
  printf '%s\n' "$commit"
}

# Squash-merges the prepared release and brings the local main up to
# it, ready for the next release.
land_release() {
  local repo="$1" version="$2" number="$3"
  squash_merge "$repo" "$version" "$number" >/dev/null
  git -C "$repo" switch -q main
  git -C "$repo" fetch -q origin
  git -C "$repo" merge -q --ff-only origin/main
}

# A fixture with one member crate and a lockfile, so the lockfile
# checks have something to read. The crate has no dependency, so cargo
# never needs the network.
make_repo_with_member() {
  set -e
  local version="$1"
  local repo

  repo="$(make_repo "$version")"

  cat > "$repo/Cargo.toml" <<EOF
[workspace]
members = ["crates/demo"]
resolver = "2"

[workspace.package]
version = "$version"
EOF

  mkdir -p "$repo/crates/demo/src"
  cat > "$repo/crates/demo/Cargo.toml" <<'EOF'
[package]
name = "vapor-demo"
version.workspace = true
edition = "2021"
EOF
  : > "$repo/crates/demo/src/lib.rs"

  cat > "$repo/Cargo.lock" <<EOF
# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 4

[[package]]
name = "vapor-demo"
version = "$version"
EOF

  git -C "$repo" add Cargo.toml Cargo.lock crates
  git -C "$repo" commit -m "chore: add a member crate" >/dev/null

  printf '%s\n' "$repo"
}

lock_version() {
  python3 - "$1/Cargo.lock" <<'PY'
from pathlib import Path
import sys

lines = Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
for index, line in enumerate(lines):
    if line.strip() == 'name = "vapor-demo"':
        print(lines[index + 1].split("=", 1)[1].strip().strip('"'))
        break
PY
}

# Runs a version.sh command that must fail, and checks the message and
# that VERSION did not move.
assert_refused() {
  local repo="$1" needle="$2" context="$3" before output
  shift 3
  before="$(tr -d '[:space:]' < "$repo/VERSION")"

  if output="$(cd "$repo" && ./scripts/version.sh "$@" 2>&1)"; then
    fail "$context: the command unexpectedly succeeded"
  fi

  assert_contains "$output" "$needle" "$context"
  assert_equals "$(tr -d '[:space:]' < "$repo/VERSION")" "$before" "$context VERSION"
}

write_changelog_entry() {
  local repo="$1"
  local version="$2"

  cat > "$repo/CHANGELOG.md" <<EOF
# Changelog

## [Unreleased]

## [$version] - 2026-03-10

- Release preparation.
EOF
}

cargo_version() {
  python3 - "$1/Cargo.toml" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
for line in path.read_text(encoding="utf-8").splitlines():
    stripped = line.strip()
    if stripped.startswith("version = "):
        print(stripped.split("=", 1)[1].strip().strip('"'))
        break
PY
}

test_rejects_dirty_worktree_except_changelog() {
  local repo output version
  repo="$(make_repo "0.1.0")"
  write_changelog_entry "$repo" "0.2.0"
  printf 'extra\n' > "$repo/notes.txt"

  if output="$(cd "$repo" && ./scripts/version.sh set 0.2.0 2>&1)"; then
    fail "dirty worktree release unexpectedly succeeded"
  fi

  assert_contains "$output" "clean worktree except CHANGELOG.md" "dirty worktree error"
  version="$(tr -d '[:space:]' < "$repo/VERSION")"
  assert_equals "$version" "0.1.0" "dirty worktree VERSION"
}

test_requires_matching_changelog_entry() {
  local repo output version
  repo="$(make_repo "0.1.0")"

  if output="$(cd "$repo" && ./scripts/version.sh set 0.2.0 2>&1)"; then
    fail "release without changelog entry unexpectedly succeeded"
  fi

  assert_contains "$output" "CHANGELOG.md missing section for [0.2.0]" "changelog gate"
  version="$(tr -d '[:space:]' < "$repo/VERSION")"
  assert_equals "$version" "0.1.0" "missing changelog VERSION"
}

# The lines of the version come from the files of the pull requests, and a person
# reads them before the release commit.
test_collects_the_changelog_files_first() {
  local repo output
  repo="$(make_published_repo "0.1.0")"
  cp "$ROOT_DIR/scripts/changelog.sh" "$repo/scripts/"
  mkdir "$repo/.changelogs"
  echo "How to write one." >"$repo/.changelogs/README.md"
  printf '### Fixed\n\n- A line of a pull request.\n' >"$repo/.changelogs/a-change.md"
  git -C "$repo" add -A
  git -C "$repo" commit -qm "fix: a change"

  # Another commit can hold one more file.
  assert_refused "$repo" "origin/main" "a main that is not on GitHub" set 0.2.0
  [[ -f "$repo/.changelogs/a-change.md" ]] || fail "it collected on another main"

  git -C "$repo" push -q origin main
  assert_refused "$repo" "read the section [0.2.0]" "the first call" set 0.2.0
  assert_contains "$(cat "$repo/CHANGELOG.md")" "- A line of a pull request." "the collected line"
  assert_equals "$(ls "$repo/.changelogs")" "README.md" "the files after the first call"

  # Half of it undone: the lines would be nowhere.
  cp "$repo/CHANGELOG.md" "$repo/../collected.md"
  git -C "$repo" restore CHANGELOG.md
  assert_refused "$repo" "git restore --staged --worktree .changelogs" "a changelog without the lines" set 0.2.0
  git -C "$repo" rm -q --cached .changelogs/a-change.md
  assert_refused "$repo" "git restore --staged --worktree .changelogs" "the same with a staged removal" set 0.2.0
  mv "$repo/../collected.md" "$repo/CHANGELOG.md"

  output="$(cd "$repo" && ./scripts/version.sh set 0.2.0)"
  assert_equals "$(git -C "$repo" status --porcelain)" "" "the checkout after the release commit"
  assert_equals "$(git -C "$repo" show --format= --name-status HEAD | tr '\t\n' ' ,')" \
    "D .changelogs/a-change.md,M CHANGELOG.md,M Cargo.toml,M VERSION," "the release commit"
}

# The lines that wait in `Unreleased` move too, with no file at all.
test_collects_the_lines_of_unreleased() {
  local repo
  repo="$(make_published_repo "0.1.0")"
  printf '# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- An old line.\n' >"$repo/CHANGELOG.md"
  git -C "$repo" commit -qam "fix: a change"
  git -C "$repo" push -q origin main
  assert_refused "$repo" "read the section [0.2.0]" "lines with no file" set 0.2.0
  (cd "$repo" && ./scripts/version.sh set 0.2.0 >/dev/null)
  assert_contains "$(git -C "$repo" show HEAD:CHANGELOG.md | sed -n '/0.2.0/,$p')" "- An old line." "the line in its version"
}

# Another pull request came in before the one of the release: its line is in no
# version, and a tag never moves.
test_tags_no_commit_with_a_file_that_is_left() {
  local repo
  repo="$(make_published_repo "0.1.0")"
  write_changelog_entry "$repo" "0.2.0"
  (cd "$repo" && ./scripts/version.sh set 0.2.0 >/dev/null)
  git -C "$repo" switch -q main
  git -C "$repo" merge -q --squash release/v0.2.0
  mkdir "$repo/.changelogs"
  echo "How to write one." >"$repo/.changelogs/README.md"
  printf '### Fixed\n\n- Too late.\n' >"$repo/.changelogs/late.md"
  git -C "$repo" add -A
  git -C "$repo" commit -qm "release: v0.2.0 (#2)"
  git -C "$repo" push -q origin main
  assert_refused "$repo" "still has .changelogs/late.md" "a tag with a line that is left" tag
  assert_refused "$repo" "still has .changelogs/late.md" "the same after a gate" tag --gated HEAD
}

test_set_commits_on_a_release_branch_and_leaves_main() {
  local repo output main_before origin_before
  repo="$(make_published_repo "0.1.0")"
  write_changelog_entry "$repo" "0.2.0"
  main_before="$(git -C "$repo" rev-parse main)"
  origin_before="$(git -C "$repo" ls-remote origin)"

  output="$(cd "$repo" && ./scripts/version.sh set 0.2.0)"

  assert_equals "$(tr -d '[:space:]' < "$repo/VERSION")" "0.2.0" "stable set VERSION"
  assert_equals "$(cargo_version "$repo")" "0.2.0" "stable set Cargo.toml"
  assert_equals "$(git -C "$repo" branch --show-current)" "release/v0.2.0" "stable set branch"
  assert_equals "$(git -C "$repo" log -1 --format=%s)" "release: v0.2.0" "stable set commit subject"
  assert_equals "$(git -C "$repo" rev-parse HEAD^)" "$main_before" "stable set base"
  assert_equals "$(git -C "$repo" status --short)" "" "stable set worktree"

  # main, the refs of the origin, and the tags stay as they were.
  assert_equals "$(git -C "$repo" rev-parse main)" "$main_before" "stable set main"
  assert_equals "$(git -C "$repo" ls-remote origin)" "$origin_before" "stable set origin refs"
  assert_equals "$(git -C "$repo" tag --list)" "" "stable set tags"
  if git -C "$repo" rev-parse --abbrev-ref '@{u}' >/dev/null 2>&1; then
    fail "stable set: the release branch tracks a remote branch"
  fi

  assert_contains "$output" "./scripts/release.sh" "stable set gate step"
  assert_contains "$output" "git push origin refs/heads/release/v0.2.0:refs/heads/release/v0.2.0" "stable set push command"
  assert_contains "$output" 'gh pr create --base main --head release/v0.2.0 --title "release: v0.2.0"' "stable set pull request command"
  assert_contains "$output" "./scripts/version.sh tag" "stable set tag step"
  assert_not_contains "$output" "--follow-tags" "stable set push command"
  assert_not_contains "$output" "refs/heads/main" "stable set push command"
}

test_prerelease_command_moves_along_the_current_prerelease() {
  local repo version branch
  repo="$(make_published_repo "0.2.0-beta.2")"
  write_changelog_entry "$repo" "0.2.0-beta.3"

  (cd "$repo" && ./scripts/version.sh prerelease beta >/dev/null)

  version="$(tr -d '[:space:]' < "$repo/VERSION")"
  assert_equals "$version" "0.2.0-beta.3" "prerelease VERSION"
  assert_equals "$(cargo_version "$repo")" "0.2.0-beta.3" "prerelease Cargo.toml"
  branch="$(git -C "$repo" branch --show-current)"
  assert_equals "$branch" "release/v0.2.0-beta.3" "prerelease branch"

  # A later track starts at 1.
  land_release "$repo" "0.2.0-beta.3" 7
  write_changelog_entry "$repo" "0.2.0-rc.1"
  (cd "$repo" && ./scripts/version.sh prerelease rc >/dev/null)
  assert_equals "$(tr -d '[:space:]' < "$repo/VERSION")" "0.2.0-rc.1" "next track VERSION"
}

test_refuses_a_version_that_sorts_lower() {
  local repo

  # A prerelease of a version that is already out sorts below it.
  repo="$(make_repo "0.2.0")"
  write_changelog_entry "$repo" "0.2.0-rc.1"
  assert_refused "$repo" "is stable" "prerelease on a stable version" prerelease rc
  assert_refused "$repo" "sorts below the current" "set to a prerelease of the current version" set 0.2.0-rc.1
  write_changelog_entry "$repo" "0.1.9"
  assert_refused "$repo" "sorts below the current" "set to a lower version" set 0.1.9

  # An earlier track of the same base sorts below a later one.
  repo="$(make_repo "0.2.0-beta.1")"
  write_changelog_entry "$repo" "0.2.0-alpha.2"
  assert_refused "$repo" "sorts below the current" "back to an earlier track" prerelease alpha 2
  write_changelog_entry "$repo" "0.2.0-beta.1"
  assert_refused "$repo" "VERSION is already" "same version" set 0.2.0-beta.1
}

test_refuses_a_number_with_a_leading_zero() {
  local repo
  repo="$(make_repo "0.2.0-rc.7")"
  write_changelog_entry "$repo" "0.2.0-rc.08"

  assert_refused "$repo" "invalid version '0.2.0-rc.08'" "leading zero in set" set 0.2.0-rc.08
  assert_refused "$repo" "no leading zero" "leading zero in prerelease" prerelease rc 08
  assert_refused "$repo" "invalid version '0.02.0'" "leading zero in the base" set 0.02.0
}

test_bump_moves_a_stable_version() {
  local repo
  repo="$(make_published_repo "0.1.4")"

  write_changelog_entry "$repo" "0.1.5"
  (cd "$repo" && ./scripts/version.sh bump patch >/dev/null)
  assert_equals "$(tr -d '[:space:]' < "$repo/VERSION")" "0.1.5" "bump patch"
  land_release "$repo" "0.1.5" 7

  write_changelog_entry "$repo" "0.2.0"
  (cd "$repo" && ./scripts/version.sh bump minor >/dev/null)
  assert_equals "$(tr -d '[:space:]' < "$repo/VERSION")" "0.2.0" "bump minor"
  land_release "$repo" "0.2.0" 8

  write_changelog_entry "$repo" "1.0.0"
  (cd "$repo" && ./scripts/version.sh bump major >/dev/null)
  assert_equals "$(tr -d '[:space:]' < "$repo/VERSION")" "1.0.0" "bump major"
  assert_equals "$(git -C "$repo" branch --show-current)" "release/v1.0.0" "bump major branch"

  assert_refused "$repo" "unsupported bump segment" "unknown segment" bump build
}

test_bump_refuses_a_prerelease() {
  local repo
  repo="$(make_repo "0.2.0-alpha.3")"
  write_changelog_entry "$repo" "0.2.1"

  # 0.2.1 from 0.2.0-alpha.3 would leave 0.2.0 unreleased.
  assert_refused "$repo" "would skip 0.2.0" "bump on a prerelease" bump patch
}

test_refuses_an_existing_tag_or_branch_and_another_base() {
  local repo main_before
  repo="$(make_published_repo "0.1.0")"
  write_changelog_entry "$repo" "0.2.0"
  main_before="$(git -C "$repo" rev-parse main)"

  git -C "$repo" tag v0.2.0
  assert_refused "$repo" "tag 'v0.2.0' already exists" "existing tag" set 0.2.0
  git -C "$repo" push -q origin refs/tags/v0.2.0
  git -C "$repo" tag -d v0.2.0 >/dev/null
  assert_refused "$repo" "tag 'v0.2.0' already exists on 'origin'" "existing tag on the origin" set 0.2.0
  git -C "$repo" push -q origin :refs/tags/v0.2.0

  git -C "$repo" branch release/v0.2.0
  assert_refused "$repo" "branch 'release/v0.2.0' already exists" "existing release branch" set 0.2.0
  git -C "$repo" push -q origin refs/heads/release/v0.2.0:refs/heads/release/v0.2.0
  git -C "$repo" branch -D release/v0.2.0 >/dev/null
  assert_refused "$repo" "branch 'release/v0.2.0' already exists on 'origin'" "existing release branch on the origin" set 0.2.0
  git -C "$repo" push -q origin :refs/heads/release/v0.2.0

  git -C "$repo" switch -q -c topic
  assert_refused "$repo" "must run from 'main'" "another branch" set 0.2.0
  git -C "$repo" switch -q main

  # A main behind the origin, then one ahead of it.
  land_other_change "$repo" 5 >/dev/null
  assert_refused "$repo" "a release starts from a 'main' that equals 'origin/main'" "main behind the origin" set 0.2.0
  git -C "$repo" fetch -q origin
  git -C "$repo" merge -q --ff-only origin/main
  git -C "$repo" commit -q --allow-empty -m "chore: a local commit"
  assert_refused "$repo" "a release starts from a 'main' that equals 'origin/main'" "main ahead of the origin" set 0.2.0

  assert_equals "$(git -C "$repo" branch --list 'release/*')" "" "no release branch after a refusal"
  assert_equals "$(git -C "$repo" rev-parse main~2)" "$main_before" "main after the refusals"
}

test_metadata_maps_each_track_to_an_apple_build_version() {
  local repo output
  local cases=("0.2.0-alpha.3:0.2.0a3:true" "0.2.0-beta.12:0.2.0b12:true" "0.2.0-rc.1:0.2.0fc1:true" "1.4.2:1.4.2:false")
  local entry version build prerelease

  for entry in "${cases[@]}"; do
    IFS=: read -r version build prerelease <<< "$entry"
    repo="$(make_repo "$version")"
    output="$(cd "$repo" && ./scripts/version.sh metadata)"

    assert_contains "$output" "VAPOR_VERSION=$version" "metadata version for $version"
    assert_contains "$output" "VAPOR_VERSION_TAG=v$version" "metadata tag for $version"
    assert_contains "$output" "VAPOR_RELEASE_VERSION=${version%%-*}" "metadata base for $version"
    assert_contains "$output" "VAPOR_APPLE_BUILD_VERSION=$build" "metadata build for $version"
    assert_contains "$output" "VAPOR_VERSION_IS_PRERELEASE=$prerelease" "metadata prerelease flag for $version"
  done
}

test_check_sync_reports_each_mismatch() {
  local repo output
  repo="$(make_repo_with_member "0.1.0")"

  (cd "$repo" && ./scripts/version.sh check-sync) || fail "check-sync failed on a fixture in sync"

  # The lockfile behind VERSION.
  sed -i.bak 's/^version = "0.1.0"$/version = "0.0.9"/' "$repo/Cargo.lock"
  if output="$(cd "$repo" && ./scripts/version.sh check-sync 2>&1)"; then
    fail "check-sync passed with a stale lockfile"
  fi
  assert_contains "$output" "Cargo.lock do not match VERSION 0.1.0: vapor-demo=0.0.9" "stale lockfile"
  mv "$repo/Cargo.lock.bak" "$repo/Cargo.lock"

  # The manifest behind VERSION.
  printf '0.3.0\n' > "$repo/VERSION"
  if output="$(cd "$repo" && ./scripts/version.sh check-sync 2>&1)"; then
    fail "check-sync passed with a stale manifest"
  fi
  assert_contains "$output" "Cargo.toml version '0.1.0' does not match VERSION '0.3.0'" "stale manifest"

  # sync brings the manifest and the lockfile to VERSION.
  output="$(cd "$repo" && CARGO_NET_OFFLINE=true ./scripts/version.sh sync)"
  assert_equals "$output" "0.3.0" "sync output"
  assert_equals "$(cargo_version "$repo")" "0.3.0" "sync Cargo.toml"
  assert_equals "$(lock_version "$repo")" "0.3.0" "sync Cargo.lock"
  (cd "$repo" && ./scripts/version.sh check-sync) || fail "check-sync failed after sync"
}

test_set_commits_the_lockfile() {
  local repo
  repo="$(make_repo_with_member "0.1.0")"
  add_origin "$repo"
  write_changelog_entry "$repo" "0.2.0"

  (cd "$repo" && CARGO_NET_OFFLINE=true ./scripts/version.sh set 0.2.0 >/dev/null)

  assert_equals "$(lock_version "$repo")" "0.2.0" "set Cargo.lock"
  assert_equals "$(git -C "$repo" status --short)" "" "set worktree with a lockfile"
  assert_contains "$(git -C "$repo" show --stat --format= HEAD)" "Cargo.lock" "lockfile in the release commit"
}

test_release_command_strips_the_prerelease_suffix() {
  local repo
  repo="$(make_published_repo "0.2.0-rc.1")"
  write_changelog_entry "$repo" "0.2.0"

  (cd "$repo" && ./scripts/version.sh release >/dev/null)

  assert_equals "$(tr -d '[:space:]' < "$repo/VERSION")" "0.2.0" "release VERSION"
  assert_equals "$(git -C "$repo" log -1 --format=%s)" "release: v0.2.0" "release commit subject"
  assert_equals "$(git -C "$repo" branch --show-current)" "release/v0.2.0" "release branch"
}

# Prepares v0.2.0 from v0.1.0 and leaves the checkout on its branch.
prepared_repo() {
  set -e
  local repo
  repo="$(make_published_repo "0.1.0")"
  write_changelog_entry "$repo" "0.2.0"
  (cd "$repo" && ./scripts/version.sh set 0.2.0 >/dev/null)
  printf '%s\n' "$repo"
}

test_tag_tags_the_squash_merged_release_commit() {
  local repo merged later output main_before
  repo="$(prepared_repo)"
  main_before="$(git -C "$repo" rev-parse main)"
  merged="$(squash_merge "$repo" "0.2.0" 42)"
  # A pull request that merges after the release keeps VERSION, and its
  # commit is not the one that gets the tag.
  later="$(land_other_change "$repo" 43)"

  output="$(cd "$repo" && ./scripts/version.sh tag)"

  assert_equals "$(git -C "$repo" rev-parse 'v0.2.0^{commit}')" "$merged" "tagged commit"
  assert_equals "$(git -C "$repo" cat-file -t v0.2.0)" "tag" "annotated tag"
  assert_equals "$(git -C "$repo" tag --list --format='%(contents:subject)' v0.2.0)" "release: v0.2.0" "tag message"
  assert_contains "$output" "push the tag alone when ready: git push origin refs/tags/v0.2.0" "tag push command"
  assert_not_contains "$output" "refs/heads/main" "tag push command"
  assert_equals "$(git -C "$repo" ls-remote --tags origin)" "" "tag step pushes nothing"
  assert_equals "$(git -C "$repo" rev-parse main)" "$main_before" "tag step leaves main"

  # The preflight check of the release workflow: a release commit with
  # or without the number of its pull request, and nothing else.
  (cd "$repo" && ./scripts/version.sh check-release v0.2.0) || fail "check-release refused the merged release commit"
  (cd "$repo" && ./scripts/version.sh check-release release/v0.2.0) || fail "check-release refused the prepared release commit"
  assert_refused "$repo" "is not the release commit of v0.2.0" "check-release on a later commit" check-release "$later"
  assert_refused "$repo" "is not the release commit of v0.1.0" "check-release on the base" check-release "$main_before"
  # An empty VERSION would make "release: v" a release subject.
  later="$(land_commit "$repo" VERSION "" "release: v")"
  git -C "$repo" fetch -q --no-tags origin
  assert_refused "$repo" "holds the invalid VERSION ''" "check-release on an empty VERSION" check-release "$later"
}

test_tag_refuses_an_unmerged_release_and_an_existing_tag() {
  local repo merged
  repo="$(prepared_repo)"

  assert_refused "$repo" "'origin/main' holds no release commit of v0.2.0; merge the pull request of 'release/v0.2.0' first" "tag before the merge" tag

  merged="$(squash_merge "$repo" "0.2.0" 42)"
  git -C "$repo" fetch -q origin
  git -C "$repo" tag v0.2.0 "$merged"
  assert_refused "$repo" "tag 'v0.2.0' already exists" "tag that exists" tag
  git -C "$repo" push -q origin refs/tags/v0.2.0
  git -C "$repo" tag -d v0.2.0 >/dev/null
  assert_refused "$repo" "tag 'v0.2.0' already exists on 'origin'" "tag that exists on the origin" tag
  assert_equals "$(git -C "$repo" tag --list)" "" "no tag after a refusal"
}

test_tag_refuses_a_release_commit_with_another_version() {
  local repo merged
  repo="$(prepared_repo)"
  merged="$(squash_merge "$repo" "0.2.0" 42 "0.2.1")"

  assert_refused "$repo" "the release commit ${merged:0:12} of v0.2.0 holds VERSION '0.2.1', not '0.2.0'" "VERSION that is not the tag" tag
  assert_equals "$(git -C "$repo" tag --list)" "" "no tag after a refusal"
}

test_tag_refuses_a_release_that_a_later_commit_changed() {
  local repo merged revert
  repo="$(prepared_repo)"
  merged="$(squash_merge "$repo" "0.2.0" 42)"
  # The release is reverted before it gets its tag. The subject of the
  # revert names the release, and it is not a release subject.
  revert="$(land_commit "$repo" VERSION "0.1.0" 'Revert "release: v0.2.0 (#42)" (#43)')"

  assert_refused "$repo" "commit ${revert:0:12} on 'origin/main' changed VERSION after the release commit ${merged:0:12} of v0.2.0" "release reverted before its tag" tag
  assert_equals "$(git -C "$repo" tag --list)" "" "no tag after a refusal"
}

test_tag_refuses_a_tree_that_the_gate_did_not_test() {
  local repo other merged output
  repo="$(prepared_repo)"
  # Another pull request merges between the gate and the release.
  other="$(land_other_change "$repo" 41)"
  merged="$(squash_merge "$repo" "0.2.0" 42)"

  if output="$(cd "$repo" && ./scripts/version.sh tag 2>&1)"; then
    fail "tag of a tree that the gate did not test unexpectedly succeeded"
  fi
  assert_contains "$output" "does not hold the tree of 'release/v0.2.0', which the gate tested" "tree that differs"
  assert_contains "$output" "git switch --detach $merged && ./scripts/release.sh" "gate step of the refusal"
  assert_contains "$output" "./scripts/version.sh tag --gated $merged" "override step of the refusal"

  # Without the branch that the gate tested, the step says the same.
  git -C "$repo" branch -m release/v0.2.0 kept
  assert_refused "$repo" "this checkout has no branch 'release/v0.2.0'" "no release branch" tag
  git -C "$repo" branch -m kept release/v0.2.0

  assert_refused "$repo" "--gated names ${other:0:12}, but the release commit of v0.2.0" "--gated on another commit" tag --gated "$other"
  assert_refused "$repo" "--gated names 'nothing', which is no commit" "--gated on no commit" tag --gated nothing
  assert_refused "$repo" "usage: ./scripts/version.sh tag [--gated <commit>]" "--gated with an empty commit" tag --gated ""
  assert_equals "$(git -C "$repo" tag --list)" "" "no tag after a refusal"

  (cd "$repo" && ./scripts/version.sh tag --gated "$merged" >/dev/null)
  assert_equals "$(git -C "$repo" rev-parse 'v0.2.0^{commit}')" "$merged" "tag of the gated commit"
}

TESTS=(
  test_rejects_dirty_worktree_except_changelog
  test_requires_matching_changelog_entry
  test_collects_the_changelog_files_first
  test_collects_the_lines_of_unreleased
  test_tags_no_commit_with_a_file_that_is_left
  test_set_commits_on_a_release_branch_and_leaves_main
  test_prerelease_command_moves_along_the_current_prerelease
  test_refuses_a_version_that_sorts_lower
  test_refuses_a_number_with_a_leading_zero
  test_bump_moves_a_stable_version
  test_bump_refuses_a_prerelease
  test_refuses_an_existing_tag_or_branch_and_another_base
  test_metadata_maps_each_track_to_an_apple_build_version
  test_check_sync_reports_each_mismatch
  test_set_commits_the_lockfile
  test_release_command_strips_the_prerelease_suffix
  test_tag_tags_the_squash_merged_release_commit
  test_tag_refuses_an_unmerged_release_and_an_existing_tag
  test_tag_refuses_a_release_commit_with_another_version
  test_tag_refuses_a_release_that_a_later_commit_changed
  test_tag_refuses_a_tree_that_the_gate_did_not_test
)

printf '[version-test] running version script checks\n'
run_cases version-test "$TEST_ROOT" "${TESTS[@]}"
printf '[version-test] all checks passed\n'
