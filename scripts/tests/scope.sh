#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCOPE="$ROOT_DIR/scripts/scope.sh"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# This test makes repositories of its own with `git init`. Inside a git
# hook, git exports GIT_DIR, GIT_INDEX_FILE, and others for the
# repository of the hook, and they win over `git -C`: every command
# below would then act on that repository, and `git init` would mark
# it as bare. Drop every variable that ties git to a repository. Git
# has the list; the names after it are for a git that has none.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true) \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_COMMON_DIR GIT_NAMESPACE GIT_PREFIX GIT_CONFIG_PARAMETERS \
  GIT_CONFIG_COUNT

# The settings of the contributor (a signing key, a hooks path) must
# not decide whether a commit of a fixture works.
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

# The mode for a list of changed files, with no event in the way.
mode_for() {
  local workflow="$1" os="$2" files="$3"
  env -u GITHUB_EVENT_NAME -u GITHUB_REF -u GITHUB_STEP_SUMMARY VAPOR_SCOPE_FILES="$files" \
    bash "$SCOPE" "$workflow" "$os" | grep '^mode='
}

expect() {
  local want="$1" workflow="$2" os="$3" files="$4" got
  got="$(mode_for "$workflow" "$os" "$files")"
  [[ "$got" == "mode=$want" ]] ||
    fail "$workflow on $os for [$(echo "$files" | tr '\n' ' ')]: want mode=$want, got $got"
}

# The nine jobs for one list of files: the modes of lint, test, and
# build, each on macos, linux, windows.
expect_all() {
  local files="$1"
  shift
  local workflow os
  for workflow in lint test build; do
    for os in macos linux windows; do
      expect "$1" "$workflow" "$os" "$files"
      shift
    done
  done
}

docs_only=$'AGENTS.md\ndocs/ci/overview.md\n.agents/skills/vapor-pr/SKILL.md\n.claude/skills/vapor-pr\nLICENSE'
mac_only=$'apps/macos/Sources/VaporCore/AccessibilityID.swift\nassets/locales/en.json\ntools/vm/driver/Sources/main.swift'
windows_only=$'apps/windows/App.xaml\napps/windows/README.md\nassets/windows/vapor.ico'
linux_only=$'apps/linux/src/main.c\nassets/linux/vapor.svg'

case_docs_and_the_app_of_one_system() {
  expect_all "$docs_only" \
    skip docs skip \
    skip skip skip \
    skip skip skip

  expect_all "$mac_only" \
    full docs skip \
    full skip skip \
    full skip skip

  expect_all "$mac_only"$'\n'"$docs_only" \
    full docs skip \
    full skip skip \
    full skip skip

  # The app of one system runs the jobs of that system, and no others.
  expect_all "$windows_only" \
    skip docs full \
    skip skip full \
    skip skip full

  expect_all "$linux_only" \
    skip full skip \
    skip full skip \
    skip full skip

  # The CLI has this one in it, on every system.
  expect_all assets/windows/unplated/vapor-256.png \
    full full full \
    full full full \
    full full full

  expect_all "$windows_only"$'\n'"$mac_only" \
    full docs full \
    full skip full \
    full skip full
}

# What the apps share counts for each system that has an app.
case_what_the_apps_share() {
  local shared_assets=$'assets/locales/es.json\nassets/marks/mark.svg'
  VAPOR_SCOPE_APPS="macos" expect_all "$shared_assets" \
    full docs skip \
    full skip skip \
    full skip skip
  VAPOR_SCOPE_APPS="macos windows linux" expect_all "$shared_assets" \
    full full full \
    full full full \
    full full full
  VAPOR_SCOPE_APPS="macos windows" expect_all "$shared_assets" \
    full docs full \
    full skip full \
    full skip full
  # With no app at all, nothing says who reads them: everything runs.
  VAPOR_SCOPE_APPS="" expect_all "$shared_assets" \
    full full full \
    full full full \
    full full full
}

# One file of the core runs everything, whatever comes with it.
expect_core_files() {
  local core_file
  for core_file in "$@"; do
    expect_all "$core_file"$'\n'"$mac_only"$'\n'"$docs_only" \
      full full full \
      full full full \
      full full full
  done
}

case_core_files_of_the_runtime() {
  expect_core_files \
    core/daemon/src/executor.rs \
    tools/e2e/src/scenarios/sync.rs \
    tools/vm/src/runner.rs \
    core/platform/src/fs_watch/windows.rs
}

case_core_files_of_the_build() {
  expect_core_files \
    scripts/lint.sh \
    tools/notices/src/lib.rs \
    .github/workflows/test.yml \
    Cargo.lock \
    VERSION
}

case_core_files_at_the_root() {
  expect_core_files \
    .env.example \
    .gitignore \
    apps/README.txt \
    a-new-file-at-the-root
}

case_single_files() {
  # Markdown is docs, but not inside the targets of the app: the build
  # reads the resources there. A locale catalog is not docs.
  expect skip test macos "apps/macos/README.md"
  expect full build macos "apps/macos/Sources/VaporCore/Resources/NOTES.md"
  expect skip build linux "apps/macos/Sources/VaporCore/Resources/NOTES.md"
  expect full test macos "assets/locales/en.json"
  expect skip test linux "assets/locales/en.json"

  # The two files of the app that a test of the Rust workspace reads on
  # every system. A change of the content stays with the macOS jobs. A
  # file that came or went, which is what another spelling of the name
  # or of a folder above it is, runs everything: macOS folds case, and
  # only Linux sees the old name gone.
  local tab=$'\t'
  expect skip test linux "M${tab}apps/macos/Sources/VaporCore/AccessibilityID.swift"
  expect full test linux "D${tab}apps/macos/Sources/VaporCore/AccessibilityID.swift"$'\n'"A${tab}apps/macos/Sources/VaporCore/AccessibilityId.swift"
  expect full test windows "D${tab}assets/locales/en.json"$'\n'"A${tab}assets/Locales/en.json"
  expect skip test linux "A${tab}apps/macos/Sources/VaporCore/NewView.swift"

  # A test of the Rust workspace reads every file under `.github/`, so
  # Markdown there is code. The driver of Tier VM is a Swift package:
  # everything in it is of the Mac app.
  expect_all ".github/PULL_REQUEST_TEMPLATE.md" \
    full full full \
    full full full \
    full full full
  expect_all "tools/vm/driver/README.md" \
    full docs skip \
    full skip skip \
    full skip skip

  # No changed file is no knowledge: everything runs.
  expect full build windows ""

  # The runner labels of the matrix work as they are.
  expect docs lint ubuntu-latest "README.md"
  expect full build macos-latest "apps/macos/Package.swift"
  expect skip test windows-latest "README.md"
}

case_events_and_arguments() {
  local got
  # Outside a pull request and a push to main, everything runs.
  got="$(env -u VAPOR_SCOPE_FILES -u GITHUB_EVENT_NAME -u GITHUB_STEP_SUMMARY bash "$SCOPE" lint linux)"
  [[ "$got" == $'mode=full\nrecord=' ]] || fail "no event: want mode=full and no record, got $got"
  got="$(env -u VAPOR_SCOPE_FILES -u GITHUB_STEP_SUMMARY GITHUB_EVENT_NAME=workflow_dispatch bash "$SCOPE" test macos)"
  [[ "$got" == $'mode=full\nrecord=' ]] || fail "a run by hand: want mode=full and no record, got $got"

  if bash "$SCOPE" lint; then fail "one argument was accepted"; fi
  if bash "$SCOPE" deploy linux; then fail "an unknown workflow was accepted"; fi
  if bash "$SCOPE" lint solaris; then fail "an unknown system was accepted"; fi
}

# The changed files of a real checkout. The script reads the
# repository that it is in, so each case gets its own.
fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT

git_in() {
  local repo="$1"
  shift
  git -C "$repo" -c user.name=vapor-test -c user.email=vapor-test@example.com \
    -c commit.gpgsign=false -c init.defaultBranch=main "$@"
}

# Bash turns off errexit in a command substitution, so a helper that
# runs in one, and has more than one step, turns it on again.
new_repo() {
  set -e
  local repo="$fixture/$1"
  mkdir -p "$repo/scripts" "$repo/core" "$repo/docs"
  cp "$SCOPE" "$ROOT_DIR/scripts/parts.sh" "$ROOT_DIR/scripts/ran.sh" "$repo/scripts/"
  git_in "$repo" init --quiet
  # Never go on with a git that looks at another repository: from the
  # fixture, the repository is `.git` right here, and the fixture is
  # the top of the work tree. Both answers are relative, so they read
  # the same on every system.
  [[ "$(cd "$repo" && git rev-parse --git-dir)" == ".git" &&
    -z "$(cd "$repo" && git rev-parse --show-cdup)" ]] ||
    fail "git does not use the fixture at $repo"
  echo "fn main() {}" >"$repo/core/main.rs"
  echo "# Guide" >"$repo/docs/guide.md"
  git_in "$repo" add -A
  git_in "$repo" commit --quiet -m base
  echo "$repo"
}

# The whole output of the script in a fixture. Nothing reaches the
# network or the summary of a CI job: the records are read by a `gh`
# that is not there unless a case names the fake one.
# `os` can name several systems, with a space between two.
run_in() {
  local repo="$1" workflow="$2" os="$3"
  shift 3
  # shellcheck disable=SC2086
  (cd "$repo" && env -u VAPOR_SCOPE_FILES -u GITHUB_STEP_SUMMARY -u GITHUB_REPOSITORY \
    -u VAPOR_SCOPE_HEAD_REF -u GITHUB_EVENT_NAME -u GITHUB_REF -u GITHUB_RUN_ATTEMPT \
    VAPOR_SCOPE_GH="$fixture/no-gh" "$@" bash scripts/scope.sh "$workflow" $os)
}

scope_in() {
  local repo="$1"
  shift
  run_in "$repo" test linux "$@" | grep '^mode='
}

# A pull request: the checkout is the merge of the head into the base.
case_pull_request_of_docs() {
  local repo got
  repo="$(new_repo pull-request-docs)"
  git_in "$repo" checkout --quiet -b change
  echo "More." >>"$repo/docs/guide.md"
  git_in "$repo" commit --quiet -am "docs change"
  git_in "$repo" checkout --quiet main
  echo "// base moved" >>"$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "base moves"
  git_in "$repo" merge --quiet --no-ff -m merge change
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=pull_request)"
  [[ "$got" == "mode=skip" ]] ||
    fail "a pull request that changes docs, on a base that moved in core: want mode=skip, got $got"
}

case_pull_request_of_core() {
  local repo got
  repo="$(new_repo pull-request-core)"
  git_in "$repo" checkout --quiet -b change
  echo "// change" >>"$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "core change"
  git_in "$repo" checkout --quiet main
  git_in "$repo" merge --quiet --no-ff -m merge change
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=pull_request)"
  [[ "$got" == "mode=full" ]] || fail "a pull request that changes core: want mode=full, got $got"
}

# A file that moves from the core to the docs still counts for the core.
case_pull_request_that_moves_a_file() {
  local repo got
  repo="$(new_repo pull-request-move)"
  git_in "$repo" checkout --quiet -b change
  git_in "$repo" mv core/main.rs docs/main.md
  git_in "$repo" commit --quiet -m "move"
  git_in "$repo" checkout --quiet main
  git_in "$repo" merge --quiet --no-ff -m merge change
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=pull_request)"
  [[ "$got" == "mode=full" ]] || fail "a file moved out of core: want mode=full, got $got"
}

# A name with a letter outside ASCII keeps its class.
case_pull_request_with_an_accent() {
  local repo got accent_name
  repo="$(new_repo pull-request-accent)"
  git_in "$repo" checkout --quiet -b change
  # The name is written as bytes, so that it is the same on every system.
  accent_name="$(printf 'caf\303\251.md')"
  echo "Texto." >"$repo/docs/$accent_name"
  git_in "$repo" add -A
  git_in "$repo" commit --quiet -m "docs with an accent"
  git_in "$repo" checkout --quiet main
  git_in "$repo" merge --quiet --no-ff -m merge change
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=pull_request)"
  [[ "$got" == "mode=skip" ]] || fail "a document with an accent in its name: want mode=skip, got $got"
}

# A checkout that is not a merge says nothing about the change.
case_pull_request_with_no_merge() {
  local repo got
  repo="$(new_repo pull-request-no-merge)"
  echo "More." >>"$repo/docs/guide.md"
  git_in "$repo" commit --quiet -am "docs change"
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=pull_request)"
  [[ "$got" == "mode=full" ]] || fail "a checkout with one parent: want mode=full, got $got"
}

# A push to main: the change is what came after the commit before it.
case_push_to_main() {
  local repo got before
  repo="$(new_repo push-docs)"
  before="$(git_in "$repo" rev-parse HEAD)"
  echo "More." >>"$repo/docs/guide.md"
  git_in "$repo" commit --quiet -am "docs change"
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main VAPOR_SCOPE_BEFORE="$before")"
  [[ "$got" == "mode=skip" ]] || fail "a push of docs to main: want mode=skip, got $got"
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=push GITHUB_REF=refs/tags/v1.0.0 VAPOR_SCOPE_BEFORE="$before")"
  [[ "$got" == "mode=full" ]] || fail "a tag: want mode=full, got $got"
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main VAPOR_SCOPE_BEFORE=0000000000000000000000000000000000000000)"
  [[ "$got" == "mode=full" ]] || fail "a push with no commit before it: want mode=full, got $got"
  got="$(scope_in "$repo" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main)"
  [[ "$got" == "mode=full" ]] || fail "a push with nothing known before it: want mode=full, got $got"
}

# The code of a pull request, and the record of a pass of it. Each
# state below is a checkout of the merge of the branch `change` into a
# commit of `main`, as GitHub makes it.
output_of() {
  sed -n "s/^$1=//p" <<<"$2"
}

# Checks out the merge of `change` into the commit `$2`.
merge_into() {
  local repo="$1" base="$2"
  git_in "$repo" checkout --quiet --detach "$base"
  git_in "$repo" merge --quiet --no-ff --no-edit change
}

# The record that `test` on linux (or the job given) names for the
# checkout, with no pass known.
record_in() {
  set -e
  local repo="$1" workflow="${2:-test}" out record
  out="$(run_in "$repo" "$workflow" linux GITHUB_EVENT_NAME=pull_request)"
  [[ "$(output_of mode "$out")" == full ]] || fail "no pass known: want mode=full, got $out"
  record="$(output_of record "$out")"
  [[ -n "$record" ]] || fail "no pass known: want a record, got $out"
  printf '%s\n' "$record"
}

# Fails when `$2` is not a record of `test`. An empty text differs from
# each record, so a case that wants another record looks at this first.
expect_record() {
  [[ "$2" =~ ^vapor-test-passed-linux-[0-9a-f]{40,64}$ ]] || fail "$1: want a record, got [$2]"
}

# Fails when `$2` is not a record of `test`, or is one of the records
# after it.
expect_another_code() {
  local what="$1" got="$2" earlier
  shift 2
  expect_record "$what" "$got"
  for earlier in "$@"; do
    [[ "$got" != "$earlier" ]] || fail "$what kept the code"
  done
}

# The start of each code case, in a repository of its own: `change`
# changes a file of the code of `main` at `base_one`, and `first` is the
# record of its merge into `base_one`. Then a document changes on
# `change`, and `main` moves in other files, the changelog among them,
# to `base_two`. A case that checks those two steps passes "check".
code_repo() {
  local check="${2:-}"
  repo="$(new_repo "$1")"
  mkdir -p "$repo/.github/workflows"
  printf 'one\ntwo\nthree\nfour\nfive\n' >"$repo/core/main.rs"
  echo "fn lib() {}" >"$repo/core/lib.rs"
  echo "# Changelog" >"$repo/CHANGELOG.md"
  echo "name: test" >"$repo/.github/workflows/test.yml"
  echo "name: build" >"$repo/.github/workflows/build.yml"
  git_in "$repo" add -A
  git_in "$repo" commit --quiet -m "the files of the code case"
  git_in "$repo" checkout --quiet -b change
  sed 's/^five$/five, changed/' "$repo/core/main.rs" >"$repo/core/main.rs.new"
  mv "$repo/core/main.rs.new" "$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "code change"
  base_one="$(git_in "$repo" rev-parse main)"

  merge_into "$repo" "$base_one"
  first="$(record_in "$repo")"
  expect_record "a pull request with code" "$first"
  if [[ "$check" == check ]]; then
    local out build
    build="$(record_in "$repo" build)"
    [[ "$build" == vapor-build-passed-linux-* ]] || fail "build names a record of its own"
    [[ "$build" != "${first/test/build}" ]] || fail "the records of test and build hash the same workflow file"
    out="$(run_in "$repo" lint linux GITHUB_EVENT_NAME=pull_request)"
    [[ -z "$(output_of record "$out")" ]] || fail "lint names a record: $out"
  fi

  # A document changes on the branch: the same code.
  git_in "$repo" checkout --quiet change
  echo "More." >>"$repo/docs/guide.md"
  git_in "$repo" commit --quiet -am "docs change"
  if [[ "$check" == check ]]; then
    merge_into "$repo" "$base_one"
    [[ "$(record_in "$repo")" == "$first" ]] || fail "a push of a document changed the code"
  fi

  # `main` moves in other files, the changelog among them: the same code.
  git_in "$repo" checkout --quiet main
  echo "fn lib() { /* moved */ }" >"$repo/core/lib.rs"
  echo "- A line of another pull request." >>"$repo/CHANGELOG.md"
  git_in "$repo" commit --quiet -am "main moves in other files"
  base_two="$(git_in "$repo" rev-parse main)"
  if [[ "$check" == check ]]; then
    merge_into "$repo" "$base_two"
    [[ "$(record_in "$repo")" == "$first" ]] || fail "a main that moved in other files changed the code"
  fi
}

case_code_that_stays_the_same() {
  code_repo code-same check
}

# `main` changes a file of the code: another code, though the change of
# the branch merges cleanly.
case_code_that_main_changes() {
  local got
  code_repo code-main
  git_in "$repo" checkout --quiet main
  sed 's/^one$/one, on main/' "$repo/core/main.rs" >"$repo/core/main.rs.new"
  mv "$repo/core/main.rs.new" "$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "main changes a file of the code"
  merge_into "$repo" "$(git_in "$repo" rev-parse main)"
  got="$(record_in "$repo")"
  expect_another_code "a file of the code that main changed" "$got" "$first"
}

# The workflow file of a job changes on `main`: the code of that job
# changes, and the code of the other one does not.
case_code_of_a_workflow_file() {
  local build_before got
  code_repo code-workflow
  merge_into "$repo" "$base_two"
  build_before="$(record_in "$repo" build)"
  git_in "$repo" checkout --quiet "$base_two"
  git_in "$repo" checkout --quiet -b main-with-new-test-job
  echo "  # one more step" >>"$repo/.github/workflows/test.yml"
  git_in "$repo" commit --quiet -am "main changes the test job"
  merge_into "$repo" "$(git_in "$repo" rev-parse main-with-new-test-job)"
  got="$(record_in "$repo")"
  expect_another_code "a new test job on main" "$got" "$first"
  [[ "$(record_in "$repo" build)" == "$build_before" ]] || fail "a new test job on main changed the code of build"
}

# One more line of code on the branch, or one more space: another code.
case_code_with_one_more_line_or_space() {
  local got
  code_repo code-line
  git_in "$repo" checkout --quiet change
  echo "six" >>"$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "one more line"
  merge_into "$repo" "$base_two"
  got="$(record_in "$repo")"
  expect_another_code "one more line of code" "$got" "$first"
  git_in "$repo" checkout --quiet change
  git_in "$repo" reset --quiet --hard HEAD~1
  sed 's/^two$/two /' "$repo/core/main.rs" >"$repo/core/main.rs.new"
  mv "$repo/core/main.rs.new" "$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "one more space"
  merge_into "$repo" "$base_two"
  got="$(record_in "$repo")"
  expect_another_code "one more space" "$got" "$first"
}

# A change of the mode of a file is a change of the code.
case_code_with_another_mode() {
  local got
  code_repo code-mode
  git_in "$repo" checkout --quiet change
  # The bit goes on the file and in the index: a system with no file
  # modes (Windows) sees only the second.
  chmod +x "$repo/core/main.rs"
  git_in "$repo" update-index --chmod=+x core/main.rs
  git_in "$repo" commit --quiet -m "the file runs"
  merge_into "$repo" "$base_two"
  got="$(record_in "$repo")"
  expect_another_code "a new mode" "$got" "$first"
}

# A file that goes and a file that moves: another code each. The base
# is the one before `main` changed `core/lib.rs`.
case_code_with_a_file_that_goes_or_moves() {
  local deleted moved
  code_repo code-file
  git_in "$repo" checkout --quiet change
  git_in "$repo" rm --quiet core/lib.rs
  git_in "$repo" commit --quiet -m "a file goes"
  merge_into "$repo" "$base_one"
  deleted="$(record_in "$repo")"
  expect_another_code "a deleted file" "$deleted" "$first"
  git_in "$repo" checkout --quiet change
  git_in "$repo" reset --quiet --hard HEAD~1
  git_in "$repo" mv core/lib.rs core/library.rs
  git_in "$repo" commit --quiet -m "a file moves"
  merge_into "$repo" "$base_one"
  moved="$(record_in "$repo")"
  expect_another_code "a moved file" "$moved" "$first" "$deleted"
}

# The link is written to the index, so that a system with no links
# (Windows) records it the same way.
link_to() {
  local blob
  blob="$(printf '%s' "$1" | git_in "$repo" hash-object -w --stdin)"
  git_in "$repo" update-index --add --cacheinfo "120000,$blob,core/link"
  git_in "$repo" commit --quiet -m "the link points to $1"
  git_in "$repo" checkout --quiet -- core/link
}

# A link that points elsewhere: another code.
case_code_with_a_link_that_points_elsewhere() {
  local to_main to_lib
  code_repo code-link
  git_in "$repo" checkout --quiet change
  link_to main.rs
  merge_into "$repo" "$base_two"
  to_main="$(record_in "$repo")"
  expect_another_code "a new link" "$to_main" "$first"
  git_in "$repo" checkout --quiet change
  link_to lib.rs
  merge_into "$repo" "$base_two"
  to_lib="$(record_in "$repo")"
  expect_another_code "a link that points elsewhere" "$to_lib" "$first" "$to_main"
}

# A pull request of documents only has no code, and no record.
case_code_of_docs_only() {
  local repo out
  repo="$(new_repo code-docs-only)"
  git_in "$repo" checkout --quiet -b change
  echo "More." >>"$repo/docs/guide.md"
  git_in "$repo" commit --quiet -am "docs change"
  merge_into "$repo" main
  out="$(run_in "$repo" test linux GITHUB_EVENT_NAME=pull_request)"
  [[ "$out" == $'mode=skip\nrecord=' ]] || fail "a pull request of documents: want mode=skip and no record, got $out"
}

# The start of each records case, in a directory of its own. The
# records of earlier runs come from a fake `gh`. It writes what it was
# asked. For the list of records it answers with the lines that `--jq`
# would print: expired, the run, its repository, the repository of its
# head, its branch, its head, joined by `:`. For one run it answers with
# its event and its workflow file. The repository holds the merge of
# `change`, a change of code, into `main`, and `pass` is a record of a
# pass of it.
records_repo() {
  local name="$1"
  fake_gh="$fixture/$name-bin/gh"
  mkdir -p "$fixture/$name-bin"
  cat >"$fake_gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$FAKE_GH_LOG"
case "$*" in
  *"/actions/runs/"*)
    if [[ -n "${FAKE_GH_RUN_FAIL:-}" ]]; then
      echo "HTTP 404: Not Found" >&2
      exit 1
    fi
    printf '%s\n' "${FAKE_GH_RUN:-}"
    ;;
  *)
    if [[ -n "${FAKE_GH_FAIL:-}" ]]; then
      echo "HTTP 403: Resource not accessible by integration" >&2
      exit 1
    fi
    printf '%s' "${FAKE_GH_RUNS:-}"
    ;;
esac
EOF
  chmod +x "$fake_gh"
  export FAKE_GH_LOG="$fixture/$name-gh.log"

  repo="$(new_repo "$name")"
  mkdir -p "$repo/.github/workflows"
  echo "name: test" >"$repo/.github/workflows/test.yml"
  echo "name: build" >"$repo/.github/workflows/build.yml"
  git_in "$repo" add -A
  git_in "$repo" commit --quiet -m "the workflows"
  git_in "$repo" checkout --quiet -b change
  echo "// change" >>"$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "code change"
  merge_into "$repo" main
  head_sha="0123456789abcdef0123456789abcdef01234567"
  pass="false:101:7:7:change:$head_sha"
}

# The output of the script in the pull request of `change` of the
# repository 7, with the fake `gh` and the records given. The run of a
# record is a pull request run of the workflow of the job, unless the
# case says otherwise.
with_runs() {
  set -e
  local workflow="$1" runs="$2"
  shift 2
  : >"$FAKE_GH_LOG"
  run_in "$repo" "$workflow" "${SYSTEMS:-linux}" GITHUB_EVENT_NAME=pull_request GITHUB_REPOSITORY=example/vapor \
    VAPOR_SCOPE_HEAD_REF=change VAPOR_SCOPE_GH="$fake_gh" FAKE_GH_RUNS="$runs" \
    FAKE_GH_RUN="pull_request:.github/workflows/$workflow.yml" "$@"
}

case_records_of_a_pass() {
  local summary out record names os
  records_repo records-pass
  summary="$fixture/records-pass-summary.md"
  out="$(with_runs test "$pass" GITHUB_STEP_SUMMARY="$summary")"
  record="$(output_of record "$out")"
  [[ "$(output_of mode "$out")" == passed && "$record" == vapor-test-passed-linux-* ]] ||
    fail "a pass of this code by this pull request: want mode=passed and its record, got $out"
  grep -q -- "name=$record" "$FAKE_GH_LOG" || fail "gh was not asked for the record $record"
  grep -q -- "actions/runs/101" "$FAKE_GH_LOG" || fail "gh was not asked what run 101 is"
  if ! grep -q "https://github.com/example/vapor/actions/runs/101" "$summary" ||
    ! grep -q "0123456789ab" "$summary"; then
    fail "the summary of the job does not name the run and the head of the pass: $(cat "$summary")"
  fi

  out="$(with_runs build "$pass")"
  [[ "$(output_of mode "$out")" == passed && "$(output_of record "$out")" == vapor-build-passed-linux-* ]] ||
    fail "a pass of build: want mode=passed and its record, got $out"

  # The record of each system has its own name.
  names=""
  for os in macos linux windows; do
    out="$(run_in "$repo" test "$os" GITHUB_EVENT_NAME=pull_request)"
    [[ "$(output_of record "$out")" == "vapor-test-passed-$os-"* ]] || fail "test on $os: want a record of $os, got $out"
    names+="$(output_of record "$out" | sed "s/-$os-/-/")"$'\n'
  done
  [[ "$(sort -u <<<"$names" | grep -c .)" == 1 ]] || fail "the systems hash the same code to different codes: $names"

  # gh on Windows ends each line with a carriage return. Nothing of it
  # reaches the summary.
  : >"$summary"
  out="$(with_runs test "$pass"$'\r\n' FAKE_GH_RUN="pull_request:.github/workflows/test.yml"$'\r' \
    GITHUB_STEP_SUMMARY="$summary")"
  [[ "$(output_of mode "$out")" == passed ]] || fail "lines that end in a carriage return: want mode=passed, got $out"
  if grep -q $'\r' "$summary"; then fail "a carriage return reached the summary"; fi

  # A record that does not count comes first; the next one does.
  out="$(with_runs test "false:100:7:9:change:fork"$'\n'"$pass")"
  [[ "$(output_of mode "$out")" == passed ]] || fail "a fork, then a pass of this pull request: want mode=passed, got $out"
}

# Each pass that is not known runs the job in full, and keeps the
# record, so that a green run can write it.
expect_full_with_record() {
  local what="$1" out="$2"
  [[ "$(output_of mode "$out")" == full && "$(output_of record "$out")" == vapor-test-passed-linux-* ]] ||
    fail "$what: want mode=full and a record, got $out"
}

case_records_that_do_not_count() {
  records_repo records-not-counted
  expect_full_with_record "no record" "$(with_runs test "")"
  expect_full_with_record "an expired record" "$(with_runs test "true:101:7:7:change:$head_sha")"
  expect_full_with_record "a record from a fork" "$(with_runs test "false:101:7:9:change:$head_sha")"
  # A fork that was deleted has no head repository: its branch must not
  # take the place of the repository.
  expect_full_with_record "a record from a deleted fork" "$(with_runs test "false:101:7::7:$head_sha")"
  expect_full_with_record "a record with no repository" "$(with_runs test "false:101:::change:$head_sha")"
  expect_full_with_record "a record from another branch" "$(with_runs test "false:101:7:7:other:$head_sha")"
  expect_full_with_record "a record of another workflow" \
    "$(with_runs test "$pass" FAKE_GH_RUN="pull_request:.github/workflows/lint.yml")"
  expect_full_with_record "a record of a run that is no pull request" \
    "$(with_runs test "$pass" FAKE_GH_RUN="workflow_dispatch:.github/workflows/test.yml")"
}

case_records_that_cannot_be_read() {
  local out
  records_repo records-unread
  expect_full_with_record "a run that the API does not describe" "$(with_runs test "$pass" FAKE_GH_RUN_FAIL=1)"
  expect_full_with_record "an API that does not answer" "$(with_runs test "$pass" FAKE_GH_FAIL=1)"
  expect_full_with_record "no gh" "$(with_runs test "$pass" VAPOR_SCOPE_GH="$fixture/no-gh")"
  expect_full_with_record "no repository" "$(with_runs test "$pass" GITHUB_REPOSITORY=)"
  expect_full_with_record "no head branch" "$(with_runs test "$pass" VAPOR_SCOPE_HEAD_REF=)"
  # A run again by hand is how a person asks for the tests.
  out="$(with_runs test "$pass" GITHUB_RUN_ATTEMPT=2)"
  expect_full_with_record "a run again" "$out"
  [[ ! -s "$FAKE_GH_LOG" ]] || fail "a run again asked for a record"
}

# Runs `$2` and what follows with a script in which one function ends its
# shell early, with status 0 and no text, as the bash of Git for Windows
# can do. `$1` is the name of the function and the start of the text that
# it prints there. The script gets this `echo` from its environment.
ending_early() (
  echo() {
    [[ "${FUNCNAME[1]:-} $*" != "$ENDS_EARLY"* ]] || exit 0
    builtin echo "$@"
  }
  export -f echo
  export ENDS_EARLY="$1"
  shift
  "$@"
)

# No answer that is empty lets a job skip its work.
case_a_shell_that_ends_early() {
  local out
  ending_early "decide [scope] changed files" expect full test linux "README.md"
  ending_early "class_of core" expect full test linux $'README.md\ncore/daemon/src/lib.rs'
  records_repo ends-early
  out="$(ending_early "passed_before 101" with_runs test "$pass")"
  expect_full_with_record "a look for a pass that ended early" "$out"
  # The hash of the code: here each `git` of the script ends early.
  out="$(
    git() { exit 0; }
    export -f git
    with_runs test "$pass"
  )"
  [[ "$out" == $'mode=full\nrecord=' ]] || fail "a code that ended early: want mode=full and no record, got $out"
}

# The first job of a workflow asks for every system in one call, and the
# answer says which runner each job takes. A job waits for a macOS or
# Windows runner only when it has work that needs one.
answers_for() {
  local workflow="$1" files="$2"
  env -u GITHUB_EVENT_NAME -u GITHUB_REF -u GITHUB_STEP_SUMMARY VAPOR_SCOPE_FILES="$files" \
    bash "$SCOPE" "$workflow" macos-latest ubuntu-latest windows-latest
}

# `$1` says what was asked, `$2` is the answer, and the rest is
# `<mode>:<runner>` for macOS, Linux, and Windows.
expect_runners() {
  local what="$1" out="$2" name got
  shift 2
  for name in macos-latest ubuntu-latest windows-latest; do
    got="$(output_of "$name-mode" "$out"):$(output_of "$name-runner" "$out")"
    [[ "$got" == "$1" ]] || fail "$what, on $name: want $1, got $got"
    shift
  done
}

case_the_runner_of_each_job() {
  local out
  out="$(answers_for lint "README.md")"
  expect_runners "lint of a document" "$out" skip:ubuntu-latest docs:ubuntu-latest skip:ubuntu-latest
  [[ "$(grep -c . <<<"$out")" == 9 && "$(output_of macos-latest-record "$out")" == "" ]] ||
    fail "want a mode, a record, and a runner for each system, got $out"
  expect_runners "test of the Mac app" "$(answers_for test "$mac_only")" \
    full:macos-latest skip:ubuntu-latest skip:ubuntu-latest
  expect_runners "build of the Windows app" "$(answers_for build "$windows_only")" \
    skip:ubuntu-latest skip:ubuntu-latest full:windows-latest
  expect_runners "test of the core" "$(answers_for test Cargo.lock)" \
    full:macos-latest full:ubuntu-latest full:windows-latest
  # The tests of the daemon have a runner of their own on macOS.
  [[ "$(output_of macos-latest-daemon-runner "$(answers_for test Cargo.lock)")" == macos-latest ]] || fail "the daemon in the test of the core"
  [[ "$(output_of macos-latest-daemon-runner "$(answers_for test "$windows_only")")" == ubuntu-latest ]] || fail "the daemon in the test of the Windows app"
  [[ -z "$(output_of macos-latest-daemon-runner "$(answers_for build Cargo.lock)")" ]] || fail "the daemon in the build"

  # A pass of the same code. The job `others` of macOS still compiles the
  # Swift tests, so that job alone needs its own system.
  records_repo runners
  export SYSTEMS="macos-latest ubuntu-latest windows-latest"
  out="$(with_runs test "$pass")"
  expect_runners "test of code that passed" "$out" \
    passed:macos-latest passed:ubuntu-latest passed:ubuntu-latest
  [[ "$(output_of macos-latest-daemon-runner "$out")" == ubuntu-latest ]] || fail "the daemon in the test of code that passed: $out"
  [[ "$(output_of windows-latest-record "$out")" == vapor-test-passed-windows-* ]] ||
    fail "want the record of each system, got $out"
  expect_runners "build of code that passed" "$(with_runs build "$pass")" \
    passed:ubuntu-latest passed:ubuntu-latest passed:ubuntu-latest
  expect_runners "a run again of code that passed" "$(with_runs test "$pass" GITHUB_RUN_ATTEMPT=2)" \
    full:macos-latest full:ubuntu-latest full:windows-latest

  if bash "$SCOPE" lint linux solaris; then fail "an unknown system after a known one was accepted"; fi
}

case_records_of_lint_and_a_push() {
  local out before
  records_repo records-lint-push
  # Lint never takes a pass: its clippy compiles the tree that a rebase
  # made. It does not ask for a record.
  out="$(with_runs lint "$pass")"
  [[ "$out" == $'mode=full\nrecord=' ]] || fail "lint took a pass: $out"
  if grep -q artifacts "$FAKE_GH_LOG"; then fail "lint asked for a record"; fi

  # A record counts for a pull request only. A push to main asks for the
  # runs of the pull requests, and a tag asks for nothing.
  before="$(git_in "$repo" rev-parse HEAD^1)"
  out="$(with_runs test "$pass" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main VAPOR_SCOPE_BEFORE="$before")"
  [[ "$out" == $'mode=full\nrecord=' ]] || fail "a push to main took a record: $out"
  if grep -q artifacts "$FAKE_GH_LOG"; then fail "a push to main asked for a record"; fi
  out="$(with_runs test "$pass" GITHUB_EVENT_NAME=push GITHUB_REF=refs/tags/v1.0.0 VAPOR_SCOPE_BEFORE="$before")"
  [[ "$out" == $'mode=full\nrecord=' && ! -s "$FAKE_GH_LOG" ]] || fail "a tag took a pass: $out"
}

# A draft waits with macOS and with nothing else. `later` is for the word `true`
# only: with any other answer the Mac works.
case_a_draft_waits_with_macos() {
  local workflow out word
  records_repo draft
  export SYSTEMS="macos-latest ubuntu-latest windows-latest"
  for workflow in lint test build; do
    out="$(with_runs "$workflow" "" VAPOR_SCOPE_DRAFT=true)"
    expect_runners "$workflow of a draft" "$out" later:ubuntu-latest full:ubuntu-latest full:windows-latest
    for word in false "" True 1; do
      expect_runners "$workflow with the word [$word]" "$(with_runs "$workflow" "" VAPOR_SCOPE_DRAFT="$word")" \
        full:macos-latest full:ubuntu-latest full:windows-latest
    done
  done
  [[ "$(output_of macos-latest-daemon-runner "$(with_runs test "" VAPOR_SCOPE_DRAFT=true)")" == ubuntu-latest ]] ||
    fail "the tests of the daemon take a Mac for a draft"
  # A run again of a draft takes no Mac either.
  expect_runners "a run again of a draft" "$(with_runs test "" VAPOR_SCOPE_DRAFT=true GITHUB_RUN_ATTEMPT=2)" \
    later:ubuntu-latest full:ubuntu-latest full:windows-latest
  # The next push of a draft: the Swift tests wait too, and the record of a
  # pass that a Mac made before stays for later.
  expect_runners "test of a draft with code that passed" "$(with_runs test "$pass" VAPOR_SCOPE_DRAFT=true)" \
    later:ubuntu-latest passed:ubuntu-latest passed:ubuntu-latest
  # A record of the same code says nothing about another `main`, so it does not
  # count at "ready", and a green run writes it again.
  out="$(with_runs test "$pass" VAPOR_SCOPE_DRAFT=false VAPOR_SCOPE_ACTION=ready_for_review)"
  expect_runners "test at ready with a record alone" "$out" full:macos-latest full:ubuntu-latest full:windows-latest
  [[ "$(output_of ubuntu-latest-record "$out")" == vapor-test-passed-linux-* ]] || fail "want a record to write, got $out"
  # A job with nothing to do on a Mac does not wait for one.
  expect_runners "lint of a draft of documents" \
    "$(VAPOR_SCOPE_DRAFT=true GITHUB_EVENT_NAME=pull_request bash -c 'VAPOR_SCOPE_FILES=README.md bash "$0" lint macos-latest ubuntu-latest windows-latest' "$SCOPE")" \
    skip:ubuntu-latest docs:ubuntu-latest skip:ubuntu-latest
  # A push to `main` is no draft, whatever the variable says.
  out="$(with_runs test "" VAPOR_SCOPE_DRAFT=true GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main)"
  expect_runners "a push to main" "$out" full:macos-latest full:ubuntu-latest full:windows-latest
}

# "Ready for review" starts each workflow again, on the same head. On a tree that
# did not move, the run of the draft did the work of Linux and Windows. The tree is
# the one of the merge, so another `main` is another tree.
case_ready_repeats_nothing_on_the_same_tree() {
  local out what variable value workflow base
  main_repo ready
  git_in "$repo" checkout --quiet -b change
  base="$(git_in "$repo" rev-parse HEAD^)"
  at_ready() {
    : >"$FAKE_GH_LOG"
    run_in "$repo" "$WORKFLOW" "macos-latest ubuntu-latest windows-latest" GITHUB_EVENT_NAME=pull_request \
      GITHUB_REPOSITORY=example/vapor VAPOR_SCOPE_HEAD_REF=change VAPOR_SCOPE_DRAFT=false \
      VAPOR_SCOPE_ACTION=ready_for_review VAPOR_SCOPE_GH="$fake_gh" \
      MAIN_CACHES="" WORKFLOW="$WORKFLOW" PR_HEAD="$(git_in "$repo" rev-parse change)" "$@"
  }
  # The Mac did nothing in the draft.
  no_mac='del(.jobs[] | select(.name | contains("macos"))) | .total_count = (.jobs | length)'
  for workflow in lint test build; do
    merge_into "$repo" "$base"
    a_tested_main "$workflow"
    out="$(at_ready JOBS="$no_mac")"
    expect_runners "$workflow at ready" "$out" full:macos-latest tested:ubuntu-latest tested:ubuntu-latest
    if grep -q artifacts "$FAKE_GH_LOG"; then fail "$workflow at ready asked for a record of the code"; fi
    # Undone and ready again: the Macs did their work on this tree too.
    expect_runners "$workflow at the second ready" "$(at_ready)" \
      tested:ubuntu-latest tested:ubuntu-latest tested:ubuntu-latest

    # The same head, and `main` moved in another file.
    git_in "$repo" checkout --quiet --detach "$base"
    echo "fn other() {}" >"$repo/core/other.rs"
    git_in "$repo" add -A
    git_in "$repo" commit --quiet -m "main moves"
    merge_into "$repo" "$(git_in "$repo" rev-parse HEAD)"
    expect_runners "$workflow at ready with another main" "$(at_ready)" \
      full:macos-latest full:ubuntu-latest full:windows-latest
  done

  # Another event of the pull request asks for no run of the head.
  merge_into "$repo" "$base"
  a_tested_main lint
  expect_runners "lint after a push" "$(at_ready VAPOR_SCOPE_ACTION=synchronize)" \
    full:macos-latest full:ubuntu-latest full:windows-latest
  if grep -q head_sha "$FAKE_GH_LOG"; then fail "a push asked for the runs of the head"; fi

  while IFS='|' read -r what variable value; do
    # A filter that jq does not take would give the same answer.
    [[ "$variable" != RUNS && "$variable" != JOBS ]] || jq "$value" "$ANSWERS/$(tr A-Z a-z <<<"$variable").json" >/dev/null ||
      fail "$what: jq does not take $value"
    out="$(at_ready "$variable=$value")"
    expect_runners "$what" "$out" full:macos-latest full:ubuntu-latest full:windows-latest
  done <<'CHANGES'
no run of this head|RUNS|.workflow_runs = []
a run of a fork|RUNS|.workflow_runs[].head_repository.id = 9
a run with no repository|RUNS|.workflow_runs[] |= (.repository = null | .head_repository = null)
a run of another branch|RUNS|.workflow_runs[].head_branch = "another"
red jobs|JOBS|.jobs[].conclusion = "failure"
a run that left its work out|JOBS|.jobs[].steps[].conclusion = "skipped"
no answer about the runs|FAIL_AT|runs
no answer about the jobs|FAIL_AT|jobs
a run again|GITHUB_RUN_ATTEMPT|2
no name of the branch|VAPOR_SCOPE_HEAD_REF|
CHANGES
}

# A push and "ready" in one second: GitHub starts only the runs of the push, and
# their message says that the pull request is a draft. The script asks what it is now.
case_a_draft_that_is_ready_by_now() {
  local workflow
  main_repo ready-by-now
  git_in "$repo" checkout --quiet -b change
  merge_into "$repo" "$(git_in "$repo" rev-parse HEAD^)"
  after_the_push() {
    : >"$FAKE_GH_LOG"
    run_in "$repo" "$WORKFLOW" "macos-latest ubuntu-latest windows-latest" GITHUB_EVENT_NAME=pull_request \
      GITHUB_REPOSITORY=example/vapor VAPOR_SCOPE_HEAD_REF=change VAPOR_SCOPE_DRAFT=true \
      VAPOR_SCOPE_ACTION=synchronize VAPOR_SCOPE_PULL=413 VAPOR_SCOPE_GH="$fake_gh" \
      MAIN_CACHES="" WORKFLOW="$WORKFLOW" PR_HEAD="$(git_in "$repo" rev-parse change)" RUNS='.workflow_runs = []' "$@"
  }
  for workflow in lint test build; do
    a_tested_main "$workflow"
    expect_runners "$workflow, ready by now" "$(after_the_push IS_DRAFT=false)" \
      full:macos-latest full:ubuntu-latest full:windows-latest
    # The end of a line on Windows is no part of the answer.
    expect_runners "$workflow, ready by now, with a carriage return" "$(after_the_push IS_DRAFT=false CARRIAGE_RETURN=1)" \
      full:macos-latest full:ubuntu-latest full:windows-latest
    expect_runners "$workflow, still a draft" "$(after_the_push IS_DRAFT=true)" \
      later:ubuntu-latest full:ubuntu-latest full:windows-latest
    expect_runners "$workflow with no answer" "$(after_the_push FAIL_AT=pull)" \
      later:ubuntu-latest full:ubuntu-latest full:windows-latest
    expect_runners "$workflow with no number" "$(after_the_push IS_DRAFT=false VAPOR_SCOPE_PULL=)" \
      later:ubuntu-latest full:ubuntu-latest full:windows-latest
  done
  # It is the run of "ready" then: a tree that the draft tested is not repeated.
  expect_runners "ready by now, on a tested tree" "$(after_the_push IS_DRAFT=false RUNS=. JOBS='del(.jobs[] | select(.name | contains("macos"))) | .total_count = (.jobs | length)')" \
    full:macos-latest tested:ubuntu-latest tested:ubuntu-latest
  # Nobody asks when the message says that it is no draft.
  after_the_push VAPOR_SCOPE_DRAFT=false >/dev/null
  if grep -q pulls/413 "$FAKE_GH_LOG"; then fail "it asked about a pull request that is no draft"; fi
}

# The name of a job is what `main` requires, so the job of a Mac that waits has
# another one. GitHub makes the name from this text.
case_a_mac_that_waits_has_another_name() {
  local workflow file name
  for workflow in lint build; do
    file="$ROOT_DIR/.github/workflows/$workflow.yml"
    name="    name: \${{ needs.scope.outputs[format('{0}-mode', matrix.os)] == 'later' && '$workflow (macOS waits for \"ready\")' || format('$workflow ({0})', matrix.os) }}"
    grep -Fxq -- "$name" "$file" || fail "$workflow.yml names its jobs in another way"
  done
  name="    name: \${{ needs.scope.outputs.macos-latest-mode == 'later' && 'test (macOS waits for \"ready\")' || 'test (macos-latest)' }}"
  grep -Fxq -- "$name" "$ROOT_DIR/.github/workflows/test.yml" || fail "test.yml names the sum in another way"
  # A run again of one job does not ask scope.sh again, so the runner is in the
  # workflow: the one of the system, but no Mac for a job that waits.
  for workflow in lint build; do
    name="    runs-on: \${{ (github.run_attempt == 1 || needs.scope.outputs[format('{0}-mode', matrix.os)] == 'later') && needs.scope.outputs[format('{0}-runner', matrix.os)] || matrix.os }}"
    grep -Fxq -- "$name" "$ROOT_DIR/.github/workflows/$workflow.yml" || fail "a run again of $workflow.yml takes another runner"
  done
  for name in macos-latest-daemon-runner macos-latest-runner; do
    grep -Fxq -- "    runs-on: \${{ (github.run_attempt == 1 || needs.scope.outputs.macos-latest-mode == 'later') && needs.scope.outputs.$name || 'macos-latest' }}" \
      "$ROOT_DIR/.github/workflows/test.yml" || fail "a run again of test.yml takes another runner for $name"
  done
  for workflow in lint test build; do
    file="$ROOT_DIR/.github/workflows/$workflow.yml"
    grep -Fxq '    types: [opened, synchronize, reopened, ready_for_review, converted_to_draft]' "$file" ||
      fail "$workflow.yml does not start at ready"
    grep -Fxq '          VAPOR_SCOPE_DRAFT: ${{ github.event.pull_request.draft }}' "$file" || fail "$workflow.yml does not say what a draft is"
    grep -Fxq '          VAPOR_SCOPE_PULL: ${{ github.event.pull_request.number }}' "$file" || fail "$workflow.yml does not name the pull request"
    grep -Fxq '          VAPOR_SCOPE_ACTION: ${{ github.event.action }}' "$file" || fail "$workflow.yml does not say what happened"
    grep -Fxq '          VAPOR_SCOPE_HEAD_REF: ${{ github.head_ref }}' "$file" || fail "$workflow.yml does not name the branch"
    # No step works for a mode that this test does not know.
    if grep -n "mode == 'later'" "$file" | grep -vE '    (name|runs-on): '; then fail "a step of $workflow.yml works in a draft"; fi
  done
}

# A push to `main` whose tree a pull request tested. The repository holds
# one commit of code on the commit `before`. The fake `gh` has the answers of
# GitHub in files, and runs the filter of the script on them with `jq`. For
# a cache it counts the keys of `main` that begin as the one that is asked
# for. `RUNS` and `JOBS` change an answer, `RAW_JOBS` gives the lines of one,
# and `FAIL_AT` names the question that gets no answer.
main_repo() {
  local name="$1"
  command -v jq >/dev/null || fail "this test needs jq"
  fake_gh="$fixture/$name-bin/gh"
  mkdir -p "$fixture/$name-bin"
  cat >"$fake_gh" <<'FAKE'
#!/usr/bin/env bash
printf '%s\n' "$2" >>"$FAKE_GH_LOG"
[[ "$1 $3 $#" == "api --jq 4" ]] || exit 1
at=repos/example/vapor/actions
case "$2" in
  "$at/caches?ref=refs/heads/main&key="*"&per_page=1")
    question=caches key="${2#*&key=}"
    key="${key%%&*}"
    json="{\"total_count\": $(awk -v key="$key" 'index($0, key) == 1' <<<"$MAIN_CACHES" | wc -l)}"
    ;;
  "$at/workflows/$WORKFLOW.yml/runs?event=pull_request&status=success&per_page=100")
    question=runs json="$(jq "${RUNS:-.}" "$ANSWERS/runs.json")"
    ;;
  "$at/workflows/$WORKFLOW.yml/runs?event=pull_request&status=success&head_sha=${PR_HEAD:-none}&per_page=100")
    question=runs json="$(jq "${RUNS:-.}" "$ANSWERS/runs.json")"
    ;;
  repos/example/vapor/pulls/413) question=pull json="{\"draft\": ${IS_DRAFT:-null}}" ;;
  "$at/runs/201/jobs?per_page=30&page=1") question=jobs json="$(jq "${JOBS:-.}" "$ANSWERS/jobs.json")" ;;
  *) question=unknown json="" ;;
esac
if [[ "$question" == "${FAIL_AT:-}" || "$question" == unknown ]]; then
  echo "HTTP 403: Resource not accessible by integration" >&2
  exit 1
fi
if [[ "$question" == jobs && -n "${RAW_JOBS:-}" ]]; then
  printf '%s\n' "$RAW_JOBS"
else
  jq -r "$4" <<<"$json" | { if [[ -n "${CARRIAGE_RETURN:-}" ]]; then sed $'s/$/\r/'; else cat; fi; }
fi
FAKE
  chmod +x "$fake_gh"
  export FAKE_GH_LOG="$fixture/$name-gh.log" ANSWERS="$fixture/$name-answers"
  mkdir -p "$ANSWERS"

  repo="$(new_repo "$name")"
  mkdir -p "$repo/.github/workflows" "$repo/tools/fuzz"
  echo "name: test" >"$repo/.github/workflows/test.yml"
  echo "version = 4" | tee "$repo/Cargo.lock" >"$repo/tools/fuzz/Cargo.lock"
  echo "[workspace]" >"$repo/Cargo.toml"
  git_in "$repo" add -A
  git_in "$repo" commit --quiet -m "older"
  echo "// before" >>"$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "the main of before"
  echo "// change" >>"$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "code change"
  main_caches=$'macOS-cargo-test-1f\nmacOS-spm-test-2f\nLinux-cargo-test-3f\nWindows-cargo-test-4f'
  a_tested_main test
}

# What GitHub has when a pull request ran `$1` in full on the tree of the
# newest commit.
a_tested_main() {
  local tree began os part step steps
  WORKFLOW="$1"
  before="$(git_in "$repo" rev-parse HEAD^)"
  tree="$(git_in "$repo" rev-parse 'HEAD^{tree}')"
  began="$(jq -nr 'now - 3600 | todate')"
  jq -n --arg tree "$tree" --arg path ".github/workflows/$WORKFLOW.yml" '{workflow_runs: [
    {id: 202, head_commit: {tree_id: "another"}, repository: {id: 7}, head_repository: {id: 7}, event: "pull_request", path: $path},
    {id: 201, head_commit: {tree_id: $tree}, repository: {id: 7}, head_repository: {id: 7}, event: "pull_request", path: $path,
      head_branch: "change"}
  ]}' >"$ANSWERS/runs.json"
  # shellcheck source=scripts/ran.sh
  source "$ROOT_DIR/scripts/ran.sh"
  for os in macos ubuntu windows; do
    while IFS= read -r part; do
      steps="Checkout"$'\n'"Work on the tree $tree"
      while IFS= read -r step; do steps+=$'\n'"$step"; done < <(vapor_work_of "$part" "${os/ubuntu/linux}")
      jq -n --arg name "$part ($os-latest)" --arg began "$began" --arg steps "$steps" \
        '{name: $name, status: "completed", conclusion: "success", runner_group_name: "GitHub Actions",
          started_at: $began, steps: [$steps | split("\n")[] | {name: ., conclusion: "success"}]}'
    done < <(vapor_parts_of_job "$WORKFLOW" "${os/ubuntu/linux}")
  done | jq -s '{total_count: length, jobs: (to_entries | map(.value + {id: (.key + 1)}))}' >"$ANSWERS/jobs.json"
}

# The output of the job on that push. Each case changes one thing.
on_main() {
  : >"$FAKE_GH_LOG"
  run_in "$repo" "$WORKFLOW" "${SYSTEMS:-ubuntu-latest}" GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main \
    GITHUB_REPOSITORY=example/vapor VAPOR_SCOPE_BEFORE="$before" VAPOR_SCOPE_GH="$fake_gh" \
    VAPOR_SCOPE_CACHES="$main_caches" MAIN_CACHES="$main_caches" WORKFLOW="$WORKFLOW" "$@"
}

# `$1` says what is not right, and the rest is given to `on_main`.
expect_full_on_main() {
  local what="$1" out
  shift
  out="$(on_main "$@")"
  [[ "$out" == $'mode=full\nrecord=' ]] || fail "$what: want mode=full and no record, got $out"
}

# The job of Linux in the answer about the jobs, for a filter.
linux='.jobs[] | select(.name | contains("ubuntu"))'

case_main_with_a_tree_that_was_tested() {
  local out summary workflow
  main_repo main-tested
  summary="$fixture/main-tested-summary.md"
  out="$(on_main GITHUB_STEP_SUMMARY="$summary")"
  [[ "$out" == $'mode=tested\nrecord=' ]] || fail "a tree that was tested: want mode=tested, got $out"
  grep -q "https://github.com/example/vapor/actions/runs/201" "$summary" ||
    fail "the summary does not name the run: $(cat "$summary")"

  # A run of a fork on the same tree is before the one that counts, and
  # each line ends in a carriage return.
  out="$(on_main CARRIAGE_RETURN=1 RUNS='.workflow_runs = [(.workflow_runs[1] | .head_repository.id = 9)] + .workflow_runs')"
  [[ "$out" == $'mode=tested\nrecord=' ]] || fail "lines with a carriage return: want mode=tested, got $out"

  # No job of it waits for a macOS or Windows runner, in each workflow.
  SYSTEMS="macos-latest ubuntu-latest windows-latest"
  for workflow in test lint build; do
    main_caches="${main_caches//-test-/-$workflow-}"
    a_tested_main "$workflow"
    expect_runners "a tree that was tested, $workflow" "$(on_main)" \
      tested:ubuntu-latest tested:ubuntu-latest tested:ubuntu-latest
    main_caches="${main_caches//-$workflow-/-test-}"
  done
}

case_main_with_a_run_that_does_not_count() {
  main_repo main-runs
  expect_full_on_main "no run" RUNS='.workflow_runs = []'
  expect_full_on_main "a run on another tree" RUNS='.workflow_runs[1].head_commit.tree_id = "another"'
  expect_full_on_main "a run of a fork" RUNS='.workflow_runs[1].head_repository.id = 9'
  expect_full_on_main "a run of a deleted fork" RUNS='.workflow_runs[1].head_repository = null'
  expect_full_on_main "a run with no repository" \
    RUNS='.workflow_runs[1] |= (.repository = null | .head_repository = null)'
  expect_full_on_main "a run by hand" RUNS='.workflow_runs[1].event = "workflow_dispatch"'
  expect_full_on_main "a run of another workflow" RUNS='.workflow_runs[1].path = ".github/workflows/lint.yml"'
  expect_full_on_main "a run with no number" RUNS='.workflow_runs[1].id = null'
}

case_main_with_a_job_that_did_not_do_its_work() {
  local step steps
  main_repo main-jobs
  expect_full_on_main "no such job" JOBS="del($linux) | .total_count -= 1"
  expect_full_on_main "a red job" JOBS="($linux).conclusion = \"failure\""
  expect_full_on_main "a job that still runs" JOBS="($linux) |= (.status = \"in_progress\" | .conclusion = null)"
  expect_full_on_main "a runner that is not of GitHub" JOBS="($linux).runner_group_name = \"Default\""
  expect_full_on_main "an answer with no count of the jobs" JOBS='.total_count = null'
  expect_full_on_main "more jobs than the answer holds" JOBS='.total_count = 101'
  expect_full_on_main "two jobs of one name" JOBS=".jobs += [($linux | .conclusion = \"failure\" | .id = 99)] | .total_count += 1"
  # Only the red jobs of a run ran again, days after the green ones.
  expect_full_on_main "a job that is eight days old" JOBS="($linux).started_at = (now - 8 * 86400 | todate)"
  expect_full_on_main "a job with no time" JOBS="($linux).started_at = null"
  # The last push of the pull request kept its code, so its run had the mode
  # `passed`: each job is green, and none did its work on this tree.
  expect_full_on_main "a run that left the work to an earlier one" \
    JOBS="($linux).steps[] |= (if .name == \"Checkout\" then . else .conclusion = \"skipped\" end)"
  # The pull request went into another branch, so its merge was another tree.
  expect_full_on_main "a job on the tree of another merge" \
    JOBS="($linux).steps[] |= (.name |= sub(\"Work on the tree .*\"; \"Work on the tree 0123456789abcdef0123456789abcdef01234567\"))"
  steps="$(vapor_work_of test linux)"$'\n'"Work on the tree $(git_in "$repo" rev-parse 'HEAD^{tree}')"
  while IFS= read -r step; do
    expect_full_on_main "the step $step was left out" \
      JOBS="($linux).steps[] |= (if .name == \"$step\" then .conclusion = \"skipped\" else . end)"
    expect_full_on_main "the step $step is not there" JOBS="del(($linux).steps[] | select(.name == \"$step\"))"
    expect_full_on_main "a second step $step was left out" \
      JOBS="($linux).steps += [{name: \"$step\", conclusion: \"skipped\"}]"
  done <<<"$steps"
}

# The checks of macOS and Windows add two jobs up, so each of them has to have done its
# work. That the check itself is green says nothing here.
case_main_with_a_part_that_did_not_do_its_work() {
  local part os step here
  main_repo main-parts
  for part in daemon:macos others:macos daemon:windows others:windows; do
    os="${part#*:}"
    part="${part%:*}"
    SYSTEMS="$os-latest"
    [[ "$(on_main)" == $'mode=tested\n'* ]] || fail "the two parts did their work, got $(on_main)"
    here=".jobs[] | select(.name == \"$part ($os-latest)\")"
    expect_full_on_main "no part $part" JOBS="del($here) | .total_count -= 1"
    expect_full_on_main "a red part $part" JOBS="($here).conclusion = \"failure\""
    expect_full_on_main "a part $part that somebody cancelled" JOBS="($here).conclusion = \"cancelled\""
    expect_full_on_main "a part $part on another tree" \
      JOBS="($here).steps[] |= (.name |= sub(\"Work on the tree .*\"; \"Work on the tree 0123456789abcdef0123456789abcdef01234567\"))"
    while IFS= read -r step; do
      expect_full_on_main "the step $step of $part was left out" \
        JOBS="($here).steps[] |= (if .name == \"$step\" then .conclusion = \"skipped\" else . end)"
    done < <(vapor_work_of "$part" "$os")
  done
}

# The same for the two jobs of Windows, which are one matrix.
case_the_check_of_windows_adds_its_parts_up() {
  local file="$ROOT_DIR/.github/workflows/test.yml" total step parts answer status
  # shellcheck source=scripts/ran.sh
  source "$ROOT_DIR/scripts/ran.sh"
  total="$(awk '/^  windowstotal:$/ { on = 1; next } on && /^  [a-z]/ { exit } on' "$file")"
  [[ "$(awk '/^  windows:$/ { on = 1; next } on && /^  [a-z]/ { exit } on' "$file" |
    sed -n 's/^        part: \[\(.*\)\]$/\1/p')" == "$(vapor_parts_of_job test windows | paste -sd, - | sed 's/,/, /g')" ]] ||
    fail "the jobs of Windows are not the ones that scripts/ran.sh names"
  [[ "$(grep -c '(windows-latest)$' "$file")" == 2 ]] || fail "another job of Windows, or none"
  grep -Fxq '    name: test (windows-latest)' <<<"$total" || fail "the check has another name: $total"
  grep -Fxq '    needs: [scope, windows]' <<<"$total" || fail "the check does not wait for the parts: $total"
  grep -Fxq '    if: ${{ always() }}' <<<"$total" || fail "the check can be left out: $total"
  grep -Fxq '          PARTS: ${{ needs.windows.result }}' <<<"$total" || fail "it does not read the parts: $total"
  [[ "$(grep -m 1 '^      - name: ' <<<"$total")" == "      - name: Add up the parts" ]] || fail "another first step: $total"
  [[ "$(grep -B 1 'continue-on-error' <<<"$total")" == "      - name: Upload the record of this pass"$'\n'"        continue-on-error: true" ]] ||
    fail "a red sum goes on: $total"
  step="$(awk '/^        run: \|$/ { on = 1; next } on && !/^          / { exit } on { sub(/^          /, ""); print }' <<<"$total")"
  [[ -n "$step" ]] || fail "the check runs nothing: $total"
  for parts in success failure cancelled skipped ""; do
    status=0
    PARTS="$parts" bash --noprofile --norc -eo pipefail -c "$step" >/dev/null || status=$?
    answer=red
    [[ "$status" != 0 ]] || answer=green
    [[ "$answer" == "$([[ "$parts" == success ]] && echo green || echo red)" ]] || fail "the parts [$parts] give $answer"
  done
}

# The job that the ruleset of main requires for macOS, as it stands in
# test.yml: it waits for every other job of macOS, starts whatever they did,
# and is green only when each one is.
case_the_check_of_macos_adds_its_parts_up() {
  local file="$ROOT_DIR/.github/workflows/test.yml" total parts step answer mode daemon others status
  total="$(awk '/^  total:$/ { on = 1; next } on && /^  [a-z]/ { exit } on' "$file")"
  parts="$(awk '/^  [a-z0-9]+:$/ { job = $1; sub(/:/, "", job) } /^    name: .*\(macos-latest\)$/ { print job }' "$file" |
    grep -vx total | tr '\n' ' ')"
  [[ "$parts" == "daemon others " ]] || fail "the jobs of macOS are: $parts"
  grep -Fxq "    needs: [scope, daemon, others]" <<<"$total" || fail "the check does not wait for each part: $total"
  # A check that a condition leaves out counts as green.
  grep -Fxq '    if: ${{ always() }}' <<<"$total" || fail "the check can be left out: $total"
  grep -Fxq '          DAEMON: ${{ needs.daemon.result }}' <<<"$total" || fail "it does not read the tests of the daemon: $total"
  grep -Fxq '          OTHERS: ${{ needs.others.result }}' <<<"$total" || fail "it does not read the other tests: $total"
  grep -Fxq '          MODE: ${{ needs.scope.outputs.macos-latest-mode }}' <<<"$total" || fail "it does not know a draft: $total"
  # No step before it, and no way to go on after a red one. Only the record
  # that comes after the sum may fail.
  [[ "$(grep -m 1 '^      - name: ' <<<"$total")" == "      - name: Add up the parts" ]] || fail "another first step: $total"
  [[ "$(grep -B 1 'continue-on-error' <<<"$total")" == "      - name: Upload the record of this pass"$'\n'"        continue-on-error: true" ]] ||
    fail "a red sum goes on: $total"

  step="$(awk '/^        run: \|$/ { on = 1; next } on && !/^          / { exit } on { sub(/^          /, ""); print }' <<<"$total")"
  [[ -n "$step" ]] || fail "the check runs nothing: $total"
  # Only the mode of a draft needs no part. There the check has another name
  # than the required one (case_a_mac_that_waits_has_another_name).
  for mode in full passed tested skip docs "" later; do
    for daemon in success failure cancelled skipped ""; do
      for others in success failure cancelled skipped ""; do
        status=0
        # GitHub starts the bash of a step this way.
        MODE="$mode" DAEMON="$daemon" OTHERS="$others" bash --noprofile --norc -eo pipefail -c "$step" >/dev/null || status=$?
        answer=red
        [[ "$status" != 0 ]] || answer=green
        [[ "$answer" == "$([[ "$mode" == later || "$daemon$others" == successsuccess ]] && echo green || echo red)" ]] ||
          fail "in the mode [$mode] the daemon [$daemon] and the others [$others] give $answer"
      done
    done
  done
}

# Each script of the tests runs whole: a job that runs a part of them leaves
# the others out with no notice.
case_no_job_chooses_among_the_tests() {
  local calls
  calls="$(cat "$ROOT_DIR"/.github/workflows/{lint,test}.yml | grep -oE '^[^#]*\./scripts/(test|e2e|cards)\.sh.*' |
    sed -E 's/^(        run:)? +//' | sort)"
  # The four parts of macOS, the first three of them on Windows too, and all of
  # them in one on Linux.
  [[ "$calls" == "$(printf '%s\n' './scripts/cards.sh' './scripts/cards.sh --no-run' './scripts/e2e.sh' './scripts/e2e.sh --full' './scripts/e2e.sh --jobs 32' \
    './scripts/test.sh --app' './scripts/test.sh --daemon' './scripts/test.sh --daemon' './scripts/test.sh --daemon --no-run' \
    './scripts/test.sh --daemon --no-run' './scripts/test.sh --daemon-rest' './scripts/test.sh --daemon-rest' \
    './scripts/test.sh --daemon-rest --no-run' './scripts/test.sh --others' './scripts/test.sh --others' './scripts/test.sh --others --no-run' \
    './scripts/test.sh --others --no-run' './scripts/test.sh --scripts' './scripts/test.sh --suites' | sort)" ]] ||
    fail "the workflows call the tests in another way: $calls"
}

# A file that does not reach GitHub makes no green test red: the reports of the
# end-to-end tests, which only tell, and the record of a pass. Without the
# record the next push runs the tests again. No other step of a job goes on.
case_only_an_upload_may_fail() {
  local got file
  for file in test build; do
    # Each step by its line, because two jobs have steps with one name.
    got="$(awk '/^      - / { step = NR; name[step] = $0 }
      /^        uses: actions\/upload-artifact@/ { uploads[step] = 1 }
      /^        continue-on-error: true$/ { goes_on[step] = 1 }
      END { for (one in uploads) if (!goes_on[one]) print "line " one ":" name[one] }' \
      "$ROOT_DIR/.github/workflows/$file.yml")"
    [[ -z "$got" ]] || fail "a file that does not reach GitHub makes the job of $file.yml red: $got"
  done
  # The volume in memory has its fallback in the step after it.
  got="$(awk '/^      - name: / { name = $0; sub(/^      - name: /, "", name) } /^        continue-on-error: true$/ { print name }' \
    "$ROOT_DIR"/.github/workflows/{test,build}.yml | sort -u)"
  [[ "$got" == "$(printf '%s\n' "Make a volume in memory for the tests" "Upload e2e report" "Upload the record of this pass" | sort)" ]] ||
    fail "another step goes on after an error: $got"
  [[ "$(grep -c "steps.report.outcome == 'failure'" "$ROOT_DIR/.github/workflows/test.yml")" == \
    "$(grep -c '^        id: report$' "$ROOT_DIR/.github/workflows/test.yml")" ]] || fail "a missing report says nothing"
}

# The question about a job, asked with less than it needs.
case_a_job_with_no_name_or_no_work() {
  local -x VAPOR_SCOPE_GH GITHUB_REPOSITORY=example/vapor WORKFLOW=test
  main_repo ran
  VAPOR_SCOPE_GH="$fake_gh"
  vapor_job_did 201 "test (ubuntu-latest)" "Run tests" 2>/dev/null || fail "the job did its work"
  : >"$FAKE_GH_LOG"
  if vapor_job_did "" "test (ubuntu-latest)" "Run tests" 2>/dev/null; then fail "a run with no number"; fi
  if vapor_job_did 201 "" "Run tests" 2>/dev/null; then fail "a job with no name"; fi
  if vapor_job_did 201 "test (ubuntu-latest)" 2>/dev/null; then fail "a job with no work"; fi
  [[ ! -s "$FAKE_GH_LOG" ]] || fail "a question with no run, no job, or no work went to GitHub"
  if vapor_job_did 201 "test (ubuntu-latest)" "Run tests" "" 2>/dev/null; then fail "a step with no name"; fi
  if vapor_work_of test solaris >/dev/null; then fail "work on no system"; fi
  if vapor_work_of tset linux >/dev/null; then fail "work of no workflow"; fi

  # A clock that says nothing proves no age.
  printf '#!/bin/sh\n' >"$fixture/ran-bin/date"
  chmod +x "$fixture/ran-bin/date"
  if PATH="$fixture/ran-bin:$PATH" vapor_job_did 201 "test (ubuntu-latest)" "Run tests" 2>/dev/null; then
    fail "a job counts with no time of now"
  fi
}

case_main_that_has_to_run() {
  local question file
  main_repo main-runs-itself
  for question in caches runs jobs; do
    expect_full_on_main "no answer to the question about the $question" FAIL_AT="$question"
  done
  expect_full_on_main "main has no cache" MAIN_CACHES=
  expect_full_on_main "main has the cache of another key" MAIN_CACHES="${main_caches/cargo-test-3f/cargo-test-9f}"
  expect_full_on_main "the workflow names no cache" VAPOR_SCOPE_CACHES=
  expect_full_on_main "the workflow names no cache of this system" VAPOR_SCOPE_CACHES=macOS-cargo-test-1f
  SYSTEMS=macos-latest expect_full_on_main "main lost one of two caches" MAIN_CACHES="${main_caches/macOS-spm-test-2f/}"
  expect_full_on_main "a run again" GITHUB_RUN_ATTEMPT=2
  [[ ! -s "$FAKE_GH_LOG" ]] || fail "a run again asked for an earlier run"
  expect_full_on_main "no gh" VAPOR_SCOPE_GH="$fixture/no-gh"
  expect_full_on_main "no repository" GITHUB_REPOSITORY=
  expect_full_on_main "another branch" GITHUB_REF=refs/heads/other
  expect_full_on_main "a tag" GITHUB_REF=refs/tags/v1.0.0
  expect_full_on_main "a run by hand on main" GITHUB_EVENT_NAME=workflow_dispatch
  expect_full_on_main "no commit of before" VAPOR_SCOPE_BEFORE=
  expect_full_on_main "the first push of a branch" VAPOR_SCOPE_BEFORE=0000000000000000000000000000000000000000
  expect_full_on_main "two commits in one push" VAPOR_SCOPE_BEFORE="$(git_in "$repo" rev-parse HEAD~2)"

  # The name of the job holds the runner, and `linux` names none.
  SYSTEMS=linux expect_full_on_main "a system that is not the runner of a job"

  # The key of a cache changes: only a run on main writes the new one.
  for file in Cargo.lock tools/fuzz/Cargo.lock Cargo.toml; do
    echo "# another" >>"$repo/$file"
    git_in "$repo" commit --quiet -am "another $file"
    a_tested_main test
    expect_full_on_main "another $file"
  done
  echo "// more" >>"$repo/core/main.rs"
  git_in "$repo" commit --quiet -am "more code"
  a_tested_main test
  [[ "$(on_main)" == mode=tested* ]] || fail "one more change of code only is a tree that was tested"

  # A merge commit, with the main of before as one of its two parents.
  git_in "$repo" checkout --quiet -b side HEAD^
  echo "side" >"$repo/side.rs"
  git_in "$repo" add side.rs
  git_in "$repo" commit --quiet -m "a side"
  git_in "$repo" checkout --quiet main
  git_in "$repo" merge --quiet --no-ff -m "a merge" side
  a_tested_main test
  expect_full_on_main "a merge commit"
  before="$(git_in "$repo" rev-parse HEAD^2)"
  expect_full_on_main "a merge commit whose second parent is the main of before"
}

# A list of the work that is empty, or a tree that git does not name, proves
# nothing.
case_main_with_work_that_is_not_known() {
  local broken
  main_repo main-no-work
  while IFS= read -r broken; do
    cp "$ROOT_DIR/scripts/ran.sh" "$repo/scripts/ran.sh"
    echo "$broken" >>"$repo/scripts/ran.sh"
    expect_full_on_main "with $broken"
  done <<'BROKEN'
vapor_work_of() { :; }
vapor_work_of() { echo "Run tests"; return 1; }
git() { [[ "$*" == *"{tree}"* ]] || command git "$@"; }
git() { [[ "$*" != *"{tree}"* ]] && command git "$@"; }
BROKEN
  cp "$ROOT_DIR/scripts/ran.sh" "$repo/scripts/ran.sh"
  [[ "$(on_main)" == mode=tested* ]] || fail "the whole script finds the tree that was tested"
}

# Each step of a job that runs a command is work, or it is in the list below.
# So a new one cannot be left out with no notice. The end of a name says that
# the step is for one system only.
case_the_list_of_the_work() {
  local workflow os job part listed in_the_file no_work names_the_tree="Work on the tree \${{ steps.scope.outputs.tree }}"
  # shellcheck source=scripts/ran.sh
  source "$ROOT_DIR/scripts/ran.sh"
  # What prepares the work, what tells of it, and what another mode does.
  no_work="Read what this job runs
Stop with no mode
$names_the_tree
Install cargo-deny
Run the text checks
Compile the Swift tests
Make a volume in memory for the tests
Say that the report is missing
Write the record of this pass"
  # Each job of the file is one that somebody asks about.
  [[ "$(sed -nE '/^jobs:$/,$s/^  ([a-z0-9]+):$/\1/p' "$ROOT_DIR/.github/workflows/test.yml" | tr '\n' ' ')" == "scope test windows windowstotal daemon others total " ]] ||
    fail "test.yml has other jobs"
  while read -r workflow part os key; do
    job="$(awk -v job="${key:-$part}" '/^  [a-z0-9]+:$/ { on = $1 == job ":" } on' "$ROOT_DIR/.github/workflows/$workflow.yml")"
    [[ "$part" == total ]] || grep -Fxq "      - name: $names_the_tree" <<<"$job" ||
      fail "no step of the job $part of $workflow.yml names the tree that it works on"
    listed="$(vapor_work_of "$part" "$os" | sort)"
    # A step whose condition never holds is left out, and the job is green. So
    # each step that runs something has the one condition that fits it, also
    # those that are no work.
    in_the_file="$(no_work="$no_work" awk -v os="$os" -v part="$part" -v matrix="$key" '
      function fits(name, when) {
        if (name == "Add up the parts" || name == "Read what this job runs") return when == ""
        if (name == "Stop with no mode") return when == MODE "\047\047"
        if (name == "Run the text checks") return when == MODE "\047docs\047"
        if (name == "Compile the Swift tests") return when == MODE "\047passed\047"
        if (name == "Say that the report is missing") return when == "always() && steps.report.outcome == \047failure\047"
        if (name == "Write the record of this pass") return when ~ /mode == \047full\047 && [a-z.-]+record != \047\047$/
        if (name ~ /\(Linux\)$/) return when == MODE "\047full\047 && matrix.os == \047ubuntu-latest\047"
        if (name ~ /\(macOS\)$/) return when == MODE "\047full\047 && matrix.scope == \047full\047"
        return when == MODE "\047full\047"
      }
      BEGIN { MODE = "steps.scope.outputs.mode == "; no_work = ENVIRON["no_work"] }
      /^      - / { name = ""; when = ""; other = 0 }
      /^      - name: / { name = $0; sub(/^      - name: /, "", name) }
      /^        if: / {
        when = $0
        gsub(/^        if: (\$\{\{ (!cancelled\(\) && )?)?| \}\}$/, "", when)
        # The jobs of a matrix share their steps, and some of the work is for one
        # of them. What is no work is for each: a guard for one job would be none.
        if (matrix != "" && index("\n" no_work "\n", "\n" name "\n") == 0) {
          other = match(when, / && matrix\.part == \047[a-z]+\047$/) && substr(when, RSTART) != " && matrix.part == \047" part "\047"
          sub(/ && matrix\.part == \047[a-z]+\047$/, "", when)
        }
      }
      /^        run: / && !other {
        if (!fits(name, when)) name = name " [if: " when "]"
        only = name ~ /\(macOS\)/ ? "macos" : name ~ /\(Linux\)/ ? "linux" : name ~ /\(Windows\)/ ? "windows" : os
        if (only == os) print (name == "" ? "a step with no name" : name)
      }' <<<"$job" | grep -Fxv -e "$no_work" | sort)"
    [[ -n "$listed" && "$listed" == "$in_the_file" ]] ||
      fail "the work of $part on $os in scripts/ran.sh is not the one in $workflow.yml: [$listed] and [$in_the_file]"
  done <<'JOBS'
lint lint macos
lint lint linux
lint lint windows
test test linux
test daemon windows windows
test others windows windows
test total windows windowstotal
test daemon macos
test others macos
test total macos
build build macos
build build linux
build build windows
JOBS
}

# The keys that `scope` asks for are the ones that the steps write. SwiftPM has a
# cache on macOS only, the tests of the daemon have one there with the other
# crates and one alone on Windows, and a key of Windows ends before its hash.
case_the_list_of_the_caches() {
  local workflow system file asked written
  for workflow in lint test build; do
    file="$ROOT_DIR/.github/workflows/$workflow.yml"
    for system in macOS Linux Windows; do
      asked="$(sed -n "/VAPOR_SCOPE_CACHES: |/,/GH_TOKEN/s/^            $system-/-/p" "$file" | sort)"
      written="$(sed -n 's/^          key: \${{ runner.os }}//p' "$file" | sort -u)"
      case "$system" in
        macOS) written="$(grep -vE '^-cargo-(others-|daemon-\$)' <<<"$written")" ;;
        Linux) written="$(grep -vE '^-(spm|cargo-daemon|cargo-others)-' <<<"$written")" ;;
        Windows) written="$(grep -vE '^-(spm|cargo-test|cargo-daemon-and-crates)-' <<<"$written" | sed 's/\${{ hashFiles.*//')" ;;
      esac
      [[ -n "$asked" && "$asked" == "$written" ]] ||
        fail "$workflow.yml asks for other caches of $system than it writes: [$asked] and [$written]"
    done
  done
}

case_records_of_a_checkout_with_no_code() {
  local out
  records_repo records-no-code
  # A checkout that is no merge has no code, and asks for no record.
  git_in "$repo" checkout --quiet change
  out="$(with_runs test "$pass")"
  [[ "$out" == $'mode=full\nrecord=' && ! -s "$FAKE_GH_LOG" ]] || fail "a checkout that is no merge took a pass: $out"

  # A merge with no workflow file for the job has no code.
  git_in "$repo" checkout --quiet -b no-test-workflow main
  git_in "$repo" rm --quiet .github/workflows/test.yml
  git_in "$repo" commit --quiet -m "no test workflow"
  merge_into "$repo" no-test-workflow
  out="$(with_runs test "$pass")"
  [[ "$out" == $'mode=full\nrecord=' && ! -s "$FAKE_GH_LOG" ]] || fail "a merge with no test.yml took a pass: $out"

  # A merge that changes nothing has no code: everything runs, and no
  # record is written.
  git_in "$repo" checkout --quiet --detach main
  git_in "$repo" merge --quiet --no-ff --no-edit -s ours change
  out="$(run_in "$repo" test linux GITHUB_EVENT_NAME=pull_request)"
  [[ "$out" == $'mode=full\nrecord=' ]] || fail "a merge that changes nothing: want mode=full and no record, got $out"
}

# The longest cases go first, so that they start first.
CASES=(
  case_code_that_stays_the_same
  case_code_of_a_workflow_file
  case_code_with_a_file_that_goes_or_moves
  case_code_with_one_more_line_or_space
  case_code_with_a_link_that_points_elsewhere
  case_code_that_main_changes
  case_code_with_another_mode
  case_records_of_a_pass
  case_records_that_do_not_count
  case_records_that_cannot_be_read
  case_a_shell_that_ends_early
  case_the_runner_of_each_job
  case_a_draft_waits_with_macos
  case_ready_repeats_nothing_on_the_same_tree
  case_a_draft_that_is_ready_by_now
  case_a_mac_that_waits_has_another_name
  case_main_with_a_job_that_did_not_do_its_work
  case_main_with_a_part_that_did_not_do_its_work
  case_main_that_has_to_run
  case_main_with_a_run_that_does_not_count
  case_main_with_a_tree_that_was_tested
  case_the_list_of_the_work
  case_the_check_of_macos_adds_its_parts_up
  case_the_check_of_windows_adds_its_parts_up
  case_no_job_chooses_among_the_tests
  case_only_an_upload_may_fail
  case_the_list_of_the_caches
  case_main_with_work_that_is_not_known
  case_a_job_with_no_name_or_no_work
  case_records_of_a_checkout_with_no_code
  case_records_of_lint_and_a_push
  case_core_files_of_the_runtime
  case_core_files_of_the_build
  case_core_files_at_the_root
  case_docs_and_the_app_of_one_system
  case_what_the_apps_share
  case_single_files
  case_events_and_arguments
  case_pull_request_of_docs
  case_pull_request_of_core
  case_pull_request_that_moves_a_file
  case_pull_request_with_an_accent
  case_pull_request_with_no_merge
  case_push_to_main
  case_code_of_docs_only
)

run_cases scope-test "$fixture" "${CASES[@]}"
echo "[scope-test] OK"
