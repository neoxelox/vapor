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
  cp "$SCOPE" "$ROOT_DIR/scripts/parts.sh" "$repo/scripts/"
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

  # A pass of the same code. The macOS `test` job still compiles the
  # Swift tests, so it alone needs its own system.
  records_repo runners
  export SYSTEMS="macos-latest ubuntu-latest windows-latest"
  out="$(with_runs test "$pass")"
  expect_runners "test of code that passed" "$out" \
    passed:macos-latest passed:ubuntu-latest passed:ubuntu-latest
  [[ "$(output_of windows-latest-record "$out")" == vapor-test-passed-windows-* ]] ||
    fail "want the record of each system, got $out"
  expect_runners "build of code that passed" "$(with_runs build "$pass")" \
    passed:ubuntu-latest passed:ubuntu-latest passed:ubuntu-latest
  expect_runners "a run again of code that passed" "$(with_runs test "$pass" GITHUB_RUN_ATTEMPT=2)" \
    full:macos-latest full:ubuntu-latest full:windows-latest

  if bash "$SCOPE" lint linux solaris; then fail "an unknown system after a known one was accepted"; fi
}

case_records_of_lint_and_a_push() {
  local out before ref
  records_repo records-lint-push
  # Lint never takes a pass: its clippy compiles the tree that a rebase
  # made. It does not ask for a record.
  out="$(with_runs lint "$pass")"
  [[ "$out" == $'mode=full\nrecord=' && ! -s "$FAKE_GH_LOG" ]] || fail "lint took a pass: $out"

  # With no pull request, a pass is never asked for: a push to main and
  # a tag run in full.
  before="$(git_in "$repo" rev-parse HEAD^1)"
  for ref in refs/heads/main refs/tags/v1.0.0; do
    out="$(with_runs test "$pass" GITHUB_EVENT_NAME=push GITHUB_REF="$ref" VAPOR_SCOPE_BEFORE="$before")"
    [[ "$out" == $'mode=full\nrecord=' && ! -s "$FAKE_GH_LOG" ]] || fail "a push to $ref took a pass: $out"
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
