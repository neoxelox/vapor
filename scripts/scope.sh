#!/usr/bin/env bash
set -euo pipefail

# Says what a CI job has to run for the change under test. Prints two
# lines in the form of `$GITHUB_OUTPUT`: `mode=<full|docs|skip|passed|tested|later>`
# and `record=<name>`.
#
#   usage: scope.sh <workflow> <os> [<os>...]
#     workflow  lint | test | build
#     os        macos | linux | windows, or the runner label of the
#               matrix (macos-latest, ubuntu-latest, windows-latest)
#
# With more than one <os>, each one is a runner label. Each line starts
# with it (`macos-latest-mode=skip`), and a third line for each says
# which runner the job takes (`macos-latest-runner=ubuntu-latest`): a job
# with nothing to do on its own system takes the runner that waits the
# least. The tests of the Rust workspace are a job of their own on macOS, and
# `macos-latest-daemon-runner` is its runner.
#
#   full    run every step of the job
#   docs    run the text checks only (`scripts/lint.sh docs`)
#   skip    run nothing: the change touches nothing that the job checks
#   passed  an earlier run of this pull request ran the job in full on
#           this system, green, on the same code (below)
#   tested  the job has nothing to do: a run of the pull request did all of
#           its work on exactly this tree (below)
#   later   a job of macOS waits: the pull request is a draft (below)
#
#   record  the name of the artifact that says "this code passed this
#           job in full on this system". A job that ran in full and is
#           green uploads it. Empty when the code is not known.
#
# A job starts and reports whatever the answer is. The ruleset of
# `main` requires each check by its name, and a check that never
# reports blocks the merge, so a job with nothing to do passes in
# seconds and is not left out.
#
# Each changed file is of one class, and the classes decide:
#
#   docs     Markdown outside `.github/`, `docs/`, the agent files,
#            `LICENSE`. No test and no build reads them. The text
#            checks do.
#   macos    `apps/macos/`, `assets/macos/`, `tools/vm/driver/`: the
#            Mac app, what it bundles, and the Swift driver of Tier VM.
#            Everything in the targets of the app and in the driver is
#            of this class, Markdown too: the build reads its
#            resources.
#   windows  `apps/windows/`, `assets/windows/`, but not the picture
#            there that the CLI has in it, which is of the core.
#   linux    `apps/linux/`, `assets/linux/`.
#   apps     every other asset (`assets/locales/` and the rest): what
#            the apps share. It counts for each system that has an app
#            under `apps/`.
#   core     everything else: the Rust workspace, the scripts, the
#            workflows, and any path that no rule names.
#
# The app of one system is built by the jobs of that system only, so
# a change to it runs those jobs and no others. The core runs on every
# system, so a change to it runs everything.
#
# scripts/parts.sh has the rules. A Markdown file that a build or a test
# starts to read is no longer docs: name it there in the same change.
#
# The answer is `full` whenever the changed files are not known: a
# release, a checkout with no history, an event that is neither a pull
# request nor a push to `main`. A wrong `full` costs minutes, and a
# wrong `skip` lets a break through.
#
# A push to a pull request often changes no code: a document, or a
# rebase over a `main` that moved in other files. `test` and `build`
# then do not repeat a pass of the same code on the same system (owner,
# 2026-12-05). The code of a pull request is each file that the merge
# changes against its base and that is not docs, with its modes and
# its content on the base and after the change (blob ids), and the
# workflow file of the job. When `main` changed one of those files
# between two bases, the code differs. A file that only `main` changed
# is not in the code: `lint` compiles what a rebase adds under the
# pull request (clippy on every target), the macOS `test` job compiles
# the Swift tests, and `main` tests and builds the whole tree at the
# merge. The answer is `full`, with the reason in the log, whenever a
# pass is not known: no record, an expired record, a record from a
# fork, from another branch, or from a run that is not a pull request
# run of the job, a run again, an API that does not answer.
#
# A merge often gives `main` the very tree that the last run of the pull
# request tested. `lint`, `test`, and `build` then do not repeat it on
# `main` (owner, 2026-12-27). The proof is the entry of that run, which
# GitHub alone writes (scripts/ran.sh), and never a file that a job
# uploads. Each of these has to hold, or the answer is `full`:
#
#   - The push is one commit on the `main` of before, as a merge makes it.
#   - The run is a pull request run of this workflow, of this repository.
#   - The job of this system is green in it, on a runner of GitHub, in the
#     last seven days, and did each step of its work. A pass of only the same
#     code (`passed`) left them out, so it does not count here.
#   - One of these steps has the tree of this commit in its name. The job
#     asks git for the tree of its checkout, which is the merge of the pull
#     request into its base. So it does not matter what the base was. Who can
#     push a branch with another workflow file can write any name there, and
#     can also change this script: they are trusted.
#   - `main` has the caches of this job (`VAPOR_SCOPE_CACHES`, one key on a
#     line), and this commit changes no file that a key is made of. Pull
#     requests read the caches of `main`, and only a full run on `main`
#     writes them.

#
# A draft waits with macOS, whose machines are few (owner, 2026-12-29). Its
# review and the jobs of Linux and Windows send most changes back one time, and
# a Mac that tested the first form worked for nothing. The workflows give a job
# that waits another name, so the check that `main` requires is missing and not
# green. "Ready for review" starts the workflows again: macOS runs in full, and
# another system repeats nothing when a run of this head did its work on exactly
# this tree, the merge into `main`. With another `main` it is another tree, and it
# runs in full. GitHub makes that merge at a push, and not at "ready". A record of
# the same code is not enough here: it says nothing about what `main` changed, and
# these machines wait for nobody.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TAB=$'\t'

# shellcheck source=scripts/parts.sh
source "$ROOT_DIR/scripts/parts.sh"
# shellcheck source=scripts/ran.sh
source "$ROOT_DIR/scripts/ran.sh"

usage() {
  echo "usage: $0 <lint|test|build> <macos|linux|windows> [<os>...]" >&2
  exit 2
}

[[ $# -ge 2 ]] || usage
WORKFLOW="$1"
case "$WORKFLOW" in
  lint | test | build) ;;
  *) usage ;;
esac

# The runner of the job on the system `$1`, for its mode `$2`. With an
# answer that is not known the job keeps the runner of its system.
runner_for() {
  case "$2:$WORKFLOW:$1" in
    skip:* | tested:* | later:*) echo ubuntu-latest ;;
    # It compiles the Swift tests, which no other system can.
    passed:test:macos-*) echo "$1" ;;
    passed:*) echo ubuntu-latest ;;
    *) echo "$1" ;;
  esac
}

if [[ $# -gt 2 ]]; then
  shift
  for name in "$@"; do
    answer="$("$BASH" "${BASH_SOURCE[0]}" "$WORKFLOW" "$name")"
    mode="$(sed -n 's/^mode=//p' <<<"$answer")"
    echo "$name-mode=$mode"
    echo "$name-record=$(sed -n 's/^record=//p' <<<"$answer")"
    echo "$name-runner=$(runner_for "$name" "$mode")"
    if [[ "$WORKFLOW:$name" == test:macos-* ]]; then
      # It compiles nothing for a pass of the same code.
      [[ "$mode" != passed ]] || mode=skip
      echo "$name-daemon-runner=$(runner_for "$name" "$mode")"
    fi
  done
  exit 0
fi
case "$2" in
  macos | macos-*) OS=macos ;;
  linux | ubuntu-*) OS=linux ;;
  windows | windows-*) OS=windows ;;
  *) usage ;;
esac

# Prints the changed files, one on a line, as `<status><tab><path>`.
# Fails when they are not known. `--no-renames` lists both names of a
# moved file, so a file that leaves a class still counts for it. With
# `core.quotePath` off, a name with a letter outside ASCII is printed
# as it is; a name that git still quotes matches no class and is core.
changed_files() {
  # The tests of this script give the list. A line with no status is a
  # change of the content.
  if [[ -n "${VAPOR_SCOPE_FILES+set}" ]]; then
    printf '%s\n' "$VAPOR_SCOPE_FILES"
    return 0
  fi
  case "${GITHUB_EVENT_NAME:-}" in
    pull_request)
      # The checkout of a pull request is the merge of its head into
      # the base, and the first parent of that merge is the base.
      git -C "$ROOT_DIR" rev-parse --verify --quiet 'HEAD^2' >/dev/null || return 1
      git -C "$ROOT_DIR" -c core.quotePath=false diff --name-status --no-renames 'HEAD^1' HEAD
      ;;
    push)
      # A tag is a release, and a release runs everything.
      [[ "${GITHUB_REF:-}" == "refs/heads/main" ]] || return 1
      local before="${VAPOR_SCOPE_BEFORE:-}"
      [[ "$before" =~ ^[0-9a-f]{40}$ ]] || return 1
      git -C "$ROOT_DIR" cat-file -e "${before}^{commit}" 2>/dev/null || return 1
      git -C "$ROOT_DIR" -c core.quotePath=false diff --name-status --no-renames "$before" HEAD
      ;;
    *)
      return 1
      ;;
  esac
}

# The systems that have an app: the folders under `apps/`. What the
# apps share counts for each of them.
app_systems() {
  # The tests of this script give the list.
  if [[ -n "${VAPOR_SCOPE_APPS+set}" ]]; then
    echo "$VAPOR_SCOPE_APPS"
    return 0
  fi
  local system found=""
  for system in macos windows linux; do
    [[ -d "$ROOT_DIR/apps/$system" ]] && found="$found $system"
  done
  echo "$found"
}

decide() {
  local files core=0 docs=0 shared=0 line status file tab=$'\t' system
  local need_macos=0 need_windows=0 need_linux=0
  if ! files="$(changed_files)"; then
    echo "[scope] the changed files are not known: full" >&2
    echo full
    return 0
  fi
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    if [[ "$line" == *"$tab"* ]]; then
      status="${line%%"$tab"*}"
      file="${line#*"$tab"}"
    else
      status=M
      file="$line"
    fi
    case "$(vapor_class_of "$status" "$file")" in
      docs) docs=$((docs + 1)) ;;
      apps) shared=$((shared + 1)) ;;
      macos) need_macos=$((need_macos + 1)) ;;
      windows) need_windows=$((need_windows + 1)) ;;
      linux) need_linux=$((need_linux + 1)) ;;
      # `core`, and a file whose class did not come back.
      *) core=$((core + 1)) ;;
    esac
  done <<<"$files"

  if [[ $shared -gt 0 ]]; then
    local systems
    systems="$(app_systems)"
    # With no app to build them, nothing says who reads these files.
    [[ -n "${systems// /}" ]] || core=$((core + shared))
    for system in $systems; do
      case "$system" in
        macos) need_macos=$((need_macos + shared)) ;;
        windows) need_windows=$((need_windows + shared)) ;;
        linux) need_linux=$((need_linux + shared)) ;;
      esac
    done
  fi
  echo "[scope] changed files: $core core, $docs docs, $shared shared by the apps;" \
    "for macos $need_macos, windows $need_windows, linux $need_linux" >&2

  local need_here
  case "$OS" in
    macos) need_here=$need_macos ;;
    windows) need_here=$need_windows ;;
    linux) need_here=$need_linux ;;
  esac
  if [[ $((core + docs + need_macos + need_windows + need_linux)) -eq 0 || $core -gt 0 ]]; then
    echo full
  elif [[ $need_here -gt 0 ]]; then
    echo full
  elif [[ "$WORKFLOW" == lint && "$OS" == linux ]]; then
    # One job runs the text checks for every change that no full lint
    # covers on this runner.
    echo docs
  else
    echo skip
  fi
}

# The jobs that take a pass of the same code. `lint` is not one: its
# clippy compiles every target of the tree that a rebase made.
reuses_a_pass() {
  [[ "$WORKFLOW" == test || "$WORKFLOW" == build ]]
}

# Prints the hash of the code of a pull request (see the top of this
# file). Fails, and says why, when it is not known.
code_of_change() {
  if [[ "${GITHUB_EVENT_NAME:-}" != pull_request ]]; then
    echo "[scope] no record: not a pull request" >&2
    return 1
  fi
  if ! git -C "$ROOT_DIR" rev-parse --verify --quiet 'HEAD^2' >/dev/null; then
    echo "[scope] no record: the checkout is not the merge of a pull request" >&2
    return 1
  fi
  local raw line meta file code=""
  # One line for each file: `:<mode> <mode> <blob> <blob> <status>`,
  # a tab, the path. Full blob ids: the content, every space of it.
  if ! raw="$(git -C "$ROOT_DIR" -c core.quotePath=false diff --raw --no-abbrev --no-renames 'HEAD^1' HEAD)"; then
    echo "[scope] no record: git did not list the changed files" >&2
    return 1
  fi
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    meta="${line%%"$TAB"*}"
    file="${line#*"$TAB"}"
    [[ "$(vapor_class_of "${meta##* }" "$file")" != docs ]] || continue
    code+="$line"$'\n'
  done <<<"$raw"
  if [[ -z "$code" ]]; then
    echo "[scope] no record: the change holds no file of code" >&2
    return 1
  fi
  # What the job runs is part of what a pass covers.
  local workflow
  if ! workflow="$(git -C "$ROOT_DIR" ls-tree HEAD -- ".github/workflows/$WORKFLOW.yml")" ||
    [[ -z "$workflow" ]]; then
    echo "[scope] no record: .github/workflows/$WORKFLOW.yml is not in the merge" >&2
    return 1
  fi
  printf '%s%s\n' "$code" "$workflow" | git -C "$ROOT_DIR" hash-object --stdin
}

# Whether a run of this pull request uploaded the record `$1`. Prints
# the id of that run and its head. A record counts when it has not
# expired, and its run is a pull request run of the workflow of this
# job, of this repository (a fork cannot plant one), on the head branch
# of this pull request. A run again by hand (attempt 2 and later) runs
# in full: it is how a person asks for the tests. Fails, and says why,
# when no such run is known.
passed_before() {
  local record="$1" gh="${VAPOR_SCOPE_GH:-gh}" lines line expired run repo head_repo branch head source
  if [[ "${GITHUB_RUN_ATTEMPT:-1}" != 1 ]]; then
    echo "[scope] this run is attempt ${GITHUB_RUN_ATTEMPT}: a run again runs in full" >&2
    return 1
  fi
  if [[ -z "${GITHUB_REPOSITORY:-}" || -z "${VAPOR_SCOPE_HEAD_REF:-}" ]]; then
    echo "[scope] the repository or the head branch is not known" >&2
    return 1
  fi
  if ! command -v "$gh" >/dev/null 2>&1; then
    echo "[scope] $gh is not installed: the records cannot be read" >&2
    return 1
  fi
  # One line for each record, its fields joined by `:`, which no branch
  # name holds. A tab would not do: `read` folds two tabs into one, and
  # an empty field would shift the ones after it.
  if ! lines="$("$gh" api -X GET "repos/$GITHUB_REPOSITORY/actions/artifacts" \
    -f name="$record" -f per_page=100 \
    --jq '.artifacts[] | [.expired, .workflow_run.id, .workflow_run.repository_id,
      .workflow_run.head_repository_id, .workflow_run.head_branch, .workflow_run.head_sha]
      | map(if . == null then "" else tostring end) | join(":")')"; then
    echo "[scope] the API did not list the records" >&2
    return 1
  fi
  while IFS= read -r line; do
    # gh on Windows can end a line with a carriage return.
    line="${line%$'\r'}"
    [[ -n "$line" ]] || continue
    IFS=: read -r expired run repo head_repo branch head <<<"$line"
    if [[ "$expired" != false ]]; then
      echo "[scope] run $run: its record expired" >&2
    elif [[ -z "$repo" || "$repo" != "$head_repo" ]]; then
      echo "[scope] run $run comes from a fork: not counted" >&2
    elif [[ "$branch" != "$VAPOR_SCOPE_HEAD_REF" ]]; then
      echo "[scope] run $run comes from the branch $branch: not counted" >&2
    elif ! source="$("$gh" api "repos/$GITHUB_REPOSITORY/actions/runs/$run" --jq '"\(.event):\(.path)"')"; then
      echo "[scope] the API did not describe run $run: not counted" >&2
    elif [[ "${source%$'\r'}" != "pull_request:.github/workflows/$WORKFLOW.yml" ]]; then
      echo "[scope] run $run is not a pull request run of $WORKFLOW.yml: not counted" >&2
    else
      echo "$run$TAB$head"
      return 0
    fi
  done <<<"$lines"
  echo "[scope] no run of this pull request passed this job on this code" >&2
  return 1
}

# Whether each job that does the work of this one did it in the run `$1`, on
# the tree `$3`. `$2` is the runner in the names of the jobs.
the_run_did_the_work() {
  local parts part work step steps
  parts="$(vapor_parts_of_job "$WORKFLOW" "$OS")" || parts=""
  while IFS= read -r part; do
    if ! work="$(vapor_work_of "$part" "$OS")" || [[ -z "$work" ]]; then
      echo "[scope] the work of the job [$part] is not known" >&2
      return 1
    fi
    steps=("Work on the tree $3")
    while IFS= read -r step; do steps+=("$step"); done <<<"$work"
    vapor_job_did "$1" "$part ($2)" "${steps[@]}" || return 1
  done <<<"$parts"
}

# Whether an earlier run of this workflow on the head of this pull request did
# the work of the job on the runner `$1`, on exactly the tree of this merge. So
# `main` did not move either. Prints the id of that run. Fails, and says why,
# when that is not known.
tested_on_this_head() {
  local label="$1" gh="${VAPOR_SCOPE_GH:-gh}" head tree lines line run repo head_repo branch
  if [[ "${GITHUB_RUN_ATTEMPT:-1}" != 1 ]]; then
    echo "[scope] this run is attempt ${GITHUB_RUN_ATTEMPT}: a run again runs in full" >&2
    return 1
  fi
  if [[ -z "${GITHUB_REPOSITORY:-}" || -z "${VAPOR_SCOPE_HEAD_REF:-}" ]] || ! command -v "$gh" >/dev/null 2>&1; then
    echo "[scope] the repository or the head branch is not known, or $gh is not installed" >&2
    return 1
  fi
  if ! head="$(git -C "$ROOT_DIR" rev-parse --verify --quiet 'HEAD^2')" ||
    ! tree="$(git -C "$ROOT_DIR" rev-parse --verify --quiet 'HEAD^{tree}')" || [[ -z "$head" || -z "$tree" ]]; then
    echo "[scope] the checkout is not the merge of a pull request" >&2
    return 1
  fi
  if ! lines="$("$gh" api "repos/$GITHUB_REPOSITORY/actions/workflows/$WORKFLOW.yml/runs?event=pull_request&status=success&head_sha=$head&per_page=100" \
    --jq '.workflow_runs[] | [.id, .repository.id, .head_repository.id, .head_branch]
      | map(if . == null then "" else tostring end) | join(":")')"; then
    echo "[scope] the API did not list the runs of this head" >&2
    return 1
  fi
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    IFS=: read -r run repo head_repo branch <<<"${line%$'\r'}"
    if [[ -z "$repo" || "$repo" != "$head_repo" || "$branch" != "$VAPOR_SCOPE_HEAD_REF" ]]; then
      echo "[scope] run $run is not one of this pull request: not counted" >&2
    elif the_run_did_the_work "$run" "$label" "$tree"; then
      echo "$run"
      return 0
    fi
  done <<<"$lines"
  echo "[scope] no run of this head did the work of this job on this tree" >&2
  return 1
}

# Whether a pull request run of this workflow did the work of the job on the
# runner `$1`, on exactly the tree of this push to `main` (see the top of
# this file). Prints the id of that run. Fails, and says why, when that is
# not known.
tested_before_the_merge() {
  local label="$1" gh="${VAPOR_SCOPE_GH:-gh}" before="${VAPOR_SCOPE_BEFORE:-}" system tree parents caches=0
  local key count lines line run repo head_repo event path
  if [[ "${GITHUB_RUN_ATTEMPT:-1}" != 1 ]]; then
    echo "[scope] this run is attempt ${GITHUB_RUN_ATTEMPT}: a run again runs in full" >&2
    return 1
  fi
  if [[ -z "${GITHUB_REPOSITORY:-}" ]] || ! command -v "$gh" >/dev/null 2>&1; then
    echo "[scope] the repository is not known, or $gh is not installed" >&2
    return 1
  fi
  case "$OS:$label" in
    macos:macos-*) system=macOS ;;
    linux:ubuntu-*) system=Linux ;;
    windows:windows-*) system=Windows ;;
    *)
      echo "[scope] $label is not the runner in the name of a job" >&2
      return 1
      ;;
  esac
  parents="$(git -C "$ROOT_DIR" rev-list --parents -n 1 HEAD)" || parents=""
  if [[ ! "$parents" =~ ^[0-9a-f]{40}\ [0-9a-f]{40}$ || "${parents#* }" != "$before" ]]; then
    echo "[scope] this push is not one commit on the main of before" >&2
    return 1
  fi
  if ! git -C "$ROOT_DIR" diff --quiet "$before" HEAD -- ':(glob)**/Cargo.lock' Cargo.toml; then
    echo "[scope] the caches of this job get another key: main runs, and writes them" >&2
    return 1
  fi
  while IFS= read -r key; do
    [[ "$key" == "$system-"* ]] || continue
    count="$("$gh" api "repos/$GITHUB_REPOSITORY/actions/caches?ref=refs/heads/main&key=$key&per_page=1" --jq .total_count)" || count=""
    if [[ ! "${count%$'\r'}" =~ ^[1-9][0-9]*$ ]]; then
      echo "[scope] main has no cache $key: it runs, and writes one" >&2
      return 1
    fi
    caches=$((caches + 1))
  done <<<"${VAPOR_SCOPE_CACHES:-}"
  if ((caches == 0)); then
    echo "[scope] the workflow names no cache of this job" >&2
    return 1
  fi
  if ! tree="$(git -C "$ROOT_DIR" rev-parse --verify --quiet 'HEAD^{tree}')" || [[ -z "$tree" ]]; then
    echo "[scope] the tree of this commit is not known" >&2
    return 1
  fi
  # The head of a pull request that holds all of `main` has the tree of the
  # merge. That finds the run, one line for each, and it proves nothing.
  if ! lines="$(VAPOR_TREE="$tree" "$gh" api "repos/$GITHUB_REPOSITORY/actions/workflows/$WORKFLOW.yml/runs?event=pull_request&status=success&per_page=100" \
    --jq '.workflow_runs[] | select(.head_commit.tree_id == env.VAPOR_TREE)
      | [.id, .repository.id, .head_repository.id, .event, .path]
      | map(if . == null then "" else tostring end) | join(":")')"; then
    echo "[scope] the API did not list the runs of the pull requests" >&2
    return 1
  fi
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    IFS=: read -r run repo head_repo event path <<<"${line%$'\r'}"
    if [[ -z "$repo" || "$repo" != "$head_repo" ]]; then
      echo "[scope] run $run comes from a fork: not counted" >&2
    elif [[ "$event:$path" != "pull_request:.github/workflows/$WORKFLOW.yml" ]]; then
      echo "[scope] run $run is not a pull request run of $WORKFLOW.yml: not counted" >&2
    elif the_run_did_the_work "$run" "$label" "$tree"; then
      echo "$run"
      return 0
    fi
  done <<<"$lines"
  echo "[scope] no run of a pull request did the work of this job on this tree" >&2
  return 1
}

# A line for the log, and for the summary of the job when there is one.
say() {
  echo "[scope] $1" >&2
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n' "$1" >>"$GITHUB_STEP_SUMMARY" || true
  fi
}

# Whether the pull request is a draft now. The message of a push says what it was at
# the push. For a push and "ready" in one second GitHub started only the runs of the
# push (2026-12-29), and the Macs waited for a "ready" that was over. With no answer
# the message counts.
is_a_draft() {
  local gh="${VAPOR_SCOPE_GH:-gh}" now=""
  [[ "${GITHUB_EVENT_NAME:-}:${VAPOR_SCOPE_DRAFT:-}" == pull_request:true ]] || return 1
  if [[ "${VAPOR_SCOPE_PULL:-}" =~ ^[0-9]+$ && -n "${GITHUB_REPOSITORY:-}" ]] && command -v "$gh" >/dev/null 2>&1; then
    now="$("$gh" api "repos/$GITHUB_REPOSITORY/pulls/$VAPOR_SCOPE_PULL" --jq .draft)" || now=""
    now="${now%$'\r'}"
    echo "[scope] GitHub says that this pull request is a draft now: ${now:-no answer}" >&2
  fi
  [[ "$now" != false ]]
}

# An answer with no text is no answer, whatever its status: the bash of
# Git for Windows can end a `$( )` early with status 0. The job then runs
# in full, so it never skips its work for such an answer.
MODE="$(decide)"
[[ -n "$MODE" ]] || MODE=full
# The message of the push said "draft", and "ready" came before this job: it is the
# run of "ready".
AT_READY=false
[[ "${GITHUB_EVENT_NAME:-}:${VAPOR_SCOPE_ACTION:-}" != pull_request:ready_for_review ]] || AT_READY=true
DRAFT=false
if is_a_draft; then
  DRAFT=true
elif [[ "${GITHUB_EVENT_NAME:-}:${VAPOR_SCOPE_DRAFT:-}" == pull_request:true ]]; then
  AT_READY=true
fi
# Only the word `true` in the message of the run makes a job wait.
if [[ "$OS:$DRAFT:$MODE" == macos:true:full ]]; then
  MODE=later
  say "$WORKFLOW on $OS: later. This pull request is a draft, and no Mac works for one. \`gh pr ready\` starts this job."
fi
RECORD=""
if [[ "$MODE" == full ]] && reuses_a_pass; then
  if CODE="$(code_of_change)" && [[ -n "$CODE" ]]; then
    RECORD="vapor-$WORKFLOW-passed-$OS-$CODE"
    if [[ "$AT_READY" == false ]] && PASS="$(passed_before "$RECORD")" && [[ -n "$PASS" ]]; then
      MODE=passed
      RUN="${PASS%%"$TAB"*}"
      HEAD="${PASS#*"$TAB"}"
      say "$WORKFLOW on $OS: passed. Run ${GITHUB_SERVER_URL:-https://github.com}/$GITHUB_REPOSITORY/actions/runs/$RUN ran this job in full on head ${HEAD:0:12}, on the same code, and it was green. This run does not repeat it (record $RECORD)."
    elif [[ "$AT_READY" == false ]]; then
      say "$WORKFLOW on $OS: full. No earlier pass of this code is known. A green run records one as $RECORD."
    fi
  fi
fi
if [[ "$MODE" == full && "${GITHUB_EVENT_NAME:-}:${GITHUB_REF:-}" == push:refs/heads/main ]]; then
  if RUN="$(tested_before_the_merge "$2")" && [[ -n "$RUN" ]]; then
    MODE=tested
    say "$WORKFLOW on $OS: tested. Run ${GITHUB_SERVER_URL:-https://github.com}/$GITHUB_REPOSITORY/actions/runs/$RUN did all the work of this job on exactly this tree. This run does not repeat it."
  fi
fi
if [[ "$MODE:$AT_READY" == full:true ]]; then
  if RUN="$(tested_on_this_head "$2")" && [[ -n "$RUN" ]]; then
    MODE=tested
    say "$WORKFLOW on $OS: tested. Run ${GITHUB_SERVER_URL:-https://github.com}/$GITHUB_REPOSITORY/actions/runs/$RUN did all the work of this job on this head, on exactly this tree. This run does not repeat it."
  else
    say "$WORKFLOW on $OS: full. No run of this head did all the work of this job on exactly this tree."
  fi
fi
echo "[scope] $WORKFLOW on $OS: $MODE" >&2
echo "mode=$MODE"
echo "record=$RECORD"
