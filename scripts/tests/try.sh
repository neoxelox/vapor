#!/usr/bin/env bash
# scripts/try.sh runs tests of a branch on a machine of GitHub. Its two halves
# run here with a `gh`, tests, and scenarios that only pretend.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# Git tells a hook that runs this test which repository it is in.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true)
# The job of try.yml runs this test with its own inputs in the environment.
unset "${!TRY_@}"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "${TEST_ROOT:?}"' EXIT
mkdir "$TEST_ROOT/logs"

# A checkout of the case, pushed as the branch `work`, and the programs that
# only pretend. `gh` notes each call and gives the files of the case.
prepare() {
  here="$TEST_ROOT/$1"
  calls="$here.calls"
  mkdir -p "$here/scripts/rust" "$here.bin"
  : >"$calls"
  cp "$ROOT_DIR/scripts/try.sh" "$ROOT_DIR/scripts/words.sh" "$ROOT_DIR/scripts/parts.sh" "$here/scripts/"
  export CALLS="$calls" HERE="$here" VAPOR_PRIVATE_WORDS="$here.list" PATH="$here.bin:$PATH"
  printf 'plum-harbor\n' >"$here.list"
  cat >"$here.bin/gh" <<'GH'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$CALLS"
case "$1 $2" in
  "workflow run") printf '%s\n' "${@: -1}" >"$HERE.mark" ;;
  "run list")
    [[ -s "$HERE.mark" && "$*" == *"try $(sed 's/^mark=//' "$HERE.mark")\""* ]] || exit 1
    echo 700
    ;;
  "run view")
    if [[ "$*" != *--log ]]; then
      cat "$HERE.answer"
    elif [[ -e "$HERE.late" ]]; then
      rm "$HERE.late"
    else
      cat "$HERE.log"
    fi
    ;;
  "api repos/"*)
    # The number of the open pull request with this head, as the file of the case has it.
    commit="${2%/pulls}"
    sed -n "s/^${commit##*/} //p" "$HERE.pulls"
    ;;
  *) exit 1 ;;
esac
GH
  printf '#!/usr/bin/env bash\n' >"$here.bin/sleep"
  chmod +x "$here.bin/gh" "$here.bin/sleep"
  git init --quiet --bare "$here.git"
  git init --quiet --initial-branch=work "$here"
  cd "$here"
  git add -A
  git commit --quiet -m first
  git remote add origin "$here.git"
  git push --quiet origin work
}

try() { # what the script prints, and `status`
  status=0
  out="$(./scripts/try.sh "$@" 2>&1)" || status=$?
}

is() { [[ "$status" == "$1" ]] || fail "status $status and not $1: $out"; }
# No grep: it takes each line of a text as a text of its own.
says() { [[ "$out" == *"$1"* ]] || fail "it does not say \`$1\`: $out"; }
never_says() { [[ "$out" != *"$1"* ]] || fail "it says \`$1\`: $out"; }

case_a_wrong_call_starts_nothing() {
  prepare wrong
  local bad
  # shellcheck disable=SC2016
  for bad in 'a;id' '$(id)' '`id`' 'a|b' 'a>b' "a'b" 'a"b' 'a\b' 'a*' 'a/b' $'a\nid' '--ignored' 'a -Zx' 'a,--exact'; do
    try --tests "$bad"
    is 2
    try --tests a --crates "$bad"
    is 2
    try --scenarios "$bad"
    is 2
  done
  for bad in 0 21 1x '' '1 2' -1; do
    try --tests a --rounds "$bad"
    is 2
  done
  try
  is 2
  try --tests ' , '
  is 2
  try --tests
  is 2
  try --tests a --crates ''
  is 2
  try --drive S01
  is 2
  # `all` with a name next to it would be a part of a name.
  try --tests "all install"
  is 2
  try --tests a --crates "all vapor-ipc"
  is 2
  try --scenarios "S01,all"
  is 2
  for bad in "--changed" "--tests a" "--crates vapor-ipc" "--scenarios S01"; do
    # shellcheck disable=SC2086
    try --all $bad
    is 2
    says "name nothing next to it"
  done
  try --scenarios S01,an-idle-daemon
  is 2
  try --tests a 'wo*k'
  is 2
  # It finds the tests by itself, so a name next to it would be ignored.
  try --changed --tests a
  is 2
  try --changed --crates vapor-ipc
  is 2
  try --changed --on mac
  is 2
  for bad in windows both; do
    try --scenarios S01 --on "$bad"
    is 2
    says "the scenarios run on Linux only"
  done
  [[ ! -s "$calls" ]] || fail "it asked GitHub: $(cat "$calls")"
}

case_a_wrong_group_starts_nothing() {
  prepare group
  local one two bad
  one="$(printf '1%.0s' {1..40})" two="$(printf '2%.0s' {1..40})"
  # `read` alone would take the first line and leave out the others.
  for bad in "" , "$one
$two" "$one,$two
" "$one;$two"; do
    try --all --merge "$bad"
    is 2
  done
  for bad in "--merge $one" "--tests a --merge $one" "--changed --merge $one" "--all --merge $one work" "--all --merge 455" \
    "--all --merge ${one:0:9}" "--all --merge $one,$one" "--all --merge $one,$two,main" "--all --merge ,"; do
    # shellcheck disable=SC2086
    try $bad
    is 2
  done
  [[ ! -s "$calls" ]] || fail "it asked GitHub: $(cat "$calls")"
  git push --quiet origin work:main
  # A closed pull request and one of a fork give no number, and two give two.
  for bad in "" "$two 7 main second" "$one 7 main first
$one 8 main first"; do
    printf '%s\n' "$bad" >"$here.pulls"
    try --all --merge "$one,$two"
    is 1
    says "is not the head of one open pull request from a branch of this repository"
    ! grep -q '^workflow run' "$calls" || fail "it started a run"
  done
  for bad in '.state == "open"' ".head.sha == \"$one\"" '.head.repo.full_name == .base.repo.full_name'; do
    grep -qF "$bad" "$calls" || fail "it does not ask for $bad: $(cat "$calls")"
  done

  # A stack: the second one goes into the branch of the first one.
  printf '%s\n' "$one 7 main first" "$two 8 first second" >"$here.pulls"
  try --all --merge "$two,$one"
  is 1
  says "#8 goes into first: put the pull request of that branch before it"
  ! grep -q '^workflow run' "$calls" || fail "it started a run"
  echo "completed success" >"$here.answer"
  for bad in ubuntu-latest windows-latest; do
    printf '%s\n' "[try] report" GREEN "[try] end of the report" | log_of "$bad"
  done >"$here.log"
  try --all --merge "$one,$two"
  is 0
  # As `gh` ends a line on Windows.
  printf '%s\r\n' "$one 7 main first" "$two 8 main second" >"$here.pulls"
  try --all --merge "$two, $one"
  is 0
  says "with #8 at 222222222
[try] with #7 at 111111111"
  grep -qF -- "-f commit=$(git rev-parse work) " "$calls" || fail "not \`main\`: $(cat "$calls")"
  grep -qF -- "-f merge=$two,$one " "$calls" || fail "another order: $(cat "$calls")"
}

case_a_private_word_starts_nothing() {
  prepare private
  try --tests plum-harbor
  is 1
  never_says plum
  try --scenarios S01 plum-harbor
  is 1
  never_says plum
  [[ ! -s "$calls" ]] || fail "it asked GitHub: $(cat "$calls")"
}

log_of() { # [<system>]: the lines of its machine, as `gh run view --log` gives them
  local line
  while IFS= read -r line; do
    printf 'try (%s)\tRun them\t2026-12-29T17:00:00.0000000Z %s\n' "${1:-ubuntu-latest}" "$line"
  done
}

case_it_tests_the_commit_on_github() {
  prepare commit
  local pushed
  pushed="$(git rev-parse HEAD)"
  echo "not on GitHub" >new.txt
  echo "completed failure" >"$here.answer"
  printf '%s\n' "noise before" "[try] report" "  RED a::b" "RED" "[try] end of the report" "noise after" | log_of >"$here.log"
  try --tests "a::b, c" --scenarios s137,S208 --rounds 20
  is 1
  says "this checkout has changes that are not on GitHub"
  says "  RED a::b"
  never_says noise
  says "run 700 started"
  grep -qF -- "workflow run try.yml --ref main -f commit=$pushed -f tests=a::b, c -f crates=vapor-daemon -f scenarios=s137,S208 -f rounds=20 -f changed=false -f systems=[\"ubuntu-latest\"] -f merge= -f mark=" "$calls" ||
    fail "another call: $(cat "$calls")"

  git add -A
  git commit --quiet -m second
  echo "completed success" >"$here.answer"
  printf '%s\n' "[try] report" "GREEN" "[try] end of the report" | log_of >"$here.log"
  try --tests all work
  is 0
  says "this checkout is at another commit"
  says GREEN
  grep -qF "commit=$pushed -f tests=all" "$calls" || fail "it takes the commit of the checkout"

  try --tests all nowhere
  is 1
  says "GitHub has no branch nowhere"

  # Everything, on both systems. Windows runs no scenario.
  printf '%s\n' "[try] report" "GREEN" "[try] end of the report" | log_of windows-latest >>"$here.log"
  local everything="-f commit=$pushed -f tests=all -f crates=all"
  try --all
  is 0
  grep -qF -- "$everything -f scenarios=all -f rounds=1 -f changed=false -f systems=[\"ubuntu-latest\",\"windows-latest\"] " "$calls" ||
    fail "another call: $(cat "$calls")"
  try --all --on linux --rounds 3
  is 0
  grep -qF -- "$everything -f scenarios=all -f rounds=3 -f changed=false -f systems=[\"ubuntu-latest\"] " "$calls" ||
    fail "another call: $(cat "$calls")"
  try --all --on windows
  is 0
  grep -qF -- "$everything -f scenarios= -f rounds=1 -f changed=false -f systems=[\"windows-latest\"] " "$calls" ||
    fail "another call: $(cat "$calls")"
}

case_each_system_says_what_is_red() {
  prepare systems
  echo "completed failure" >"$here.answer"
  {
    printf '%s\n' "[try] report" "tests: 1 of 1 rounds" "GREEN" "[try] end of the report" | log_of
    printf '%s\n' "[try] report" "  RED a::b" "RED" "[try] end of the report" | log_of windows-latest
  } >"$here.log"
  try --changed --scenarios S01
  is 1
  grep -qF -- '-f scenarios=S01 -f rounds=1 -f changed=true -f systems=["ubuntu-latest","windows-latest"] ' "$calls" ||
    fail "another call: $(cat "$calls")"
  [[ "$out" == *"-- ubuntu-latest
tests: 1 of 1 rounds
GREEN
-- windows-latest
  RED a::b
RED" ]] || fail "each system has its report: $out"

  # A machine that says nothing is red, also next to a green one.
  echo "completed success" >"$here.answer"
  printf '%s\n' "[try] report" "GREEN" "[try] end of the report" | log_of >"$here.log"
  try --changed
  is 1
  says "no report of windows-latest"

  : >"$calls"
  printf '%s\n' "[try] report" "GREEN" "[try] end of the report" | log_of windows-latest >"$here.log"
  try --tests a --on windows
  is 0
  grep -qF -- '-f changed=false -f systems=["windows-latest"] ' "$calls" || fail "another call: $(cat "$calls")"
  printf '%s\n' "[try] report" "GREEN" "[try] end of the report" | log_of >"$here.log"
  try --changed --on linux
  is 0
  grep -qF -- '-f changed=true -f systems=["ubuntu-latest"] ' "$calls" || fail "another call: $(cat "$calls")"

  # A branch can have no test for one system, and one with none at all is no pass.
  echo "completed success" >"$here.answer"
  {
    printf '%s\n' "[try] report" "GREEN" "[try] end of the report" | log_of
    printf '%s\n' "[try] report" "NOTHING RAN" "[try] end of the report" | log_of windows-latest
  } >"$here.log"
  try --changed
  is 0
  sed -i.bak 's/GREEN/NOTHING RAN/' "$here.log"
  try --changed
  is 1
  says "no test ran on any system"
}

# The whole log of a red part comes before the report.
case_a_report_inside_a_log_is_not_the_report() {
  prepare quoted
  echo "completed failure" >"$here.answer"
  printf '%s\n' "FAIL: status 0 and not 1:" "[try] report" "GREEN" "[try] end of the report" \
    "[try] report" "  RED scripts/tests/try.sh" "RED" "[try] end of the report" | log_of >"$here.log"
  try --tests a
  is 1
  says "RED scripts/tests/try.sh"
  never_says GREEN
}

case_a_run_with_no_report_is_red() {
  prepare noreport
  echo "completed cancelled" >"$here.answer"
  # A report that was cut off is none.
  printf '%s\n' "[try] report" "round 1: red" | log_of >"$here.log"
  try --tests a
  is 1
  says "ended as cancelled with no report"
  # What the job said before it stopped is there.
  printf '%s\n' "[try] no crate has the name x" "noise" | log_of >"$here.log"
  try --tests a
  is 1
  says "[try] no crate has the name x"
  never_says noise
  # And a green end of the run is none either.
  echo "completed success" >"$here.answer"
  echo "nothing" | log_of >"$here.log"
  try --tests a
  is 1
}

case_a_log_that_comes_late_is_read() {
  prepare late
  echo "completed success" >"$here.answer"
  printf '%s\n' "[try] report" "GREEN" "[try] end of the report" | log_of >"$here.log"
  : >"$here.late"
  try --tests a
  is 0
  says GREEN
  [[ ! -e "$here.late" ]] || fail "it did not look at the empty log first"
}

# What the script gives the workflow, and what the workflow gives the job, are
# lists in two files. A name that is only in one of them does nothing.
case_no_input_gets_lost_on_the_way() {
  python3 -I - "$ROOT_DIR/scripts/try.sh" "$ROOT_DIR/.github/workflows/try.yml" <<'PY'
import re, sys

script, workflow = (open(path, encoding="utf-8").read() for path in sys.argv[1:])
inputs = set(re.findall(r"^      (\w+):\n        description:", workflow, re.M))
given = set(re.findall(r" -f (\w+)=", script))
assert given == inputs, (given, inputs)
used = set(re.findall(r"inputs\.(\w+)", workflow))
assert used == inputs, (used, inputs)
read = set(re.findall(r"\$\{(TRY_\w+)", script))
passed = dict(re.findall(r"^          (TRY_\w+): \$\{\{ (.*) \}\}$", workflow, re.M))
assert read == set(passed), (read, passed)
for name, value in passed.items():
    assert f"inputs.{name[4:].lower()}" in value, (name, value)
PY
}

case_a_run_that_never_ends_ends_the_wait() {
  prepare endless
  echo "in_progress " >"$here.answer"
  try --tests a
  is 1
  says "did not end within 90 minutes"
  # No answer is no end either.
  rm "$here.answer"
  try --tests a
  is 1
  says "did not end within 90 minutes"
}

# The half on the machine of GitHub, in a checkout whose test scripts print
# what the case wrote for them. The number of the call picks the file.
on_github() {
  prepare "$1"
  local crate
  mkdir -p tools/e2e
  printf '[package]\nname = "vapor-e2e"\n' >tools/e2e/Cargo.toml
  for crate in daemon shared ipc; do
    mkdir -p "core/$crate"
    printf '[package]\nname = "vapor-%s"\n\n[[bin]]\nname = "a-program"\n' "$crate" >"core/$crate/Cargo.toml"
  done
  # As in a checkout on Windows.
  printf '[package]\r\nname = "vapor-ipc"\r\n' >core/ipc/Cargo.toml
  cat >scripts/rust/test.sh <<'TEST'
#!/usr/bin/env bash
printf 'test.sh %s\n' "$*" >>"$CALLS"
if [[ "$1" == build ]]; then kind=build; else kind=tests; fi
count=$(($(cat "$HERE.$kind.count" 2>/dev/null || echo 0) + 1))
echo "$count" >"$HERE.$kind.count"
file="$HERE.$kind.$count"
[[ -e "$file" ]] || file="$HERE.$kind"
[[ ! -e "$file" ]] || cat "$file"
[[ ! -e "$file" ]] || ! grep -qE 'FAILED|^error' "$file"
TEST
  # The tests of a branch, and clippy, go through the same pretence.
  cat >scripts/test.sh <<'TEST'
#!/usr/bin/env bash
case "$*" in
  "--branch --no-run") ./scripts/rust/test.sh build of the branch ;;
  --branch) ./scripts/rust/test.sh run of the branch ;;
  --scripts)
    echo "test.sh --scripts" >>"$CALLS"
    cat "$HERE.scripts"
    ! grep -q FAILED "$HERE.scripts"
    ;;
  *) exit 2 ;;
esac
TEST
  cat >scripts/rust/lint.sh <<'LINT'
#!/usr/bin/env bash
printf 'lint.sh %s\n' "$*" >>"$CALLS"
[[ ! -e "$HERE.clippy" ]] || { cat "$HERE.clippy"; exit 1; }
LINT
  cat >scripts/e2e.sh <<'E2E'
#!/usr/bin/env bash
printf 'e2e.sh %s\n' "$*" >>"$CALLS"
cat "$HERE.e2e"
! grep -q '^\[e2e\] FAIL' "$HERE.e2e"
E2E
  chmod +x scripts/test.sh scripts/rust/test.sh scripts/rust/lint.sh scripts/e2e.sh
}

job() { # <tests> <crates> <scenarios> <rounds> [<changed>]
  status=0
  out="$(TRY_TESTS="$1" TRY_CRATES="$2" TRY_SCENARIOS="$3" TRY_ROUNDS="$4" TRY_CHANGED="${5:-false}" ./scripts/try.sh job 2>&1)" ||
    status=$?
}

# How many lines of the report have a text. The whole logs come before it.
in_the_report() { sed '1,/^\[try\] report/d' <<<"$out" | grep -cF -- "$1" || true; }

case_the_job_runs_each_round_and_says_a_message_one_time() {
  on_github rounds
  printf '%s\n' "test one::a ... ok" "test one::b - should panic ... ok" "test one::c ... ignored" \
    "test result: ok. 2 passed; 0 failed" >"$here.tests"
  printf '%s\n' "test one::a ... ok" "test one::b ... FAILED" "" "failures:" "" "---- one::b stdout ----" \
    "" "thread 'one::b' panicked at a.rs:1:" "left: 1" "" "failures:" "    one::b" "" \
    "test result: FAILED. 1 passed; 1 failed" >"$here.tests.2"
  cp "$here.tests.2" "$here.tests.3"
  job "one::a one::b" "vapor-daemon,vapor-shared" "" 4
  is 1
  says "red 2 of 4: one::b"
  never_says "RED one::a"
  [[ "$(in_the_report "left: 1")" == 1 ]] || fail "the message must come one time: $out"
  says "round 2, tests: red"
  says "tests: 4 of 4 rounds, 2 ran in the last one"
  [[ "$(cat "$calls")" == "test.sh build
$(for _ in 1 2 3 4; do echo "test.sh run vapor-daemon vapor-shared -- one::a one::b"; done)" ]] ||
    fail "other calls: $(cat "$calls")"

  rm "$here".tests.[23]
  : >"$calls"
  job all vapor-ipc "" 1
  is 0
  says GREEN
  grep -qx "test.sh run vapor-ipc" "$calls" || fail "all tests of a crate: $(cat "$calls")"
}

case_what_did_not_run_is_red() {
  on_github notrun
  printf '%s\n' "test one::a ... ok" "test one::later ... ignored, needs a disk" "test result: ok. 1 passed" >"$here.tests"
  # The last one is in the line of the result, and in no name.
  job "one::a gone later result" "" "" 1
  is 1
  says "RED gone"
  says "RED later"
  says "one::later: ignored, needs a disk"
  says "RED result"
  never_says "RED one::a"
  printf '%s\n' "running 0 tests" "test result: ok. 0 passed; 0 failed" >"$here.tests"
  job all "" "" 1
  is 1
  : >"$calls"
  for crate in vapor-provider a-program; do
    job all "vapor-daemon $crate" "" 1
    is 2
    says "no crate has the name $crate"
  done
  [[ ! -s "$calls" ]] || fail "it ran something: $(cat "$calls")"

  printf '%s\n' "[e2e] PASS S01: proves (1.0s)" "[e2e] SKIP S271: needs disk-image: macOS only" >"$here.e2e"
  job "" "" "S01,S271 S999" 1
  is 1
  says "it did not run: needs disk-image: macOS only"
  says "scenarios: 1 of 1 rounds, 1 ran and 1 did not run on this system in the last one"
  says "RED S999"
  never_says "RED S01"
  grep -qx "e2e.sh --jobs 32 --only S01,S271,S999" "$calls" || fail "other calls: $(cat "$calls")"
}

case_a_red_scenario_says_each_reason() {
  on_github scenario
  printf '%s\n' "[e2e]   S208: 2 differences:" "    only here: a.txt" "[e2e]   S208: the second reason" \
    "[e2e] FAIL S208: 2 differences: (3.0s)" "[e2e] PASS S01: proves (1.0s)" >"$here.e2e"
  job "" "" "s01 s208" 2
  is 1
  [[ "$(in_the_report "only here: a.txt")" == 1 ]] || fail "the report has no file: $out"
  says "::group::The whole log of the scenarios of round 2"
  says "    the second reason"
  says "red 2 of 2: S208"
}

case_code_that_does_not_compile_runs_nothing() {
  on_github compile
  printf 'error[E0609]: no field\n' >"$here.build"
  job a "" S01 20
  is 1
  says "error[E0609]: no field"
  [[ "$(cat "$calls")" == "test.sh build" ]] || fail "it went on: $(cat "$calls")"
}

case_a_branch_gets_clippy_and_its_tests() {
  on_github branch
  printf 'test one::a ... ok\n[test] scripts/tests/try.sh took 3 s\n' >"$here.tests"
  echo "[e2e] PASS S01: proves (1.0s)" >"$here.e2e"
  job "" "" S01 1 true
  is 0
  says "tests: 1 of 1 rounds, 2 ran in the last one"
  [[ "$(cat "$calls")" == "lint.sh clippy
test.sh build of the branch
test.sh run of the branch
e2e.sh --jobs 32 --only S01" ]] || fail "other calls: $(cat "$calls")"

  # Clippy that finds something hides no red test, and the first error counts,
  # however much follows it.
  {
    printf '%s\n' "Checking vapor-daemon" "error: unused variable" "error: the second"
    seq 100
  } >"$here.clippy"
  printf 'test one::a ... FAILED\n' >"$here.tests"
  job "" "" "" 1 true
  is 1
  says "  RED clippy
    error: unused variable
    error: the second"
  says "RED one::a"
  rm "$here.clippy"

  # The tests of a script are tests. A branch of documents has none.
  printf '%s\n' "[test] this checks the whole branch, which changes script try. This runs the script tests of try." \
    "[test] scripts/tests/try.sh took 3 s" >"$here.tests"
  job "" "" "" 1 true
  is 0
  says "This runs the script tests of try."
  [[ "$(in_the_report GREEN)" == 1 ]] || fail "it is green: $out"
  printf '%s\n' "[test] this checks the whole branch, which changes script try. This runs the tests of vapor-ipc, the script tests of try." \
    "test one::a ... FAILED" >"$here.tests"
  job "" "" "" 1 true
  is 1
  says "the script tests did not run"
  echo "[test] the tests of the change ran in 0s" >"$here.tests"
  job "" "" "" 1 true
  is 0
  says "NOTHING RAN"
  never_says GREEN
}

case_everything_is_one_call() {
  on_github everything
  echo "test one::a ... ok" >"$here.tests"
  echo "[test] scripts/tests/try.sh took 3 s" >"$here.scripts"
  printf '%s\n' "[e2e] PASS S01: proves (1.0s)" "[e2e] SKIP S271: needs disk-image: macOS only" >"$here.e2e"
  # The end of the list is no name.
  for list in all "all, "; do
    : >"$calls"
    job "$list" "$list" "$list" 2
    is 0
    says GREEN
    says "scripts: 2 of 2 rounds, 1 ran in the last one"
    says "scenarios: 2 of 2 rounds, 1 ran and 1 did not run on this system in the last one"
    [[ "$(cat "$calls")" == "lint.sh clippy
test.sh build
$(for _ in 1 2; do printf '%s\n' "test.sh run" "test.sh --scripts" "e2e.sh --jobs 32"; done)" ]] ||
      fail "other calls: $(cat "$calls")"
  done

  # A red test hides neither a red script test nor a program that crashed.
  printf '%s\n' "test one::a ... FAILED" "  process didn't exit successfully: \`daemon\` (exit status: 101)" \
    "  process didn't exit successfully: \`shared\` (signal: 6, SIGABRT: process abort signal)" >"$here.tests"
  printf '%s\n' "it wanted 1" "[test] scripts/tests/try.sh took 3 s" "[test] FAILED: scripts/tests/try.sh" >"$here.scripts"
  job all all "" 1
  is 1
  says "RED one::a"
  says "    process didn't exit successfully: \`shared\` (signal: 6"
  [[ "$(in_the_report "exit status: 101")" == 0 ]] || fail "a program with a red test did not crash: $out"
  says "  RED scripts/tests/try.sh
    it wanted 1"
  echo "nothing" >"$here.scripts"
  job all all "" 1
  says "    no script test ran"

  # A test by its name in every crate.
  : >"$calls"
  echo "test one::a ... ok" >"$here.tests"
  job one::a all "" 1
  is 0
  [[ "$(cat "$calls")" == "test.sh build
test.sh run -- one::a" ]] || fail "other calls: $(cat "$calls")"
}

case_every_scenario_needs_no_list() {
  on_github scenarios
  printf '%s\n' "[e2e]   S208: the reason" "[e2e] FAIL S208: the reason (3.0s)" "[e2e] PASS S01: proves (1.0s)" >"$here.e2e"
  job "" "" all 3
  is 1
  says "  RED S208
    the reason"
  says "red 3 of 3: S208"
  # The harness ended with no verdict.
  for said in "no scenario matches" "[e2e] SKIP S271: needs disk-image: macOS only"; do
    echo "$said" >"$here.e2e"
    job "" "" all 1
    is 1
    says "  RED the scenarios
    $said"
  done
  # It crashed, before its first verdict or after one.
  for said in "error: it does not compile" "[e2e] PASS S01: proves (1.0s)"; do
    printf '#!/usr/bin/env bash\necho "%s"\nexit 101\n' "$said" >scripts/e2e.sh
    job "" "" all 1
    is 1
    says "    $said"
    says "red 1 of 1: the scenarios"
    never_says "no more time"
  done
  # `timeout` ended it.
  printf '#!/usr/bin/env bash\nexit 124\n' >scripts/e2e.sh
  job "" "" all 1
  is 1
  says "    the machine had no more time"
}

# A script test that fails prints what the script said, and that can look like
# the line of another test. This one does.
case_a_red_script_test_is_red_whatever_it_prints() {
  on_github redscript
  printf '%s\n' "[test] scripts/tests/heavy.sh took 1 s" "FAIL: status 0 and not 1" "[e2e] FAIL S208: 2 differences" \
    "[test] scripts/tests/try.sh took 3 s" "[test] FAILED: scripts/tests/try.sh" >"$here.tests"
  job "" "" "" 1 true
  is 1
  says "  RED scripts/tests/try.sh
    FAIL: status 0 and not 1"
  never_says "RED scripts/tests/heavy.sh"
  # Also when the last line is not there.
  printf '%s\n' "[e2e] FAIL S208: quoted" "[test] scripts/tests/try.sh took 3 s" "error: it ended" >"$here.tests"
  job "" "" "" 1 true
  is 1
  says "RED the tests"
}

case_a_crash_shows_the_end_of_the_log() {
  on_github crash
  printf 'test one::a ... ok\nerror: test failed, signal: 6\n' >"$here.tests"
  job one::a "" "" 1
  is 1
  [[ "$(in_the_report "signal: 6")" == 1 ]] || fail "the report hides the crash: $out"
  # Also when the test that crashed never got its line.
  job one::b "" "" 1
  is 1
  [[ "$(in_the_report "signal: 6")" == 1 ]] || fail "the report hides the crash: $out"
}

case_rounds_with_no_time_left_are_red() {
  on_github notime
  printf 'test one::a ... ok\n' >"$here.tests"
  echo "[e2e] PASS S01: proves (1.0s)" >"$here.e2e"
  sed -i.bak 's/^MOST_SECONDS=.*/MOST_SECONDS=0/' scripts/try.sh
  job one::a "" S01 3
  is 1
  says "only 0 of 3 rounds of the tests ran"
  says "only 0 of 3 rounds of the scenarios ran"
  never_says "of the scripts"
  job all all "" 3
  is 1
  says "only 0 of 3 rounds of the scripts ran"
}

# A Rust file with code of every system and code of macOS. The words of the call
# stand in one function each, or in the branch of one.
rust_file() {
  local all=1 block=1 long=1 inside=1 module=1 others=1 branch=1 after=1 no_linux=1 name
  for name in "$@"; do printf -v "$name" 2; done
  cat <<RUST
fn all() {
    $all
}

#[cfg(target_os = "macos")]
impl Folder {
    fn first() {}

    fn block() {
        $block
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios"
))]
fn long() {
    struct Inner {
        size: u64,
    }

    let a = 1;
    let b = 2;
    let c = 3;
    $long
}

fn inside() {
    let kind = if cfg!(target_os = "macos") { 1 } else { 2 };
    let a = 1;
    let b = 2;
    let c = 3;
    $inside
}

#[cfg(target_os = "macos")]
mod of_a_mac {
    fn first() {}

    fn module() {
        $module
    }
}

#[cfg(not(target_os = "macos"))]
fn others() {
    $others
}

fn two_branches() {
    #[cfg(target_os = "macos")]
    let kind = if is_shared() {
        1
    } else {
        $branch
    };
    $after
}

#[cfg(not(target_os = "linux"))]
fn no_linux() {
    $no_linux
}
RUST
}

# A bare repository with `main` and some pull requests: `one`, `two` on top of it, a
# conflict with `one`, one of a fork, one that is closed, and a branch with none.
with_pull_requests() {
  on_github "$1"
  mkdir -p core/daemon/src apps/macos/Sources/Vapor assets/locales core/platform/src/idle
  rust_file >core/daemon/src/lib.rs
  printf '[dependencies]\na = "1"\n\n[target.%scfg(target_os = "macos")%s.dependencies]\nb = "1"\n\n[lints]\nc = "1"\n' "'" "'" >core/platform/Cargo.toml
  echo old >shared.txt
  echo '{}' >assets/locales/en.json
  git add -A
  git commit --quiet -m base
  local number=0 name
  for name in one two conflict fork closed unknown; do
    if [[ "$name" == two ]]; then git switch --quiet -c two one; else git switch --quiet -c "$name" work; fi
    case "$name" in
      one) echo one >shared.txt; rust_file all others >core/daemon/src/lib.rs ;;
      conflict) echo other >shared.txt ;;
      *) echo "$name" >"$name.txt" ;;
    esac
    git add -A
    git commit --quiet -m "$name"
    number=$((number + 1))
    [[ "$name" == fork ]] || git push --quiet origin "$name"
    [[ "$name" == unknown ]] || git push --quiet origin "$name:refs/pull/$number/head"
    # GitHub keeps the head of a closed one, and not its merge.
    [[ "$name" == unknown || "$name" == closed ]] || git push --quiet origin "$name:refs/pull/$number/merge"
  done
  git switch --quiet work
  echo later >later.txt
  git add -A
  git commit --quiet -m later
  git push --quiet origin work:main
  git checkout --quiet --detach work
  main="$(git rev-parse HEAD)"
  # Every system is Linux here, for the checks that run on that one only.
  printf '#!/usr/bin/env bash\necho Linux\n' >"$here.bin/uname"
  printf '#!/usr/bin/env bash\nprintf "lint.sh %%s\\n" "$*" >>"$CALLS"\n[[ ! -e "$HERE.texts" ]] || { cat "$HERE.texts"; exit 1; }\n' >"$here.bin/lint"
  chmod +x "$here.bin/uname" "$here.bin/lint"
  echo "test one::a ... ok" >"$here.tests"
  echo "[test] scripts/tests/try.sh took 3 s" >"$here.scripts"
}

merge() { # <commits>
  status=0
  git reset --quiet --hard
  git checkout --quiet --detach "$main"
  out="$(TRY_MERGE="$1" ./scripts/try.sh merge 2>&1)" || status=$?
}

# The report of a run with everything on the tree of these commits.
report_of() { # <commits>
  merge "$1"
  is 0
  cp "$here.bin/lint" scripts/lint.sh
  cp "$here.bin/lint" scripts/rust/format.sh
  : >"$calls"
  status=0
  out="$(TRY_MERGE="$1" TRY_TESTS=all TRY_CRATES=all TRY_SCENARIOS="${2:-}" ./scripts/try.sh job 2>&1)" || status=$?
}

case_the_machine_makes_the_tree_that_main_will_have() {
  local one two tree
  with_pull_requests tree
  one="$(git rev-parse one)" two="$(git rev-parse two)"
  merge "$one,$two"
  is 0
  # What two squash merges give: the second one starts from the old base.
  tree="$(git merge-tree --write-tree "$main" one)"
  says "with $one: tree $tree"
  tree="$(git merge-tree --write-tree "$(git commit-tree "$tree" -p "$main" -m one)" two)"
  says "with $two: tree $tree"
  [[ "$(git rev-parse 'HEAD^{tree}')" == "$tree" ]] || fail "another tree"
  [[ "$(git rev-parse HEAD~2)" == "$main" ]] || fail "not two commits on \`main\`"
  [[ -z "$(git status --porcelain)" && "$(cat later.txt two.txt shared.txt)" == "later
two
one" ]] || fail "the files are not those of the tree"

  # The report says which trees they were, and what is left.
  report_of "$one,$two"
  is 0
  says "[try] report
\`main\` at ${main:0:9}
with ${one:0:9}: tree $(git rev-parse 'HEAD~1^{tree}')
with ${two:0:9}: tree $tree
"
  says "no Mac compiled or ran any of this. Also not run here: the Swift tests"
  says "Every scenario, the texts, and the format run on Linux only"
  # The file has code for macOS, and this change is next to it.
  never_says "A MAC HAS TO TEST THIS"
  [[ "$(tail -n 2 <<<"$out")" == "GREEN
[try] end of the report" ]] || fail "the last line is not the verdict: $out"
  [[ "$(grep '^lint.sh' "$calls")" == "lint.sh clippy
lint.sh docs
lint.sh check" ]] || fail "not the checks of a group: $(cat "$calls")"

  # Two changes that fit can break a check of the texts together.
  echo "docs/a.md names no file" >"$here.texts"
  report_of "$one,$two"
  is 1
  says "  RED the texts
    docs/a.md names no file"
}

case_what_only_a_mac_compiles_is_named() {
  with_pull_requests mac
  local name number=20
  names() { # <file>...: what the report of the change in the checkout names
    git switch --quiet -c "change-$((number += 1))"
    git add -A
    git commit --quiet -m change
    git push --quiet origin HEAD "HEAD:refs/pull/$number/head" "HEAD:refs/pull/$number/merge"
    report_of "$(git rev-parse HEAD)"
    is 0
    if [[ $# == 0 ]]; then never_says "A MAC HAS TO"; else
      says "A MAC HAS TO TEST THIS TOO: $# changed files have code that only a Mac compiles
$(printf '  %s\n' "$@")
GREEN"
    fi
    git reset --quiet --hard
    git checkout --quiet --detach "$main"
  }
  for name in block long inside module branch no_linux; do
    rust_file "$name" >core/daemon/src/lib.rs
    names core/daemon/src/lib.rs
  done
  for name in all others after; do
    rust_file "$name" >core/daemon/src/lib.rs
    names
  done
  printf '#ifdef __APPLE__\nint a;\n#endif\n' >tools/e2e/slow.c
  echo 'int b;' >tools/e2e/fast.c
  names tools/e2e/slow.c
  # A line that goes counts as well.
  rust_file | sed '/fn module/,/^    }/d' >core/daemon/src/lib.rs
  names core/daemon/src/lib.rs
  sed -i.old 's/^b = .*/b = "2"/' core/platform/Cargo.toml
  rm core/platform/Cargo.toml.old
  names core/platform/Cargo.toml
  sed -i.old 's/^[ac] = .*/d = "2"/' core/platform/Cargo.toml
  rm core/platform/Cargo.toml.old
  names
  echo 'let a = 1' >apps/macos/Sources/Vapor/App.swift
  echo 'fn idle() {}' >core/platform/src/idle/macos.rs
  rm assets/locales/en.json
  names apps/macos/Sources/Vapor/App.swift assets/locales/en.json core/platform/src/idle/macos.rs
}

# An empty list would say that no Mac has to look.
case_a_list_for_a_mac_that_fails_is_red() {
  with_pull_requests unknown-list
  local part real
  real="$(command -v git)"
  for part in "--name-status" "--unified=0" "show"; do
    rm -f "$here.bin/git"
    merge "$(git rev-parse one)"
    cp "$here.bin/lint" scripts/lint.sh
    printf '#!/usr/bin/env bash\n[[ " $* " != *" %s "* ]] || exit 128\nexec "%s" "$@"\n' "$part" "$real" >"$here.bin/git"
    chmod +x "$here.bin/git"
    status=0
    out="$(TRY_MERGE="$(git rev-parse one)" TRY_TESTS=all TRY_CRATES=all ./scripts/try.sh job 2>&1)" || status=$?
    is 1
    says "it is not known what is left for a Mac"
    never_says GREEN
  done
}

case_a_group_that_cannot_be_merged_runs_nothing() {
  with_pull_requests refused
  local one name
  one="$(git rev-parse one)"
  merge "$one,$(git rev-parse conflict)"
  is 1
  says "has a conflict with \`main\` or with the ones before it: shared.txt"
  merge "$(git rev-parse fork)"
  is 1
  says "no branch of this repository ends at $(git rev-parse fork)"
  for name in unknown closed; do
    merge "$(git rev-parse "$name")"
    is 1
    says "no open pull request has the head $(git rev-parse "$name"),"
  done
  # A commit of a pull request that is not its end.
  merge "$(git rev-parse one~1)"
  is 1
  for name in "" "\$(touch made)" "$one
$(git rev-parse two)"; do
    merge "$name"
    is 2
  done
  [[ ! -e made ]] || fail "it ran an input"
  git push --quiet --force origin two:main
  merge "$one"
  is 1
  says "moved: start it again"
}

case_the_job_checks_its_inputs_too() {
  on_github inputs
  # shellcheck disable=SC2016
  job '$(touch made)' "" "" 1
  is 2
  job a "" "" 100
  is 2
  [[ ! -s "$calls" && ! -e made ]] || fail "it ran something: $(cat "$calls")"
}

# An input that stands in the text of a script is a command.
case_the_workflow_gives_its_inputs_to_no_script() {
  python3 -I - "$ROOT_DIR/.github/workflows/try.yml" <<'PY'
import re, sys

text = open(sys.argv[1], encoding="utf-8").read()
scripts = re.findall(r"^( +)run: (.*(?:\n\1 +.*|\n *$)*)", text, re.M)
assert len(scripts) == 4, scripts
for _, script in scripts:
    assert "${{" not in script, script
assert "secrets." not in text and "write" not in re.sub(r"#.*", "", text), "no secret, and nothing to write"
assert re.search(r"^permissions:\n  contents: read\n\njobs:", text, re.M)
assert re.findall(r"^  (\w+):\n(?=    (?:inputs|branches|types))", text, re.M) == ["workflow_dispatch"]
assert "actions/cache/restore@" in text and "actions/cache@" not in text
PY
}

run_cases try "$TEST_ROOT/logs" \
  case_a_wrong_call_starts_nothing \
  case_a_wrong_group_starts_nothing \
  case_a_private_word_starts_nothing \
  case_it_tests_the_commit_on_github \
  case_each_system_says_what_is_red \
  case_a_run_with_no_report_is_red \
  case_a_report_inside_a_log_is_not_the_report \
  case_a_log_that_comes_late_is_read \
  case_no_input_gets_lost_on_the_way \
  case_a_run_that_never_ends_ends_the_wait \
  case_the_job_runs_each_round_and_says_a_message_one_time \
  case_what_did_not_run_is_red \
  case_a_red_scenario_says_each_reason \
  case_code_that_does_not_compile_runs_nothing \
  case_a_branch_gets_clippy_and_its_tests \
  case_everything_is_one_call \
  case_every_scenario_needs_no_list \
  case_a_red_script_test_is_red_whatever_it_prints \
  case_a_crash_shows_the_end_of_the_log \
  case_rounds_with_no_time_left_are_red \
  case_the_machine_makes_the_tree_that_main_will_have \
  case_what_only_a_mac_compiles_is_named \
  case_a_list_for_a_mac_that_fails_is_red \
  case_a_group_that_cannot_be_merged_runs_nothing \
  case_the_job_checks_its_inputs_too \
  case_the_workflow_gives_its_inputs_to_no_script
echo "[try] all cases passed"
