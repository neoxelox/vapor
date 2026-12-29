#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION_FILE="$ROOT_DIR/VERSION"
CARGO_TOML="$ROOT_DIR/Cargo.toml"
CARGO_LOCK="$ROOT_DIR/Cargo.lock"
CHANGELOG_FILE="$ROOT_DIR/CHANGELOG.md"
MAIN_BRANCH="main"
REMOTE="origin"

usage() {
  cat <<'EOF'
Usage: ./scripts/version.sh [command] [args]

Commands:
  current                    Print the current version from VERSION
  metadata                   Print build metadata as shell KEY=value pairs
  check-sync                 Fail if Cargo.toml does not match VERSION
  check-release <commit>     Fail unless the subject of <commit> is "release: v<its VERSION>",
                             with or without the " (#N)" of a squash merge
  sync                       Sync Cargo.toml from VERSION
  set <version>              Prepare the release commit of X.Y.Z or X.Y.Z-(alpha|beta|rc).N
  bump <major|minor|patch>   Prepare the release commit of the next stable version
  prerelease <alpha|beta|rc> [number]
                             Prepare the release commit of that prerelease track: the next
                             number of the current track, or the first of a later track
  release                    Prepare the release commit of the stable version of a prerelease
  tag [--gated <commit>]     Tag the merged release commit of VERSION on origin/main

A command that prepares a release commits on a new branch,
release/v<version>, from a clean main that equals origin/main. main
does not move: the branch reaches it through a pull request, and `tag`
tags the commit of the merge. Every command that prepares a release
refuses a version that does not sort above the current one.
EOF
}

die() {
  printf '[version] %s\n' "$1" >&2
  exit 1
}

VERSION_MAJOR=""
VERSION_MINOR=""
VERSION_PATCH=""
VERSION_PRERELEASE_LABEL=""
VERSION_PRERELEASE_NUMBER=""
CURRENT_VERSION=""
CURRENT_BRANCH=""
REMOTE_MAIN=""
REMOTE_HAS_BRANCH=false
REMOTE_HAS_TAG=false

parse_version() {
  local version="$1"

  # Semver numbers carry no leading zero, which also keeps them out of
  # bash's octal arithmetic.
  local number='(0|[1-9][0-9]*)'
  if [[ ! "$version" =~ ^${number}\.${number}\.${number}(-((alpha|beta|rc)\.([1-9][0-9]*)))?$ ]]; then
    return 1
  fi

  VERSION_MAJOR="${BASH_REMATCH[1]}"
  VERSION_MINOR="${BASH_REMATCH[2]}"
  VERSION_PATCH="${BASH_REMATCH[3]}"
  VERSION_PRERELEASE_LABEL="${BASH_REMATCH[6]:-}"
  VERSION_PRERELEASE_NUMBER="${BASH_REMATCH[7]:-}"

  if [[ -n "$VERSION_PRERELEASE_NUMBER" ]] && (( VERSION_PRERELEASE_NUMBER > 255 )); then
    return 1
  fi

  return 0
}

base_version() {
  printf '%s.%s.%s\n' "$VERSION_MAJOR" "$VERSION_MINOR" "$VERSION_PATCH"
}

# The parsed version as numbers that compare in semver order: the three
# base numbers, then the track (a stable version sorts above each of its
# prereleases), then the prerelease number.
version_sort_key() {
  local track
  case "$VERSION_PRERELEASE_LABEL" in
    alpha) track=1 ;;
    beta) track=2 ;;
    rc) track=3 ;;
    *) track=4 ;;
  esac
  printf '%s %s %s %s %s\n' "$VERSION_MAJOR" "$VERSION_MINOR" "$VERSION_PATCH" "$track" "${VERSION_PRERELEASE_NUMBER:-0}"
}

# True when version $1 sorts above version $2. Leaves $2 parsed.
version_is_greater() {
  local candidate current index
  parse_version "$1" || return 1
  read -r -a candidate <<< "$(version_sort_key)"
  parse_version "$2" || return 1
  read -r -a current <<< "$(version_sort_key)"

  for index in 0 1 2 3 4; do
    if (( candidate[index] > current[index] )); then
      return 0
    fi
    if (( candidate[index] < current[index] )); then
      return 1
    fi
  done
  return 1
}

load_current_version() {
  [[ -f "$VERSION_FILE" ]] || die "missing VERSION file at $VERSION_FILE"

  local version
  version="$(tr -d '[:space:]' < "$VERSION_FILE")"
  [[ -n "$version" ]] || die "VERSION file is empty"
  parse_version "$version" || die "invalid version '$version' in VERSION"
  CURRENT_VERSION="$version"
}

cargo_workspace_version() {
  python3 - "$CARGO_TOML" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
lines = path.read_text(encoding="utf-8").splitlines()
in_section = False

for line in lines:
    stripped = line.strip()
    if stripped == "[workspace.package]":
        in_section = True
        continue
    if in_section and stripped.startswith("[") and stripped.endswith("]"):
        break
    if in_section and stripped.startswith("version"):
        _, value = stripped.split("=", 1)
        print(value.strip().strip('"'))
        break
else:
    raise SystemExit("missing [workspace.package] version in Cargo.toml")
PY
}

cargo_lock_sync_error() {
  python3 - "$CARGO_LOCK" "$1" "$CARGO_TOML" <<'PY'
from pathlib import Path
import re
import sys

path = Path(sys.argv[1])
expected = sys.argv[2]
workspace = Path(sys.argv[3])

# Every workspace member inherits [workspace.package] version, so every
# member's lockfile entry must carry VERSION; derive the set from the
# manifest instead of a hand-kept list that drifts as crates are added.
members_block = re.search(r"members\s*=\s*\[(.*?)\]", workspace.read_text(encoding="utf-8"), re.S)
if not members_block:
    print("missing [workspace] members in Cargo.toml")
    raise SystemExit(0)
targets = set()
for member in re.findall(r'"([^"]+)"', members_block.group(1)):
    manifest = workspace.parent / member / "Cargo.toml"
    name = re.search(r'^name\s*=\s*"([^"]+)"', manifest.read_text(encoding="utf-8"), re.M)
    if name:
        targets.add(name.group(1))
found = {}
current_name = None

for line in path.read_text(encoding="utf-8").splitlines():
    stripped = line.strip()
    if stripped == "[[package]]":
        current_name = None
        continue
    if stripped.startswith("name = "):
        current_name = stripped.split("=", 1)[1].strip().strip('"')
        continue
    if current_name in targets and stripped.startswith("version = "):
        found[current_name] = stripped.split("=", 1)[1].strip().strip('"')

missing = sorted(targets - found.keys())
if missing:
    print(f"missing workspace packages in Cargo.lock: {', '.join(missing)}")
    raise SystemExit(0)

mismatched = {name: value for name, value in found.items() if value != expected}
if mismatched:
    details = ", ".join(f"{name}={value}" for name, value in sorted(mismatched.items()))
    print(f"workspace package versions in Cargo.lock do not match VERSION {expected}: {details}")
PY
}

check_cargo_lock_sync() {
  local version="$1"
  local error_message

  [[ -f "$CARGO_LOCK" ]] || return 0

  error_message="$(cargo_lock_sync_error "$version")"
  if [[ -n "$error_message" ]]; then
    die "$error_message"
  fi
}

sync_cargo_lock() {
  [[ -f "$CARGO_LOCK" ]] || return 0
  # `cargo update --workspace` refreshes the workspace members' lockfile
  # entries only. `cargo generate-lockfile` would move every third-party
  # dependency to its newest compatible version inside the release
  # commit. stderr stays visible, so a missing or broken cargo is named.
  cargo update --workspace --manifest-path "$CARGO_TOML" >/dev/null \
    || die "cargo update --workspace failed after VERSION and Cargo.toml were updated; inspect the worktree"
}

sync_cargo_from_version() {
  local version="$1"

  python3 - "$CARGO_TOML" "$version" <<'PY'
from pathlib import Path
import sys

path = Path(sys.argv[1])
version = sys.argv[2]
lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
in_section = False
updated = False

for index, line in enumerate(lines):
    stripped = line.strip()
    if stripped == "[workspace.package]":
        in_section = True
        continue
    if in_section and stripped.startswith("[") and stripped.endswith("]"):
        break
    if in_section and stripped.startswith("version"):
        new_line = f'version = "{version}"\n'
        if lines[index] != new_line:
            lines[index] = new_line
        updated = True
        break

if not updated:
    raise SystemExit("missing [workspace.package] version in Cargo.toml")

path.write_text("".join(lines), encoding="utf-8")
PY
}

check_sync() {
  local version cargo_version
  load_current_version
  version="$CURRENT_VERSION"
  cargo_version="$(cargo_workspace_version)"

  if [[ "$cargo_version" != "$version" ]]; then
    die "Cargo.toml version '$cargo_version' does not match VERSION '$version'; run ./scripts/version.sh sync"
  fi

  check_cargo_lock_sync "$version"
}

load_current_branch() {
  CURRENT_BRANCH="$(git -C "$ROOT_DIR" branch --show-current 2>/dev/null || true)"
  [[ -n "$CURRENT_BRANCH" ]] || die "release preparation requires a checked-out git branch"
}

ensure_on_main() {
  load_current_branch

  if [[ "$CURRENT_BRANCH" != "$MAIN_BRANCH" ]]; then
    die "release preparation must run from '$MAIN_BRANCH': the release branch starts there"
  fi
}

release_branch_name() {
  printf 'release/v%s\n' "$1"
}

fetch_main() {
  git -C "$ROOT_DIR" fetch --quiet --no-tags "$REMOTE" "+refs/heads/$MAIN_BRANCH:refs/remotes/$REMOTE/$MAIN_BRANCH" \
    || die "cannot fetch '$MAIN_BRANCH' from '$REMOTE'"
}

# One call to the remote for the refs that a release step checks.
read_remote_refs() {
  local branch="$1" tag_name="$2" listing sha ref

  listing="$(git -C "$ROOT_DIR" ls-remote "$REMOTE" "refs/heads/$MAIN_BRANCH" "refs/heads/$branch" "refs/tags/$tag_name")" \
    || die "cannot list the refs of '$REMOTE'"

  while read -r sha ref; do
    case "$ref" in
      "refs/heads/$MAIN_BRANCH") REMOTE_MAIN="$sha" ;;
      "refs/heads/$branch") REMOTE_HAS_BRANCH=true ;;
      "refs/tags/$tag_name") REMOTE_HAS_TAG=true ;;
    esac
  done <<< "$listing"
}

# The release branch starts from the commit that its pull request
# merges into, so the tree that the gate tests is the tree that merges.
ensure_main_matches_origin() {
  local local_main

  [[ -n "$REMOTE_MAIN" ]] || die "'$REMOTE' has no branch '$MAIN_BRANCH'"
  local_main="$(git -C "$ROOT_DIR" rev-parse "refs/heads/$MAIN_BRANCH")"

  if [[ "$local_main" != "$REMOTE_MAIN" ]]; then
    die "'$MAIN_BRANCH' is at ${local_main:0:12} but '$REMOTE/$MAIN_BRANCH' is at ${REMOTE_MAIN:0:12}; a release starts from a '$MAIN_BRANCH' that equals '$REMOTE/$MAIN_BRANCH'"
  fi
}

ensure_release_branch_does_not_exist() {
  local branch="$1"

  if git -C "$ROOT_DIR" rev-parse -q --verify "refs/heads/$branch" >/dev/null; then
    die "branch '$branch' already exists; delete it (git branch -D $branch) to prepare the release again"
  fi
  if [[ "$REMOTE_HAS_BRANCH" == true ]]; then
    die "branch '$branch' already exists on '$REMOTE'"
  fi
}

ensure_clean_worktree_except_changelog() {
  local status_line path dirty_paths=() removed=false

  while IFS= read -r status_line; do
    [[ -z "$status_line" ]] && continue

    path="${status_line:3}"
    if [[ "$path" == *" -> "* ]]; then
      path="${path##* -> }"
    fi

    # The lines of the version moved from their files into CHANGELOG.md.
    if [[ "$status_line" == ?D" .changelogs/"* || "$status_line" == "D  .changelogs/"* ]]; then
      removed=true
    elif [[ "$path" != "CHANGELOG.md" ]]; then
      dirty_paths+=("$path")
    fi
  done < <(git -C "$ROOT_DIR" status --porcelain=v1 --untracked-files=all)

  if (( ${#dirty_paths[@]} > 0 )); then
    printf '[version] release preparation requires a clean worktree except CHANGELOG.md\n' >&2
    printf '[version] dirty paths: %s\n' "${dirty_paths[*]}" >&2
    exit 1
  fi
  if [[ "$removed" == true ]] && git -C "$ROOT_DIR" diff --quiet HEAD -- CHANGELOG.md; then
    die "files of .changelogs/ are gone, and CHANGELOG.md does not have their lines: git restore --staged --worktree .changelogs"
  fi
}

ensure_changelog_entry_exists() {
  local version="$1"

  if ! python3 - "$CHANGELOG_FILE" "$version" <<'PY'
from pathlib import Path
import re
import sys

path = Path(sys.argv[1])
version = sys.argv[2]
text = path.read_text(encoding="utf-8")

if not re.search(rf"^## \[{re.escape(version)}\]", text, flags=re.MULTILINE):
    raise SystemExit(1)
PY
  then
    die "CHANGELOG.md missing section for [$version]"
  fi
}

# Each pull request left its line in a file (scripts/changelog.sh). They go into
# the section of the version, and then a person reads it: the section is the text
# of the release.
collect_changelog() {
  local version="$1" waits
  waits="$("$ROOT_DIR/scripts/changelog.sh" waits)" || die "scripts/changelog.sh does not say what waits"
  [[ "$waits" == yes ]] || return 0

  read_remote_refs "$(release_branch_name "$version")" "v$version"
  ensure_main_matches_origin
  "$ROOT_DIR/scripts/changelog.sh" collect "$version" || die "the lines of the version are not in CHANGELOG.md"
  die "read the section [$version] of CHANGELOG.md, make it short, and run the same command again"
}

# Reads REMOTE_HAS_TAG, so read_remote_refs runs first.
ensure_tag_does_not_exist() {
  local version="$1"
  local tag_name="v$version"

  if git -C "$ROOT_DIR" rev-parse -q --verify "refs/tags/$tag_name" >/dev/null 2>&1; then
    die "tag '$tag_name' already exists"
  fi
  if [[ "$REMOTE_HAS_TAG" == true ]]; then
    die "tag '$tag_name' already exists on '$REMOTE'"
  fi
}

write_version() {
  local version="$1"
  parse_version "$version" || die "invalid version '$version'"
  printf '%s\n' "$version" > "$VERSION_FILE"
}

set_version_and_sync() {
  local version="$1"
  write_version "$version"
  sync_cargo_from_version "$version"
  sync_cargo_lock
  printf '%s\n' "$version"
}

prepare_release_version() {
  local version="$1"
  local release_commit_message branch
  local staged_paths=(VERSION Cargo.toml CHANGELOG.md)

  load_current_version
  parse_version "$version" || die "invalid version '$version'"

  if [[ "$version" == "$CURRENT_VERSION" ]]; then
    die "VERSION is already '$version'"
  fi

  if ! version_is_greater "$version" "$CURRENT_VERSION"; then
    die "version '$version' sorts below the current '$CURRENT_VERSION'; a release never goes back"
  fi

  branch="$(release_branch_name "$version")"
  ensure_on_main
  ensure_clean_worktree_except_changelog
  collect_changelog "$version"
  ensure_changelog_entry_exists "$version"
  read_remote_refs "$branch" "v$version"
  ensure_main_matches_origin
  ensure_tag_does_not_exist "$version"
  ensure_release_branch_does_not_exist "$branch"

  set_version_and_sync "$version" >/dev/null

  if [[ -f "$CARGO_LOCK" ]]; then
    staged_paths+=(Cargo.lock)
  fi

  if [[ -d "$ROOT_DIR/.changelogs" ]]; then
    staged_paths+=(.changelogs)
  fi

  git -C "$ROOT_DIR" add "${staged_paths[@]}"

  if git -C "$ROOT_DIR" diff --cached --quiet; then
    die "no release changes were staged"
  fi

  # The new branch takes the staged files with it; main stays where it is.
  git -C "$ROOT_DIR" switch --quiet -c "$branch"
  release_commit_message="release: v$version"
  git -C "$ROOT_DIR" commit -m "$release_commit_message"

  printf '[version] committed %s on the branch %s; %s did not move\n' "$release_commit_message" "$branch" "$MAIN_BRANCH"
  printf '[version] next:\n'
  printf '[version]   1. run the release gate on this commit: ./scripts/release.sh\n'
  printf '[version]   2. push the branch: git push %s refs/heads/%s:refs/heads/%s\n' "$REMOTE" "$branch" "$branch"
  printf '[version]   3. open its pull request: gh pr create --base %s --head %s --title "%s" --label release --body "VERSION, the Cargo metadata, and the CHANGELOG.md section of v%s."\n' \
    "$MAIN_BRANCH" "$branch" "$release_commit_message" "$version"
  printf '[version]   4. merge it before anything else reaches %s: the gate tested this tree\n' "$MAIN_BRANCH"
  printf '[version]   5. tag the merged commit: ./scripts/version.sh tag\n'
}

# A release commit's subject: the one that prepare_release_version
# writes, or the one that a squash merge of its pull request makes.
is_release_subject() {
  local version="$1" subject="$2" suffix

  [[ "$subject" == "release: v$version"* ]] || return 1
  suffix="${subject#"release: v$version"}"
  [[ -z "$suffix" || "$suffix" =~ ^\ \(#[1-9][0-9]*\)$ ]]
}

commit_version() {
  git -C "$ROOT_DIR" show "$1:VERSION" 2>/dev/null | tr -d '[:space:]'
}

check_release_commit() {
  local commit="$1" sha version subject

  sha="$(git -C "$ROOT_DIR" rev-parse -q --verify "$commit^{commit}")" || die "'$commit' names no commit"
  version="$(commit_version "$sha")" || die "commit ${sha:0:12} has no VERSION file"
  parse_version "$version" || die "commit ${sha:0:12} holds the invalid VERSION '$version'"
  subject="$(git -C "$ROOT_DIR" log -1 --format=%s "$sha")"

  is_release_subject "$version" "$subject" \
    || die "commit ${sha:0:12} ('$subject') is not the release commit of v$version"
}

refuse_ungated() {
  local tag_name="$1" commit="$2" reason="$3"

  printf '[version] %s is not tagged: %s\n' "$tag_name" "$reason" >&2
  printf '[version] to tag the merged commit %s:\n' "$commit" >&2
  printf '[version]   1. run the release gate on a checkout of it: git switch --detach %s && ./scripts/release.sh\n' "$commit" >&2
  printf '[version]   2. tag it: ./scripts/version.sh tag --gated %s\n' "$commit" >&2
  exit 1
}

# Tags the commit that the merge of the release pull request made. The
# tag goes on that commit only when its tree is the tree of the release
# branch that the gate tested, or when --gated names it after a gate on
# that commit.
tag_release() {
  local gated="" version tag_name branch main_ref line sha subject
  local release_commit="" release_subject="" merged_version later prepared_tree gated_sha left

  case "$#" in
    0) ;;
    2)
      [[ "$1" == "--gated" && -n "$2" ]] || die "usage: ./scripts/version.sh tag [--gated <commit>]"
      gated="$2"
      ;;
    *) die "usage: ./scripts/version.sh tag [--gated <commit>]" ;;
  esac

  load_current_version
  version="$CURRENT_VERSION"
  tag_name="v$version"
  branch="$(release_branch_name "$version")"
  main_ref="refs/remotes/$REMOTE/$MAIN_BRANCH"

  read_remote_refs "$branch" "$tag_name"
  ensure_tag_does_not_exist "$version"
  fetch_main

  while IFS= read -r line; do
    sha="${line%%$'\t'*}"
    subject="${line#*$'\t'}"
    if is_release_subject "$version" "$subject"; then
      release_commit="$sha"
      release_subject="$subject"
      break
    fi
  done < <(git -C "$ROOT_DIR" log --first-parent --fixed-strings --grep="release: $tag_name" --format='%H%x09%s' "$main_ref")

  [[ -n "$release_commit" ]] \
    || die "'$REMOTE/$MAIN_BRANCH' holds no release commit of $tag_name; merge the pull request of '$branch' first"

  merged_version="$(commit_version "$release_commit")" \
    || die "the release commit ${release_commit:0:12} of $tag_name has no VERSION file"
  [[ "$merged_version" == "$version" ]] \
    || die "the release commit ${release_commit:0:12} of $tag_name holds VERSION '$merged_version', not '$version'"

  # The tag would hold lines that its CHANGELOG.md does not have, and no tag moves.
  left="$(git -C "$ROOT_DIR" ls-tree -r --name-only "$release_commit" -- .changelogs | sed '/\/README\.md$/d')"
  [[ -z "$left" ]] \
    || die "the release commit ${release_commit:0:12} of $tag_name still has ${left//$'\n'/, }: another pull request merged before it. Revert that commit, and prepare the version again"

  # A revert of the release, or a later release, changes VERSION again.
  later="$(git -C "$ROOT_DIR" rev-list --first-parent -n 1 "$release_commit..$main_ref" -- VERSION)"
  [[ -z "$later" ]] \
    || die "commit ${later:0:12} on '$REMOTE/$MAIN_BRANCH' changed VERSION after the release commit ${release_commit:0:12} of $tag_name; a release gets its tag only while it is the last change to VERSION"

  if [[ -n "$gated" ]]; then
    gated_sha="$(git -C "$ROOT_DIR" rev-parse -q --verify "$gated^{commit}")" \
      || die "--gated names '$gated', which is no commit"
    [[ "$gated_sha" == "$release_commit" ]] \
      || die "--gated names ${gated_sha:0:12}, but the release commit of $tag_name on '$REMOTE/$MAIN_BRANCH' is ${release_commit:0:12}"
  else
    prepared_tree="$(git -C "$ROOT_DIR" rev-parse -q --verify "refs/heads/$branch^{tree}")" \
      || refuse_ungated "$tag_name" "$release_commit" "this checkout has no branch '$branch', whose tree the gate tested"
    [[ "$(git -C "$ROOT_DIR" rev-parse "$release_commit^{tree}")" == "$prepared_tree" ]] \
      || refuse_ungated "$tag_name" "$release_commit" "the merged commit does not hold the tree of '$branch', which the gate tested: other changes reached '$MAIN_BRANCH' before the merge"
  fi

  git -C "$ROOT_DIR" tag -a "$tag_name" -m "release: $tag_name" "$release_commit"

  printf '[version] tagged %s on %s (%s)\n' "$tag_name" "${release_commit:0:12}" "$release_subject"
  printf '[version] push the tag alone when ready: git push %s refs/tags/%s\n' "$REMOTE" "$tag_name"
}

print_metadata() {
  local version release_version prerelease=false stable=true tag git_commit_short apple_build_version suffix

  load_current_version
  version="$CURRENT_VERSION"
  release_version="$(base_version)"
  tag="v$version"

  if [[ -n "$VERSION_PRERELEASE_LABEL" ]]; then
    prerelease=true
    stable=false
    case "$VERSION_PRERELEASE_LABEL" in
      alpha) suffix="a" ;;
      beta) suffix="b" ;;
      rc) suffix="fc" ;;
      *) die "unsupported prerelease label '$VERSION_PRERELEASE_LABEL'" ;;
    esac
    apple_build_version="${release_version}${suffix}${VERSION_PRERELEASE_NUMBER}"
  else
    apple_build_version="$release_version"
  fi

  git_commit_short="$(git -C "$ROOT_DIR" rev-parse --short=7 HEAD 2>/dev/null || printf 'unknown')"

  cat <<EOF
VAPOR_VERSION=$version
VAPOR_RELEASE_VERSION=$release_version
VAPOR_VERSION_TAG=$tag
VAPOR_APPLE_BUILD_VERSION=$apple_build_version
VAPOR_VERSION_IS_PRERELEASE=$prerelease
VAPOR_VERSION_IS_STABLE=$stable
VAPOR_PRERELEASE_LABEL=$VERSION_PRERELEASE_LABEL
VAPOR_PRERELEASE_NUMBER=$VERSION_PRERELEASE_NUMBER
VAPOR_GIT_COMMIT_SHORT=$git_commit_short
EOF
}

bump_version() {
  local segment="$1" next_major next_minor next_patch
  load_current_version

  if [[ -n "$VERSION_PRERELEASE_LABEL" ]]; then
    die "VERSION '$CURRENT_VERSION' is a prerelease, and a bump would skip $(base_version); use 'release' for $(base_version), or 'set <version>' for another one"
  fi

  next_major="$VERSION_MAJOR"
  next_minor="$VERSION_MINOR"
  next_patch="$VERSION_PATCH"

  case "$segment" in
    major)
      next_major=$((VERSION_MAJOR + 1))
      next_minor=0
      next_patch=0
      ;;
    minor)
      next_minor=$((VERSION_MINOR + 1))
      next_patch=0
      ;;
    patch)
      next_patch=$((VERSION_PATCH + 1))
      ;;
    *)
      die "unsupported bump segment '$segment'; expected major, minor, or patch"
      ;;
  esac

  printf '%s\n' "${next_major}.${next_minor}.${next_patch}"
}

set_prerelease_version() {
  local label="$1" number="${2:-}"
  local base next_number

  load_current_version
  base="$(base_version)"

  case "$label" in
    alpha|beta|rc) ;;
    *) die "unsupported prerelease label '$label'; expected alpha, beta, or rc" ;;
  esac

  if [[ -z "$VERSION_PRERELEASE_LABEL" ]]; then
    die "VERSION '$CURRENT_VERSION' is stable, and '$base-$label.N' sorts below it; name the next version with 'set <version>-$label.1'"
  fi

  if [[ -n "$number" ]]; then
    [[ "$number" =~ ^[1-9][0-9]*$ ]] || die "prerelease number must be a number from 1, with no leading zero"
    next_number="$number"
  elif [[ "$VERSION_PRERELEASE_LABEL" == "$label" && -n "$VERSION_PRERELEASE_NUMBER" ]]; then
    next_number=$((VERSION_PRERELEASE_NUMBER + 1))
  else
    next_number=1
  fi

  printf '%s\n' "$base-$label.$next_number"
}

release_version() {
  load_current_version
  printf '%s\n' "$(base_version)"
}

COMMAND="${1:-current}"
# Assigned on its own line, so a refusal inside the computation ends the
# script with that one message.
TARGET_VERSION=""

case "$COMMAND" in
  current)
    load_current_version
    printf '%s\n' "$CURRENT_VERSION"
    ;;
  metadata)
    print_metadata
    ;;
  check-sync)
    check_sync
    ;;
  check-release)
    [[ $# -eq 2 ]] || die "usage: ./scripts/version.sh check-release <commit>"
    check_release_commit "$2"
    ;;
  sync)
    load_current_version
    sync_cargo_from_version "$CURRENT_VERSION"
    sync_cargo_lock
    printf '%s\n' "$CURRENT_VERSION"
    ;;
  set)
    [[ $# -eq 2 ]] || die "usage: ./scripts/version.sh set <version>"
    prepare_release_version "$2"
    ;;
  bump)
    [[ $# -eq 2 ]] || die "usage: ./scripts/version.sh bump <major|minor|patch>"
    TARGET_VERSION="$(bump_version "$2")"
    prepare_release_version "$TARGET_VERSION"
    ;;
  prerelease)
    [[ $# -ge 2 && $# -le 3 ]] || die "usage: ./scripts/version.sh prerelease <alpha|beta|rc> [number]"
    TARGET_VERSION="$(set_prerelease_version "$2" "${3:-}")"
    prepare_release_version "$TARGET_VERSION"
    ;;
  release)
    [[ $# -eq 1 ]] || die "usage: ./scripts/version.sh release"
    TARGET_VERSION="$(release_version)"
    prepare_release_version "$TARGET_VERSION"
    ;;
  tag)
    shift
    tag_release "$@"
    ;;
  help|-h|--help)
    usage
    ;;
  *)
    usage
    exit 1
    ;;
esac
