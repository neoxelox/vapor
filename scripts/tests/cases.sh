# Sourced by the script tests. It runs the cases of a test side by side,
# and it makes a test that fails say which command ended it.

# A test calls this before its first step. From there on, a command that
# ends the shell is named in the output, with its status and the calls
# that led to it. The command itself can write nothing: a process that
# Windows fails to start can end with status 127 and no text.
#
# The text goes to a descriptor of its own, so that a `2>/dev/null`
# around a helper does not hide it. The bash of macOS (3.2) gives the
# line where the function starts in place of the line of the command.
#
# The last text is the one that counts. The bash of macOS also names a
# command that fails as expected in a command substitution of a
# condition. Put a command that fails on purpose in a condition, not
# after `set +e`, where it would use up the trap of the shell.
explain_failures() {
  exec 3>&2
  set -E
  trap 'print_failed_command "$?" "$BASH_COMMAND" "${PIPESTATUS[@]}"' ERR
}

# Once for each shell: a command that fails a function fails the call of
# that function too, and the second text says nothing new. Bash names
# the last command of a pipeline only, so a pipeline gets the status of
# each of its commands.
print_failed_command() {
  trap - ERR
  local pipeline=""
  [[ $# -le 3 ]] || pipeline=" (statuses of the pipeline: ${*:3})"
  {
    printf 'status %s from: %s%s\n' "$1" "$2" "$pipeline"
    print_calls
  } >&3
}

# Ends the test with a message and the calls that led to it.
fail() {
  {
    printf 'FAIL: %s\n' "$1"
    print_calls
  } >&3
  exit 1
}

# The calls outside this file, the innermost first.
print_calls() {
  local depth
  for ((depth = 2; depth < ${#FUNCNAME[@]}; depth++)); do
    [[ "${BASH_SOURCE[depth]}" != "${BASH_SOURCE[0]}" ]] || break
    printf '  at %s:%s, in %s\n' "${BASH_SOURCE[depth]##*/}" "${BASH_LINENO[depth - 1]}" "${FUNCNAME[depth]}"
  done
}

# A case is a function that exits non-zero when it fails and that
# shares no file that it writes with another case. Each case runs in a
# subshell of its own, in the background, with its output in a log of
# its own, because a case starts tens of processes. Every case is waited
# for, and the failures are printed in the order of the list, each with
# its name, its status, and its log, so two runs print the same text.
# The log is the one place that says why a case failed, so a case keeps
# the error output of the script that it tests.
#
# A case passes when it got past its last step, and leaves a `.done` file
# then: a shell that ends early with status 0 leaves none, and the case
# fails. The status of `wait` decides nothing. Windows can give the pid of
# a case that ended to a later one, and `wait` then has one status for the
# two and says 127 for the other. So a case writes its own status too, for
# the text, and `wait` gives the one of a case that was killed.
#
# usage: run_cases <tag> <log directory> <case>...
#
# It ends the test with status 1 when a case failed. Call it as a plain
# command, never in a condition: bash ignores errexit in a subshell that
# a condition starts, so a case would go on after a failed step.
run_cases() {
  local tag="$1" log_dir="$2" name index status failed=false
  shift 2
  local cases=("$@") pids=()

  # A case that nobody lists says nothing, and the test would be green.
  for name in $(compgen -A function case_ || true); do
    if [[ " ${cases[*]} " != *" $name "* ]]; then
      printf '[%s] %s is a case that is not in the list\n' "$tag" "$name" >&2
      failed=true
    fi
  done

  for name in "${cases[@]}"; do
    (
      trap 'echo "$?" >"$log_dir/$name.status"' EXIT
      explain_failures
      "$name"
      : >"$log_dir/$name.done"
    ) >"$log_dir/$name.log" 2>&1 &
    pids+=("$!")
  done

  for index in "${!cases[@]}"; do
    status=0
    wait "${pids[$index]}" || status=$?
    name="${cases[$index]}"
    [[ ! -e "$log_dir/$name.done" ]] || continue
    failed=true
    [[ ! -s "$log_dir/$name.status" ]] || status="$(<"$log_dir/$name.status")"
    printf '[%s] %s failed with status %s:\n' "$tag" "$name" "$status" >&2
    [[ "$status" != 0 ]] || echo "the case ended before its last step" >&2
    cat "$log_dir/$name.log" >&2 ||
      printf 'the log is not printed: cat ended with status %s\n' "$?" >&2
  done

  [[ "$failed" == false ]] || exit 1
}
