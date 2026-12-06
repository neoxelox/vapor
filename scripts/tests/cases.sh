# Sourced by the script tests: runs the cases of a test side by side.
#
# A case is a function that exits non-zero when it fails and that
# shares no file that it writes with another case. Each case runs in a
# subshell of its own, in the background, with its output in a log of
# its own: a case starts tens of processes, and a process starts slowly
# on Windows. Every case is waited for, and the failures are printed in
# the order of the list, each with its name and its log, so two runs
# print the same text.
#
# usage: run_cases <tag> <log directory> <case>...
#
# It returns 1 when a case failed. Call it as a plain command, never in
# a condition: bash ignores errexit in a subshell that a condition
# starts, so a case would go on after a failed step.
run_cases() {
  local tag="$1" log_dir="$2" name index failed=false
  shift 2
  local cases=("$@") pids=()

  for name in "${cases[@]}"; do
    ("$name") >"$log_dir/$name.log" 2>&1 &
    pids+=("$!")
  done

  for index in "${!cases[@]}"; do
    if ! wait "${pids[$index]}"; then
      failed=true
      printf '[%s] %s failed:\n' "$tag" "${cases[$index]}" >&2
      cat "$log_dir/${cases[$index]}.log" >&2
    fi
  done

  [[ "$failed" == false ]]
}
