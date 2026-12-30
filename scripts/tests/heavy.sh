#!/usr/bin/env bash
# The rule for heavy jobs (scripts/heavy.sh): the locks, the lanes, and
# the scripts that take them. A case that depends on the number of lanes
# sets it, so the cases hold for one lane, for two, and for three. Nothing
# here builds or runs anything heavy. A job is a small script that says in
# a log when it starts and ends, and that ends when the case makes a file.
# The memory of the machine is a figure of the case.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# Git tells a hook that runs this test which repository it is
# in. With those variables the git commands of the case of the hook would
# act on that repository. The names are the ones of version.sh.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true) \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_COMMON_DIR GIT_NAMESPACE GIT_PREFIX GIT_CONFIG_PARAMETERS \
  GIT_CONFIG_COUNT
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT

# Runs a command each moment until it succeeds.
until_ok() {
  local tries
  for ((tries = 0; tries < 1200; tries++)); do
    if "$@" 2>/dev/null; then return 0; fi
    sleep 0.05
  done
  fail "not after 60 s: $*"
}

has() { grep -qF -- "$2" "$1"; }

# A directory for the case, with its own locks, and the two scripts that
# the jobs are made of. Sets `here`.
prepare() {
  here="$TEST_ROOT/$1"
  mkdir -p "$here/scripts" "$here/locks"
  : >"$here/log"
  sed -e "s|/usr/bin/vm_stat|$here/vm_stat|" -e "s|/proc/meminfo|$here/meminfo|" \
    "$ROOT_DIR/scripts/heavy.sh" >"$here/scripts/heavy.sh"
  memory_is 64

  # job.sh <lanes> <command>...: a script that is a job, as lint.sh is.
  cat >"$here/scripts/job.sh" <<'JOB'
#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/heavy.sh"
source "$(dirname "${BASH_SOURCE[0]}")/of-the-test.sh"
vapor_heavy_script "$1" "${BASH_SOURCE[0]}" "$@"
shift
exec "$@"
JOB

  # step.sh <lanes> <command>...: a script with one command that is a job.
  cat >"$here/scripts/step.sh" <<'STEP'
#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/heavy.sh"
source "$(dirname "${BASH_SOURCE[0]}")/of-the-test.sh"
vapor_heavy "$@"
STEP

  # last.sh <lanes> <command>...: a script that ends with a job.
  cat >"$here/scripts/last.sh" <<'LAST'
#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/heavy.sh"
source "$(dirname "${BASH_SOURCE[0]}")/of-the-test.sh"
vapor_heavy_exec "$@"
LAST

  # The locks of the case, and the number of lanes when the case sets it.
  cat >"$here/scripts/of-the-test.sh" <<OF
vapor_heavy_directory() { echo "$here/locks"; }
[[ -z "\${LANES_OF_THE_CASE:-}" ]] || VAPOR_HEAVY_LANES="\$LANES_OF_THE_CASE"
[[ -z "\${CHECKOUT_OF_THE_CASE:-}" ]] || VAPOR_HEAVY_CHECKOUT="\$CHECKOUT_OF_THE_CASE"
OF

  # work.sh <name>: runs until the case makes the file <name>.go.
  cat >"$here/work.sh" <<WORK
#!/usr/bin/env bash
echo "\$1 starts" >>"$here/log"
for ((tries = 0; tries < 1200; tries++)); do
  [[ ! -e "$here/\$1.go" ]] || break
  sleep 0.05
done
echo "\$1 ends" >>"$here/log"
echo "output of \$1"
WORK
  chmod +x "$here/work.sh" "$here"/scripts/*.sh
}

# The memory that the machine of the case can give, in GB, as macOS and as
# Linux say it. On macOS that is the sum of three figures. With no number
# the machine does not say it.
memory_is() {
  local quarter=$((${1:-0} * 1024 * 1024 / 16 / 4))
  if [[ $# -eq 0 ]]; then
    printf '#!/bin/sh\nexit 1\n' >"$here/vm_stat.new"
    echo "MemTotal: 1 kB" >"$here/meminfo.new"
  else
    printf '#!/bin/sh\nprintf "%%s\\n" "Mach Virtual Memory Statistics: (page size of 16384 bytes)" \\\n' >"$here/vm_stat.new"
    printf '  "Pages free:    %s." "Pages active:    9999999." \\\n' "$quarter" >>"$here/vm_stat.new"
    printf '  "Pages inactive:    %s." "Pages speculative:    %s."\n' "$((quarter * 2))" "$quarter" >>"$here/vm_stat.new"
    printf 'MemTotal: 99999999 kB\nMemFree: 1 kB\nMemAvailable:   %s kB\n' "$(($1 * 1024 * 1024))" >"$here/meminfo.new"
  fi
  chmod +x "$here/vm_stat.new"
  # A job reads them at any moment.
  mv "$here/vm_stat.new" "$here/vm_stat"
  mv "$here/meminfo.new" "$here/meminfo"
}

# start <name> <lanes> [<command>...]: a job in the background, its
# streams in <name>.out and <name>.err. Sets `started`.
start() {
  local name="$1" lanes="$2"
  shift 2
  [[ $# -gt 0 ]] || set -- "$here/work.sh" "$name"
  "$BASH" "$here/scripts/job.sh" "$lanes" "$@" >"$here/$name.out" 2>"$here/$name.err" &
  started=$!
}

runs() { until_ok has "$here/log" "$1 starts"; }
waits() { until_ok has "$here/$1.err" "[heavy] waits for ${2:-}"; }
let_go() { : >"$here/$1.go"; }
log_is() { [[ "$(tr '\n' ',' <"$here/log")" == "$1" ]] || fail "the log is: $(tr '\n' ',' <"$here/log")"; }

# Two jobs of any kind, in one lane.
case_two_jobs_run_one_after_the_other() {
  local first second
  prepare one-after-the-other
  export LANES_OF_THE_CASE=1
  start first build; first=$started
  runs first
  start second guest; second=$started
  waits second "job.sh in one-after-the-other (pid $first): one heavy job at a time"
  log_is "first starts,"
  let_go first
  wait "$first"
  let_go second
  wait "$second"
  log_is "first starts,first ends,second starts,second ends,"
  # What the rule says is not in the output of the job.
  [[ "$(cat "$here/second.out")" == "output of second" ]] || fail "output: $(cat "$here/second.out")"
  grep -qE '^\[heavy\] starts after [0-9]+ s$' "$here/second.err" || fail "no line at the start: $(cat "$here/second.err")"
  # A job that did not wait says nothing.
  [[ ! -s "$here/first.err" ]] || fail "the first job said: $(cat "$here/first.err")"
}

# A script that a job starts, also through other programs, is in the job.
case_a_nested_call_does_not_wait() {
  local lanes outer inner
  prepare nested
  for lanes in 1 2 3; do
    for outer in "guest build" build; do
      export LANES_OF_THE_CASE=$lanes
      inner="$("$BASH" "$here/scripts/job.sh" "$outer" python3 -I -c '
import subprocess, sys
sys.exit(subprocess.run(["/bin/sh", "-c", "\"$0\" \"$@\"; exit $?"] + sys.argv[1:]).returncode)
' "$BASH" "$here/scripts/step.sh" build "$BASH" "$here/scripts/job.sh" build \
        "$BASH" "$here/scripts/last.sh" build echo inside 2>&1)" ||
        fail "status $? with $lanes lanes in '$outer': $inner"
      [[ "$inner" == inside ]] || fail "with $lanes lanes in '$outer': $inner"
    done
  done
}

# The system frees the lock of a process that was killed, also while what
# that process started still runs.
case_a_killed_holder_frees_the_lock() {
  local first second
  prepare killed
  start first guest; first=$started
  runs first
  start second guest; second=$started
  waits second
  kill -KILL "$first"
  runs second
  log_is "first starts,second starts,"
  let_go second
  wait "$second"
  let_go first
}

case_what_a_job_leaves_behind_keeps_no_lock() {
  local next
  prepare left-behind
  "$BASH" "$here/scripts/job.sh" build /bin/sh -c "'$here/work.sh' daemon >/dev/null 2>&1 &"
  "$BASH" "$here/scripts/step.sh" build /bin/sh -c "'$here/work.sh' server >/dev/null 2>&1 &"
  "$BASH" "$here/scripts/step.sh" "guest build" /bin/sh -c "'$here/work.sh' sandbox >/dev/null 2>&1 &"
  runs daemon
  runs server
  runs sandbox
  let_go next
  start next "guest build"; next=$started
  wait "$next"
  [[ ! -s "$here/next.err" ]] || fail "the next job said: $(cat "$here/next.err")"
  ! has "$here/log" "daemon ends" || fail "the process that was left behind ended"
  let_go daemon
  let_go server
  let_go sandbox
}

# A script goes on after its heavy step, and has no lock then.
case_a_script_after_its_step_has_no_lock() {
  local script next
  prepare after-the-step
  cat >"$here/scripts/after.sh" <<AFTER
source "$here/scripts/heavy.sh"
source "$here/scripts/of-the-test.sh"
vapor_heavy "guest build" true
exec "$here/work.sh" rest
AFTER
  "$BASH" "$here/scripts/after.sh" >/dev/null &
  script=$!
  runs rest
  let_go next
  start next "guest build"; next=$started
  wait "$next"
  [[ ! -s "$here/next.err" ]] || fail "the next job said: $(cat "$here/next.err")"
  let_go rest
  wait "$script"
}

case_the_status_of_the_job_comes_back() {
  local script status
  prepare status
  for script in job step last; do
    status=0
    "$BASH" "$here/scripts/$script.sh" build /bin/sh -c 'exit 7' || status=$?
    [[ "$status" == 7 ]] || fail "$script.sh gives $status for 7"
    status=0
    "$BASH" "$here/scripts/$script.sh" build /bin/sh -c 'kill -TERM $$' || status=$?
    [[ "$status" == 143 ]] || fail "$script.sh gives $status for a job that a TERM ended"
  done
}

# Becomes the command, as a terminal starts it: in a process group of its
# own, and with the signal of Ctrl-C on. A case runs in the background,
# where a shell turns that signal off. Call it with `&`.
as_from_a_terminal() {
  exec python3 -I -c 'import os, signal, sys
signal.signal(signal.SIGINT, signal.SIG_DFL)
os.setpgid(0, 0)
os.execvp(sys.argv[1], sys.argv[1:])' "$@"
}

case_ctrl_c_ends_a_call_that_waits() {
  local first second status=0
  prepare ctrl-c
  start first guest; first=$started
  runs first
  as_from_a_terminal "$BASH" "$here/scripts/job.sh" guest "$here/work.sh" second 2>"$here/second.err" &
  second=$!
  waits second
  kill -INT -- "-$second"
  wait "$second" || status=$?
  [[ "$status" == 130 ]] || fail "status $status"
  until_ok no_process_in "$second"
  log_is "first starts,"
  let_go first
  wait "$first"
  log_is "first starts,first ends,"
}

# The harnesses end their guests and daemons after a TERM.
case_a_term_reaches_the_job() {
  local job status=0
  prepare term
  cat >"$here/cleans.sh" <<CLEANS
trap 'echo "cleaned" >>"$here/log"; exit 9' TERM
echo "job starts" >>"$here/log"
for ((tries = 0; tries < 1200; tries++)); do sleep 0.05; done
CLEANS
  start job build "$BASH" "$here/cleans.sh"; job=$started
  runs job
  kill -TERM "$job"
  wait "$job" || status=$?
  [[ "$status" == 9 ]] || fail "status $status"
  log_is "job starts,cleaned,"
}

# A shell that a TERM ends passes nothing on. The lane stays taken until
# what the shell had started ended too, and the harness under it gets one
# signal, also when the sender signals every process of the job.
looked_two_times() { [[ "$(wc -l <"$here/looks")" -ge 2 ]]; }

# The parent looks at the job at each turn, and says that it did. And a
# harness that takes its time after a TERM.
prepare_a_harness() {
  prepare "$1"
  sed -i.bak -e 's/^LOOKS_EVERY = 5$/LOOKS_EVERY = 0/' \
    -e "s|^        looks_again = .*|&; open(\"$here/looks\", \"a\").write(\"look\\\\n\")|" "$here/scripts/heavy.sh"
  cat >"$here/harness.sh" <<HARNESS
trap 'echo "harness got TERM" >>"$here/log"' TERM
echo "harness starts" >>"$here/log"
for ((tries = 0; tries < 1200; tries++)); do
  [[ ! -e "$here/harness.go" ]] || break
  sleep 0.05
done
echo "harness ends" >>"$here/log"
HARNESS
}

term_keeps_the_lane() {
  local way="$1" job next status
  prepare_a_harness "term-$way"
  as_from_a_terminal "$BASH" "$here/scripts/job.sh" guest "$BASH" -c "'$BASH' '$here/harness.sh'; true"     >"$here/job.out" 2>"$here/job.err" &
  job=$!
  runs harness
  start next guest; next=$started
  waits next
  # Two more looks: the second one began when the harness was there.
  : >"$here/looks"
  until_ok looked_two_times
  if [[ "$way" == every ]]; then kill -TERM -- "-$job"; else kill -TERM "$job"; fi
  until_ok has "$here/log" "harness got TERM"
  # Time for a second signal, which must not come.
  sleep 2
  log_is "harness starts,harness got TERM,"
  let_go next
  let_go harness
  status=0
  wait "$job" || status=$?
  [[ "$status" == 143 ]] || fail "status $status"
  wait "$next"
  log_is "harness starts,harness got TERM,harness ends,next starts,next ends,"
}
case_a_term_to_the_job_keeps_the_lane_until_all_ended() { term_keeps_the_lane one; }
case_a_term_to_every_process_keeps_it_too() { term_keeps_the_lane every; }

# After a Ctrl-C a script can end by itself, with the status of the signal,
# while a process that it started takes a moment more.
case_a_job_that_ends_after_a_signal_keeps_the_lane_until_all_ended() {
  local job next status=0
  prepare_a_harness interrupted-job
  start job guest "$BASH" -c "'$BASH' '$here/harness.sh' & until [ -e '$here/stop' ]; do sleep 0.05; done; exit 130"
  job=$started
  runs harness
  start next guest; next=$started
  waits next
  : >"$here/looks"
  until_ok looked_two_times
  : >"$here/stop"
  # Time for the next job, which must not start.
  sleep 3
  log_is "harness starts,"
  let_go next
  let_go harness
  wait "$job" || status=$?
  [[ "$status" == 130 ]] || fail "status $status"
  wait "$next"
  log_is "harness starts,harness ends,next starts,next ends,"
}

case_a_signal_that_is_off_stays_off() {
  local job
  prepare nohup
  (
    trap '' HUP
    exec "$BASH" "$here/scripts/job.sh" build /bin/sh -c "kill -HUP \$\$; '$here/work.sh' job"
  ) >"$here/job.out" 2>"$here/job.err" &
  job=$!
  runs job
  kill -HUP "$job"
  let_go job
  wait "$job" || fail "status $?: $(cat "$here/job.err")"
}

# The clock of the machine goes to another time zone while a job runs.
case_another_time_zone_changes_no_record() {
  local job
  prepare time-zone
  TZ=UTC-9 "$BASH" "$here/scripts/job.sh" build env TZ=UTC+5     "$BASH" "$here/scripts/step.sh" build "$here/work.sh" inner >"$here/job.out" 2>&1 &
  job=$!
  runs inner
  let_go inner
  wait "$job"
}

# The python3 of Xcode adds variables. The job has those of the shell.
case_the_job_has_the_environment_of_the_shell() {
  local said
  prepare environment
  mkdir -p "$here/bin"
  printf '#!/bin/sh\nexport ADDED_BY_PYTHON=added\nexec "%s" "$@"\n' "$(command -v python3)" >"$here/bin/python3"
  chmod +x "$here/bin/python3"
  said="$(PATH="$here/bin:$PATH" MINE="two words" "$BASH" "$here/scripts/job.sh" build /bin/sh -c 'echo "${ADDED_BY_PYTHON-none} $MINE"')"
  [[ "$said" == "none two words" ]] || fail "$said"
}

# Holds the lock $1 as a job does in the moment before it wrote its
# number: the file has what the case put there.
hold_without_a_record() {
  cat >"$here/stranger.sh" <<STRANGER
source "$here/scripts/heavy.sh"
exec 9<>"\$1"
vapor_heavy_try 9
echo "stranger starts" >>"$here/log"
for ((tries = 0; tries < 1200; tries++)); do
  [[ ! -e "$here/stranger.go" ]] || break
  sleep 0.05
done
STRANGER
  "$BASH" "$here/stranger.sh" "$1" &
  stranger=$!
  runs stranger
}

# The record of a process, as heavy.sh writes it.
record_of() {
  bash -c 'source "$1/scripts/heavy.sh"; printf "%s\t%s\tjob.sh\there\tguest\n" "$2" "$(vapor_heavy_born "$2")"' _ "$here" "$1"
}

# A call passes only a lock that a parent holds now. The number of a
# process that ended is given to another one, which can be a parent of
# the call.
case_a_record_of_another_process_lets_nobody_pass() {
  local me dead file stranger index call
  local records=() calls=()
  prepare records
  me="$(exec /bin/sh -c 'echo "$PPID"')"
  sleep 0 & dead=$!
  wait "$dead"
  file="$(bash -c 'source "$1/scripts/heavy.sh"; source "$1/scripts/of-the-test.sh"; vapor_heavy_file guest' _ "$here")"
  records=(
    ""
    "$(printf '%s\tThu Jan 1 00:00:00 1970\tjob.sh\there' "$me")"
    "$(printf '%s\t\tjob.sh\there' "$me")"
    "$(printf '%s\tThu Jan 1 00:00:00 1970\tjob.sh\there' "$dead")"
    "not a record"
  )
  : >"$file"
  hold_without_a_record "$file"
  for index in "${!records[@]}"; do
    printf '%s\n' "${records[$index]}" >"$file"
    start "call$index" guest echo passed; calls+=("$started")
    waits "call$index"
    [[ ! -s "$here/call$index.out" ]] || fail "passed with the record '${records[$index]}'"
  done
  let_go stranger
  wait "$stranger"
  for call in "${calls[@]}"; do wait "$call"; done
}

# The record names a parent, as after a job of the same script, and the
# lock is free: the call takes it and does not run without it.
case_a_free_lock_is_taken_also_under_its_last_holder() {
  local me file first second
  prepare free
  me="$(exec /bin/sh -c 'echo "$PPID"')"
  file="$(bash -c 'source "$1/scripts/heavy.sh"; source "$1/scripts/of-the-test.sh"; vapor_heavy_file guest; vapor_heavy_file build' _ "$here")"
  while read -r lock; do record_of "$me" >"$lock"; done <<<"$file"
  start first guest; first=$started
  runs first
  start second guest; second=$started
  waits second "job.sh in free (pid $first)"
  let_go first
  let_go second
  wait "$first"
  wait "$second"
}

# `$$` is the same number in both, and none is the parent of the other.
case_two_subshells_of_one_script_are_two_jobs() {
  local both
  prepare subshells
  cat >"$here/scripts/both.sh" <<BOTH
set -euo pipefail
source "$here/scripts/heavy.sh"
source "$here/scripts/of-the-test.sh"
(vapor_heavy guest "$here/work.sh" first) 2>"$here/first.err" &
until grep -q "first starts" "$here/log"; do sleep 0.05; done
(vapor_heavy guest "$here/work.sh" second) 2>"$here/second.err" &
wait
BOTH
  "$BASH" "$here/scripts/both.sh" >/dev/null &
  both=$!
  waits second
  log_is "first starts,"
  let_go first
  let_go second
  wait "$both"
  log_is "first starts,first ends,second starts,second ends,"
}

# Two lanes: a build runs next to a guest run, and a job with both lanes
# runs alone.
case_with_two_lanes_a_build_runs_next_to_a_guest() {
  local build guest both
  prepare two-lanes
  export LANES_OF_THE_CASE=2
  start build build; build=$started
  runs build
  start guest guest; guest=$started
  runs guest
  start again build; again=$started
  waits again "job.sh in two-lanes (pid $build): two jobs at a time"
  start both "build guest"; both=$started
  waits both "job.sh in two-lanes (pid $guest)"
  log_is "build starts,guest starts,"
  let_go again
  let_go both
  let_go build
  wait "$build"
  wait "$again"
  # The job that waits for the lane of the guests holds no other one,
  # whatever order its lanes have in the call.
  log_is "build starts,guest starts,build ends,again starts,again ends,"
  let_go guest
  wait "$guest"
  wait "$both"
  log_is "build starts,guest starts,build ends,again starts,again ends,guest ends,both starts,both ends,"
}

# The oldest job starts first, whatever the kernel does with its lock.
case_the_jobs_start_in_the_order_in_which_they_asked() {
  local lanes name expected jobs
  for lanes in 1 2 3; do
    prepare "order-$lanes"
    export LANES_OF_THE_CASE=$lanes
    start first guest; jobs=("$started")
    runs first
    expected="first starts,first ends,"
    for name in a b c d; do
      let_go "$name"
      start "$name" guest; jobs+=("$started")
      waits "$name"
      expected+="$name starts,$name ends,"
    done
    let_go first
    for name in "${jobs[@]}"; do wait "$name"; done
    log_is "$expected"
  done
}

# A job for both lanes keeps none while it waits. While an older job is
# before it in the other lane, a younger one can use the lane that is
# free. When it is the oldest one, nothing passes it.
a_job_for_both_lanes_keeps_none_and_gets_its_turn_with() {
  local first second both build late
  prepare "both-lanes-$1"
  export LANES_OF_THE_CASE=$1
  start first guest; first=$started
  runs first
  start second guest; second=$started
  waits second
  start both "guest build"; both=$started
  waits both
  start build build; build=$started
  runs build
  let_go first
  wait "$first"
  runs second
  let_go build
  wait "$build"
  start late build; late=$started
  waits late
  log_is "first starts,build starts,first ends,second starts,build ends,"
  let_go second
  wait "$second"
  runs both
  let_go both
  let_go late
  wait "$both"
  wait "$late"
  log_is "first starts,build starts,first ends,second starts,build ends,second ends,both starts,both ends,late starts,late ends,"
}
case_a_job_for_both_lanes_keeps_none_and_gets_its_turn() {
  a_job_for_both_lanes_keeps_none_and_gets_its_turn_with 2
  a_job_for_both_lanes_keeps_none_and_gets_its_turn_with 3
}

# The ticket of a job that was killed while it waited blocks nobody.
case_a_killed_job_that_waited_blocks_nobody() {
  local first second third
  prepare killed-in-the-queue
  start first guest; first=$started
  runs first
  start second guest; second=$started
  waits second
  start third guest; third=$started
  waits third
  kill -KILL "$second"
  let_go first
  wait "$first"
  runs third
  let_go third
  wait "$third"
  log_is "first starts,first ends,third starts,third ends,"
  until_ok no_ticket_in "$here/locks"
}

no_ticket_in() { [[ -z "$(find "$1" -path '*-queue-*' -name '[0-9]*')" ]]; }

# Jobs for both lanes that come at one moment all end, one at a time.
jobs_for_both_lanes_do_not_block_each_other_with() {
  local name jobs=()
  prepare "crowd-$1"
  export LANES_OF_THE_CASE=$1
  for name in a b c d e f; do
    let_go "$name"
    start "$name" "guest build"; jobs+=("$started")
  done
  for name in "${jobs[@]}"; do wait "$name"; done
  [[ "$(wc -l <"$here/log" | tr -d ' ')" == 12 ]] || fail "not every job ran: $(cat "$here/log")"
  awk 'NR % 2 { name = $1; if ($2 != "starts") exit 1; next } $1 != name || $2 != "ends" { exit 1 }' "$here/log" ||
    fail "two jobs ran at one time: $(cat "$here/log")"
}
case_jobs_for_both_lanes_do_not_block_each_other() {
  jobs_for_both_lanes_do_not_block_each_other_with 2
  jobs_for_both_lanes_do_not_block_each_other_with 3
}

# While no guest run needs its lane, a second build job runs in it. A
# third one waits, and a guest run waits for the end of the second one.
case_a_second_build_takes_the_free_lane_of_the_guests() {
  local first second third guest fourth
  prepare spare
  export LANES_OF_THE_CASE=2
  start first build; first=$started
  runs first
  CHECKOUT_OF_THE_CASE=/b start second build; second=$started
  runs second
  CHECKOUT_OF_THE_CASE=/c start third build; third=$started
  waits third "job.sh in spare (pid $first): two jobs at a time"
  start guest guest; guest=$started
  waits guest "job.sh in b (pid $second)"
  let_go second
  wait "$second"
  # The guest run waits, so its lane is not for the build before it.
  runs guest
  log_is "first starts,second starts,second ends,guest starts,"
  let_go guest
  wait "$guest"
  runs third
  CHECKOUT_OF_THE_CASE=/d start fourth build; fourth=$started
  waits fourth
  let_go first
  wait "$first"
  runs fourth
  let_go third
  let_go fourth
  wait "$third"
  wait "$fourth"
}

# A guest run that waits closes the lane, also for a build job that came
# before it. The ticket here is one of a run that never takes its turn, so
# that the two do not race.
a_guest_run_that_waits_closes_its_lane_for_builds_with() {
  local first second third other holder
  prepare "spare-closed-$1"
  export LANES_OF_THE_CASE=$1
  start first build; first=$started
  runs first
  # With three lanes this one is in the third place, and the next one in
  # the lane of the guests.
  [[ "$1" -eq 2 ]] || { CHECKOUT_OF_THE_CASE=/e start other build; other=$started; runs other; }
  CHECKOUT_OF_THE_CASE=/b start second build; second=$started
  runs second
  CHECKOUT_OF_THE_CASE=/c start third build; third=$started
  waits third
  echo "0 guest" >"$here/ticket"
  bash -c 'source "$1/scripts/heavy.sh"; source "$1/scripts/of-the-test.sh"
    exec 7<>"$1/ticket"; vapor_heavy_try 7; mv "$1/ticket" "$(vapor_heavy_queue)/000000900000"
    echo "ticket starts" >>"$1/log"; read -r _' _ "$here" < <(until_ok test -e "$here/ticket.go") &
  holder=$!
  runs ticket
  let_go second
  wait "$second"
  # Ten looks at the lane, which is free.
  sleep 1
  ! has "$here/log" "third starts" || fail "a build took the lane that a guest run waits for"
  let_go ticket
  wait "$holder" || true
  runs third
  let_go first
  let_go third
  let_go other
  wait "$first"
  wait "$third"
  [[ "$1" -eq 2 ]] || wait "$other"
}
case_a_guest_run_that_waits_closes_its_lane_for_builds() {
  a_guest_run_that_waits_closes_its_lane_for_builds_with 2
  a_guest_run_that_waits_closes_its_lane_for_builds_with 3
}

# Two build jobs of one checkout write the same files. The second one waits
# with a lane free, in either lane, and a younger one of another checkout
# does not wait for it.
two_builds_of_one_checkout_never_run_together_with() {
  local first second other
  prepare "one-checkout-$1"
  export LANES_OF_THE_CASE=$1
  start first build; first=$started
  runs first
  CHECKOUT_OF_THE_CASE=/b start other build; other=$started
  runs other
  # The build lane goes free, and the job in the other lane still runs.
  CHECKOUT_OF_THE_CASE=/b start second build; second=$started
  waits second
  let_go first
  wait "$first"
  start third build; third=$started
  runs third
  log_is "first starts,other starts,first ends,third starts,"
  let_go other
  wait "$other"
  runs second
  let_go second
  let_go third
  wait "$second"
  wait "$third"
}
case_two_builds_of_one_checkout_never_run_together() {
  two_builds_of_one_checkout_never_run_together_with 2
  two_builds_of_one_checkout_never_run_together_with 3
}

# A job for both lanes that waits closes the lane for the build jobs after
# it. Without that, one build after the other could pass it.
a_second_build_does_not_pass_a_job_for_both_lanes_with() {
  local first both late
  prepare "spare-both-$1"
  export LANES_OF_THE_CASE=$1
  start first build; first=$started
  runs first
  start both "guest build"; both=$started
  waits both
  CHECKOUT_OF_THE_CASE=/b start late build; late=$started
  waits late
  log_is "first starts,"
  let_go first
  wait "$first"
  runs both
  let_go both
  let_go late
  wait "$both"
  wait "$late"
  log_is "first starts,first ends,both starts,both ends,late starts,late ends,"
}
case_a_second_build_does_not_pass_a_job_for_both_lanes() {
  a_second_build_does_not_pass_a_job_for_both_lanes_with 2
  a_second_build_does_not_pass_a_job_for_both_lanes_with 3
}

# Three lanes: two builds run next to a guest run, and the second one leaves
# the lane of the guests free. A third build waits for the end of a build.
case_with_three_lanes_two_builds_run_next_to_a_guest() {
  local first second guest third name
  prepare three-lanes
  export LANES_OF_THE_CASE=3
  start first build; first=$started
  runs first
  CHECKOUT_OF_THE_CASE=/b start second build; second=$started
  runs second
  start guest guest; guest=$started
  runs guest
  CHECKOUT_OF_THE_CASE=/c start third build; third=$started
  waits third "job.sh in three-lanes (pid $first): three jobs at a time on this machine, and one of them at most in a guest"
  log_is "first starts,second starts,guest starts,"
  let_go second
  wait "$second"
  runs third
  for name in first guest third; do let_go "$name"; done
  wait "$first"
  wait "$guest"
  wait "$third"
}

# While no guest run needs its lane, three builds run, and never a fourth
# one. A guest run waits for the build in its lane, and goes before the
# build that waits.
case_three_builds_run_while_no_guest_does() {
  local first second third fourth guest name
  prepare three-builds
  # The number of the file itself, and not one of the case.
  unset LANES_OF_THE_CASE
  start first build; first=$started
  runs first
  CHECKOUT_OF_THE_CASE=/b start second build; second=$started
  runs second
  CHECKOUT_OF_THE_CASE=/c start third build; third=$started
  runs third
  CHECKOUT_OF_THE_CASE=/d start fourth build; fourth=$started
  waits fourth
  start guest guest; guest=$started
  waits guest "job.sh in c (pid $third)"
  let_go third
  wait "$third"
  runs guest
  log_is "first starts,second starts,third starts,third ends,guest starts,"
  let_go second
  wait "$second"
  runs fourth
  for name in first guest fourth; do let_go "$name"; done
  wait "$first"
  wait "$guest"
  wait "$fourth"
}

# The build in the third place holds neither of the two lanes. A job that
# needs the whole machine waits for it, and no build starts next to that job.
case_a_job_for_both_lanes_waits_for_the_third_place_too() {
  local first second both late
  prepare alone
  export LANES_OF_THE_CASE=3
  start first build; first=$started
  runs first
  CHECKOUT_OF_THE_CASE=/b start second build; second=$started
  runs second
  let_go first
  wait "$first"
  start both "guest build"; both=$started
  waits both "job.sh in b (pid $second)"
  # Ten looks at the two lanes, which are free.
  sleep 1
  ! has "$here/log" "both starts" || fail "a build runs next to a job that needs both lanes"
  let_go second
  wait "$second"
  runs both
  CHECKOUT_OF_THE_CASE=/c start late build; late=$started
  waits late
  sleep 1
  ! has "$here/log" "late starts" || fail "a build started next to a job that needs both lanes"
  let_go both
  let_go late
  wait "$both"
  wait "$late"
}

# A build that would be the third job waits until the machine has 8 GB to
# give, also when its own lane is free. The second job needs no memory.
case_a_build_as_the_third_job_waits_for_memory() {
  local first second third fourth guest name
  prepare memory
  export LANES_OF_THE_CASE=3
  memory_is 7
  start first build; first=$started
  runs first
  CHECKOUT_OF_THE_CASE=/b start second build; second=$started
  runs second
  CHECKOUT_OF_THE_CASE=/c start third build; third=$started
  waits third "8 GB of memory: three jobs at a time"
  # The older one has the first claim on the place.
  CHECKOUT_OF_THE_CASE=/d start fourth build; fourth=$started
  waits fourth
  # A machine that does not say it gives none.
  memory_is
  sleep 2
  log_is "first starts,second starts,"
  memory_is 8
  runs third
  log_is "first starts,second starts,third starts,"

  # The third one was in the lane of the guests, so a guest run waited for
  # it. It needs no memory of its own.
  memory_is 7
  start guest guest; guest=$started
  waits guest "job.sh in c (pid $third)"
  let_go third
  wait "$third"
  runs guest
  # Two jobs run now, and the lane of the builds is free.
  let_go first
  wait "$first"
  sleep 2
  ! has "$here/log" "fourth starts" || fail "a build started as the third job with 7 GB"
  memory_is 8
  runs fourth
  for name in second guest fourth; do let_go "$name"; done
  wait "$second"
  wait "$guest"
  wait "$fourth"
}

# A job that runs alone in a checkout from before the third place holds two
# locks. Its record says that it has both lanes. In the moment before it
# wrote the record, nothing says what it is.
case_a_job_alone_in_an_older_checkout_stays_alone() {
  local old build
  prepare older-checkout
  export LANES_OF_THE_CASE=3
  cat >"$here/old.sh" <<OLD
source "$here/scripts/heavy.sh"
source "$here/scripts/of-the-test.sh"
exec 8<>"\$(vapor_heavy_file guest)" 9<>"\$(vapor_heavy_file build)"
vapor_heavy_try 8
vapor_heavy_try 9
echo "old starts" >>"$here/log"
until [[ -e "$here/record.go" ]]; do sleep 0.05; done
for lane in guest build; do
  printf '%s\t%s\te2e.sh\told\tguest build\n' "\$\$" "\$(vapor_heavy_born "\$\$")" >"\$(vapor_heavy_file "\$lane")"
done
echo "record starts" >>"$here/log"
until [[ -e "$here/old.go" ]]; do sleep 0.05; done
OLD
  "$BASH" "$here/old.sh" &
  old=$!
  runs old
  CHECKOUT_OF_THE_CASE=/b start build build; build=$started
  waits build
  sleep 1
  ! has "$here/log" "build starts" || fail "a build started next to a job with no record"
  let_go record
  runs record
  sleep 1
  ! has "$here/log" "build starts" || fail "a build started next to a job for both lanes of an older checkout"
  let_go old
  wait "$old"
  runs build
  let_go build
  wait "$build"
}

# A script inside the second build job is in a build job, whatever lane
# that one has: a build goes on, and a guest run is refused as in each
# other build job.
a_script_in_the_second_build_is_in_a_build_job_with() {
  local first said status=0
  prepare "spare-nested-$1"
  export LANES_OF_THE_CASE=$1
  start first build; first=$started
  runs first
  said="$(CHECKOUT_OF_THE_CASE=/b "$BASH" "$here/scripts/job.sh" build "$BASH" "$here/scripts/job.sh" build \
    "$BASH" "$here/scripts/step.sh" build echo inside 2>&1)" || fail "status $?: $said"
  [[ "$said" == inside ]] || fail "$said"
  said="$(CHECKOUT_OF_THE_CASE=/b "$BASH" "$here/scripts/job.sh" build "$BASH" "$here/scripts/last.sh" guest echo passed 2>&1)" || status=$?
  [[ "$status" == 70 && "$said" == *"name both lanes"* && "$said" != *passed* ]] || fail "status $status: $said"
  let_go first
  wait "$first"
}
case_a_script_in_the_second_build_is_in_a_build_job() {
  a_script_in_the_second_build_is_in_a_build_job_with 2
  a_script_in_the_second_build_is_in_a_build_job_with 3
}

# A job that has one lane cannot ask for the other one: two jobs could
# wait for each other.
the_order_of_the_lanes_cannot_be_turned_with() {
  local said status=0
  prepare "turned-$1"
  export LANES_OF_THE_CASE=$1
  said="$("$BASH" "$here/scripts/job.sh" build "$BASH" "$here/scripts/job.sh" guest echo passed 2>&1)" || status=$?
  [[ "$status" == 70 ]] || fail "status $status: $said"
  [[ "$said" == *"name both lanes"* && "$said" != *passed* ]] || fail "$said"
  # The other way round it would wait behind a job for both lanes, which
  # waits for the lane that this one has.
  status=0
  said="$("$BASH" "$here/scripts/job.sh" guest "$BASH" "$here/scripts/step.sh" build echo passed 2>&1)" || status=$?
  [[ "$status" == 70 && "$said" == *"name both lanes"* && "$said" != *passed* ]] || fail "status $status: $said"
  status=0
  said="$("$BASH" "$here/scripts/job.sh" biuld echo passed 2>&1)" || status=$?
  [[ "$status" == 70 && "$said" != *passed* ]] || fail "a lane that does not exist gives $status: $said"
}
case_the_order_of_the_lanes_cannot_be_turned() {
  the_order_of_the_lanes_cannot_be_turned_with 2
  the_order_of_the_lanes_cannot_be_turned_with 3
}

# Checkouts with another number of lanes, as while the number changes.
case_checkouts_with_another_number_of_lanes_keep_the_rule() {
  local old new lanes
  for lanes in 2 3; do
    prepare "mixed-$lanes"
    LANES_OF_THE_CASE=1 start old build; old=$started
    runs old
    LANES_OF_THE_CASE=$lanes start new guest; new=$started
    waits new
    CHECKOUT_OF_THE_CASE=/b LANES_OF_THE_CASE=$lanes start build build; build=$started
    waits build
    sleep 1
    log_is "old starts,"
    let_go old
    let_go new
    let_go build
    wait "$old"
    wait "$new"
    wait "$build"
  done
}

case_no_variable_turns_the_rule_off() {
  local first second
  prepare variables
  # The number of lanes is a number in the file, and no variable gives it.
  grep -qE '^VAPOR_HEAVY_LANES=[123]$' "$ROOT_DIR/scripts/heavy.sh" || fail "the number of lanes is no plain number"
  start first guest; first=$started
  runs first
  VAPOR_HEAVY_LANES=9 VAPOR_HEAVY_SYSTEM=none VAPOR_HEAVY_CHECKOUT=x VAPOR_HEAVY_TAKEN=x \
    start second guest; second=$started
  waits second
  let_go first
  let_go second
  wait "$first"
  wait "$second"
}

# Runs a script of the repository in a tree where heavy.sh only says what
# it was asked. Sets `said`.
entry() {
  local script="$1"
  shift
  mkdir -p "$here/$(dirname "$script")"
  cp "$ROOT_DIR/$script" "$here/$script"
  said="$(cd "$here" && CARGO_TARGET_DIR="$here/target" "$BASH" "$here/$script" "$@" 2>&1)" || true
}

is_a_job() { [[ "$said" == "job in $1:$2" ]] || fail "expected 'job in $1:$2', and it said: $said"; }

# Each entry point is a job in its lanes, and the job gets the arguments
# of the script: some of them read their options with `shift` before.
case_the_entry_points_are_jobs_with_their_arguments() {
  local script
  prepare entries
  cat >"$here/scripts/heavy.sh" <<'STAND_IN'
vapor_heavy_script() {
  printf 'job in %s:' "$1"
  shift 2
  [[ $# -eq 0 ]] || printf '<%s>' "$@"
  exit 0
}
vapor_heavy() { echo "a build in $1"; exit 0; }
vapor_heavy_exec() {
  printf ', then in %s:' "$1"
  shift 4
  printf '<%s>' "$@"
  exit 0
}
STAND_IN
  mkdir -p "$here/target/debug"
  for script in soak e2e vm; do
    printf '#!/bin/sh\necho "harness: $*"\n' >"$here/target/debug/vapor-$script"
    chmod +x "$here/target/debug/vapor-$script"
  done
  : >"$here/the last.pkg"
  # The text checks read the sources of the Mac app, which are not here.
  printf '#!/bin/sh\n' | tee "$here/scripts/titles.sh" >"$here/scripts/changelog.sh"
  chmod +x "$here/scripts/titles.sh" "$here/scripts/changelog.sh"
  # What lint.sh and test.sh are made of.
  cp "$ROOT_DIR/scripts/chains.sh" "$ROOT_DIR/scripts/parts.sh" "$here/scripts/"

  entry scripts/lint.sh; is_a_job build ""
  entry scripts/lint.sh docs
  [[ "$said" == *"text checks passed"* && "$said" != *job* ]] || fail "lint.sh docs: $said"
  entry scripts/test.sh; is_a_job build ""
  entry scripts/build.sh package; is_a_job build "<package>"
  entry scripts/rust/build.sh; is_a_job build ""
  entry scripts/rust/lint.sh; is_a_job build ""
  entry scripts/rust/test.sh run; is_a_job build "<run>"
  entry scripts/swift/build.sh package; is_a_job build "<package>"
  entry scripts/swift/test.sh build; is_a_job build "<build>"
  entry apps/macos/scripts/package.sh; is_a_job build ""
  # The tests with real cards start on a virtual Mac only.
  mkdir -p "$here/a-mac"
  printf '#!/bin/sh\necho Darwin\n' >"$here/a-mac/uname"
  printf '#!/bin/sh\necho 1\n' >"$here/a-mac/sysctl"
  chmod +x "$here"/a-mac/*
  PATH="$here/a-mac:$PATH" entry scripts/cards.sh; is_a_job build ""
  PATH="$here/a-mac:$PATH" entry scripts/cards.sh --no-run; is_a_job build "<--no-run>"
  printf '#!/bin/sh\necho 0\n' >"$here/a-mac/sysctl"
  PATH="$here/a-mac:$PATH" entry scripts/cards.sh
  [[ "$said" == "[cards] "*"virtual Mac only"* && "$said" != *job* ]] || fail "cards.sh on the Mac of a person: $said"
  entry scripts/fuzz.sh --stable --cases 5; is_a_job build "<--stable><--cases><5>"
  entry scripts/perf.sh --rounds 2 --only changes; is_a_job "guest build" "<--rounds><2><--only><changes>"
  entry scripts/release.sh --resume; is_a_job "guest build" "<--resume>"
  # The whole suite runs alone, and up to ten scenarios by name do not.
  entry scripts/e2e.sh; is_a_job "guest build" ""
  entry scripts/e2e.sh --json "$here/the last.json"
  is_a_job "guest build" "<--json><$here/the last.json>"
  entry scripts/e2e.sh --only S01 --keep; is_a_job build "<--only><S01><--keep>"
  entry scripts/e2e.sh --keep --only=S1,S2,S3,S4,S5,S6,S7,S8,S9,S10
  is_a_job build "<--keep><--only=S1,S2,S3,S4,S5,S6,S7,S8,S9,S10>"
  entry scripts/e2e.sh --only S1,S2,S3,S4,S5,S6,S7,S8,S9,S10,S11
  is_a_job "guest build" "<--only><S1,S2,S3,S4,S5,S6,S7,S8,S9,S10,S11>"
  entry scripts/e2e.sh --only S1,S2,S3,S4,S5 --only=S6,S7,S8,S9,S10,S11
  is_a_job "guest build" "<--only><S1,S2,S3,S4,S5><--only=S6,S7,S8,S9,S10,S11>"
  entry scripts/e2e.sh --only S01 --full; is_a_job "guest build" "<--only><S01><--full>"
  entry scripts/e2e.sh --sandbox; is_a_job "guest build" "<--sandbox>"
  entry scripts/e2e.sh -- run; is_a_job "guest build" "<--><run>"
  # Only the plain run against Google Drive waits for the network.
  entry scripts/e2e.sh --provider gdrive --only S99
  is_a_job build "<--provider><gdrive><--only><S99>"
  entry scripts/e2e.sh --provider=gdrive; is_a_job build "<--provider=gdrive>"
  entry scripts/e2e.sh --provider gdrive --full
  is_a_job "guest build" "<--provider><gdrive><--full>"
  entry scripts/e2e.sh --provider filesystem
  is_a_job "guest build" "<--provider><filesystem>"
  entry scripts/e2e.sh --sandbox --provider gdrive
  is_a_job "guest build" "<--sandbox><--provider><gdrive>"
  entry scripts/perf.sh --provider gdrive; is_a_job "guest build" "<--provider><gdrive>"
  entry scripts/soak.sh --provider gdrive; is_a_job "guest build" "<--provider><gdrive>"
  entry scripts/e2e.sh --list
  [[ "$said" == "a build in build" ]] || fail "e2e.sh --list: $said"
  entry scripts/e2e.sh --sandbox-stop
  [[ "$said" == "harness: "*sandbox-stop ]] || fail "e2e.sh --sandbox-stop: $said"
  entry scripts/soak.sh --duration 1m; is_a_job "guest build" "<--duration><1m>"
  entry scripts/soak.sh --cells person:2; is_a_job "guest build" "<--cells><person:2>"
  entry scripts/soak.sh --status status.json
  [[ "$said" == "harness: "*"status status.json" ]] || fail "soak.sh --status: $said"
  if [[ "$(uname -sm)" == "Darwin arm64" ]]; then
    # The builds are over before the run asks for the lane of the guests.
    entry scripts/vm.sh --only V01
    is_a_job build "<--build-only><--only><V01>, then in guest:<run><--only><V01>"
    entry scripts/vm.sh --e2e; is_a_job build "<--build-only><--e2e>, then in guest:<e2e>"
    entry scripts/vm.sh --guest --internet
    is_a_job build "<--build-only><--guest><--internet>, then in guest:<guest><--internet>"
    entry scripts/vm.sh --setup; is_a_job build "<--build-only><--setup>, then in guest:<setup>"
    entry scripts/vm.sh --build-only --e2e; is_a_job build "<--build-only><--e2e>"
    entry scripts/vm.sh --guest-stop
    [[ "$said" == *"guest-stop" && "$said" != *build* ]] || fail "vm.sh --guest-stop: $said"
  fi
}

# The text of the hook that scripts/hooks.sh installs.
text_of_the_hook() {
  awk "/^HOOK\$/ { exit } on { print } /<<'HOOK'\$/ { on = 1 }" "$ROOT_DIR/scripts/hooks.sh"
}

# The hook, run by hand.
case_the_hook_is_a_job() {
  local said
  prepare hook
  git init --quiet "$here"
  text_of_the_hook >"$here/pre-commit"
  has "$here/pre-commit" "vapor_heavy_script build" || fail "the hook takes no lock"
  printf 'echo "lint in the hook"\n' >"$here/scripts/lint.sh"
  printf 'echo "test.sh $* in the hook"\n# --no-run\n' >"$here/scripts/test.sh"
  chmod +x "$here"/scripts/*.sh
  # A branch from before heavy.sh.
  mv "$here/scripts/heavy.sh" "$here/heavy.sh"
  said="$(cd "$here" && "$BASH" pre-commit 2>&1)" || fail "status $?: $said"
  [[ "$said" == *"lint in the hook"*"test.sh --no-run in the hook"* ]] || fail "$said"

  printf 'vapor_heavy_script() { echo "job in $1"; exit 0; }\n' >"$here/scripts/heavy.sh"
  said="$(cd "$here" && "$BASH" pre-commit 2>&1)" || fail "status $?: $said"
  [[ "$said" == "job in build" ]] || fail "$said"
}

# A repository of the case with the hook in it, and with stand-ins for
# lint and the compile. The branches `main` and `side` change one line.
prepare_commits() {
  prepare "$1"
  export GIT_EDITOR=true GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
  export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com
  cat "$here/scripts/of-the-test.sh" >>"$here/scripts/heavy.sh"
  printf '#!/bin/sh\necho "lint" >>"%s"\n' "$here/log" >"$here/scripts/lint.sh"
  printf '#!/bin/sh\n# --no-run\necho "compile" >>"%s"\n' "$here/log" >"$here/scripts/test.sh"
  chmod +x "$here"/scripts/*.sh
  git init --quiet --initial-branch=main "$here"
  cd "$here"
  commit_line base
  git checkout --quiet -b side
  commit_line side
  git checkout --quiet main
  commit_line main
  text_of_the_hook >.git/hooks/pre-commit
  chmod +x .git/hooks/pre-commit
}

commit_line() {
  echo "$1" >line
  git add line
  git commit --quiet -m "$1"
}

# Runs git while another job has the lane, and lets it go on when git
# waits or ended. Lint and the compile must not start before.
git_beside_a_job() {
  local first call
  : >"$here/log"
  # The command empties its output only when it starts, and a line of the
  # round before is no answer for this one.
  : >"$here/git.out"
  rm -f "$here/first.go"
  start first "guest build"; first=$started
  runs first
  git "$@" >"$here/git.out" 2>&1 &
  call=$!
  until_ok waits_or_ended "$call"
  log_is "first starts,"
  let_go first
  wait "$first"
  wait "$call" || fail "git $* gives $?: $(cat "$here/git.out")"
}

waits_or_ended() { has "$here/git.out" "[heavy] waits for" || ! kill -0 "$1"; }
the_hook_waited() {
  has "$here/git.out" "[heavy] waits for job.sh" || fail "$1 did not wait: $(cat "$here/git.out")"
  log_is "first starts,first ends,lint,compile,"
}
last_is() { [[ "$(git log -1 --format=%s)" == "$1" ]] || fail "the last commit is $(git log -1 --format=%s)"; }

# Not only `git commit` makes a commit: git runs the hook also when it
# goes on after a conflict.
case_each_commit_with_the_hook_waits() {
  local command
  prepare_commits commits
  echo plain >line
  git_beside_a_job commit -am plain
  the_hook_waited "a commit"
  last_is plain

  for command in cherry-pick merge; do
    ! git "$command" side >/dev/null 2>&1 || fail "$command has no conflict"
    echo "$command" >line
    git add line
    git_beside_a_job "$command" --continue
    the_hook_waited "$command --continue"
    git reset --quiet --hard HEAD~1
  done

  # git runs no such hook when a rebase goes on, so no lint and no test
  # starts. A git that runs it has to wait as above.
  git checkout --quiet side
  ! git rebase main >/dev/null 2>&1 || fail "the rebase has no conflict"
  echo rebase >line
  git add line
  git_beside_a_job rebase --continue
  last_is side
  [[ ! -d .git/rebase-merge ]] || fail "the rebase is not over"
}

# Ctrl-C ends the wait of a commit, and the change is still staged.
case_ctrl_c_ends_a_commit_that_waits() {
  local first commit status=0
  prepare_commits interrupted
  start first "guest build"; first=$started
  runs first
  echo mine >line
  git add line
  as_from_a_terminal git commit -m mine 2>"$here/commit.err" &
  commit=$!
  waits commit
  kill -INT -- "-$commit"
  wait "$commit" || status=$?
  [[ "$status" == 130 ]] || fail "status $status"
  until_ok no_process_in "$commit"
  last_is main
  [[ "$(git diff --cached --name-only)" == line ]] || fail "the change is not staged"
  [[ ! -e .git/index.lock ]] || fail "the index is still locked"
  let_go first
  wait "$first"
  git commit --quiet -m mine 2>/dev/null
  last_is mine
}

# The list is read whole first: `grep -q` ends early, and with `pipefail`
# the stopped `ps` would then say that the process is not there.
no_process_in() {
  local groups
  groups="$(ps -axo pgid=)" || return 1
  ! grep -qw "$1" <<<"$groups"
}

# Every shell script that compiles, tests, or runs a crate does it as a
# job: the whole script is one, or the command is. A script that is not
# has its reason here.
may_build_without_the_lock() {
  case "$1" in
    # It runs in a macOS guest, which has a machine of its own.
    tools/vm/workloads/disks.sh) return 0 ;;
    # The cases of this test hold no build.
    scripts/tests/*) return 0 ;;
  esac
  return 1
}

# The builds of the script $1 that no lock covers.
builds_without_the_lock() {
  # A call at the start of a line makes the rest of the script a job.
  # `awk` reads on after it: `sed` still writes, and a reader that ends
  # gives it a broken pipe.
  sed -e ':again' -e '/\\$/ { N; s/\\\n/ /; b again' -e '}' "$1" | awk -v script="$1" '
    /^vapor_heavy_script / { covered = 1 }
    covered { next }
    /^[ \t]*(#|echo |printf )/ { next }
    /(^|[ \t(;&|])(cargo|swift)([ \t]+"?\+[^ \t]+)?[ \t]+(build|test|run|clippy|bench|check|doc|fuzz|install)([ \t;&|)]|$)/ {
      if ($0 !~ /vapor_heavy (build|guest|"guest build") /) print script ": " $0
    }'
}

case_no_script_builds_without_the_lock() {
  local file found
  # The search finds a build in each form that the scripts use.
  prepare reads
  printf '%s\n' 'env -u A \' '  cargo build -p x' 'vapor_heavy build \' '  cargo build -p y' \
    'if swift test; then' 'cargo "+$T" fuzz run' '# cargo test' 'cargo tree' >"$here/sample.sh"
  found="$(builds_without_the_lock "$here/sample.sh" | wc -l | tr -d ' ')"
  [[ "$found" == 3 ]] || fail "$found of 3 builds found: $(builds_without_the_lock "$here/sample.sh")"
  # More lines after the call than a pipe holds.
  { echo 'vapor_heavy_script build x' && printf 'cargo build -p %s\n' {1..9999}; } >"$here/job.sh"
  found="$(builds_without_the_lock "$here/job.sh")" || fail "the search in a long job ended with status $?"
  [[ -z "$found" ]] || fail "the search finds a build that the lock covers"

  found=""
  while read -r file; do
    may_build_without_the_lock "$file" && continue
    found+="$(cd "$ROOT_DIR" && builds_without_the_lock "$file")"
  done < <(cd "$ROOT_DIR" && git ls-files '*.sh')
  [[ -z "$found" ]] || fail "a build with no lock (scripts/heavy.sh): $found"
}

cases=(
  case_two_jobs_run_one_after_the_other
  case_a_nested_call_does_not_wait
  case_a_killed_holder_frees_the_lock
  case_what_a_job_leaves_behind_keeps_no_lock
  case_a_script_after_its_step_has_no_lock
  case_the_status_of_the_job_comes_back
  case_ctrl_c_ends_a_call_that_waits
  case_a_term_reaches_the_job
  case_a_term_to_the_job_keeps_the_lane_until_all_ended
  case_a_term_to_every_process_keeps_it_too
  case_a_job_that_ends_after_a_signal_keeps_the_lane_until_all_ended
  case_a_signal_that_is_off_stays_off
  case_another_time_zone_changes_no_record
  case_the_job_has_the_environment_of_the_shell
  case_a_record_of_another_process_lets_nobody_pass
  case_a_free_lock_is_taken_also_under_its_last_holder
  case_two_subshells_of_one_script_are_two_jobs
  case_with_two_lanes_a_build_runs_next_to_a_guest
  case_the_jobs_start_in_the_order_in_which_they_asked
  case_a_job_for_both_lanes_keeps_none_and_gets_its_turn
  case_a_killed_job_that_waited_blocks_nobody
  case_jobs_for_both_lanes_do_not_block_each_other
  case_a_second_build_takes_the_free_lane_of_the_guests
  case_a_guest_run_that_waits_closes_its_lane_for_builds
  case_two_builds_of_one_checkout_never_run_together
  case_a_second_build_does_not_pass_a_job_for_both_lanes
  case_with_three_lanes_two_builds_run_next_to_a_guest
  case_three_builds_run_while_no_guest_does
  case_a_job_for_both_lanes_waits_for_the_third_place_too
  case_a_build_as_the_third_job_waits_for_memory
  case_a_job_alone_in_an_older_checkout_stays_alone
  case_a_script_in_the_second_build_is_in_a_build_job
  case_the_order_of_the_lanes_cannot_be_turned
  case_checkouts_with_another_number_of_lanes_keep_the_rule
  case_no_variable_turns_the_rule_off
  case_the_entry_points_are_jobs_with_their_arguments
  case_the_hook_is_a_job
  case_each_commit_with_the_hook_waits
  case_ctrl_c_ends_a_commit_that_waits
  case_no_script_builds_without_the_lock
)
run_cases heavy "$TEST_ROOT" "${cases[@]}"
echo "[heavy-test] OK"
