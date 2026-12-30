# shellcheck shell=bash
# Sourced by lint.sh and test.sh. Runs the parts of a step side by side:
# Rust, Swift, and the texts or the script tests share no build folder.
#
#   vapor_side_by_side <step> <part>...
#       Calls the function <step>_<part> for each part. Call it as a
#       plain command, never in a condition: there bash ignores a failed
#       step inside the function.
#
# A line says when a part ends and how long it took. Side by side, the
# output of a part goes to a log of its own, and the whole log of each
# part that failed comes at the end. The script then ends with status 1.
#
# On a machine with few cores the parts run one after the other, with
# their output as it comes. The runners of CI are such machines, with 3 or
# 4 cores, and one part uses them all.
VAPOR_CHAINS_MIN_CORES=8

vapor_runs_side_by_side() {
  case "$(uname -s 2>/dev/null || echo unknown)" in
    Darwin | Linux) [[ "$(getconf _NPROCESSORS_ONLN)" -ge "$VAPOR_CHAINS_MIN_CORES" ]] ;;
    *) return 1 ;;
  esac
}

vapor_side_by_side() {
  local step="$1" part index=0 status failed=() stopped="" logs="$VAPOR_DIR/logs"
  shift
  if [[ $# -lt 2 ]] || ! vapor_runs_side_by_side; then
    for part in "$@"; do
      SECONDS=0
      "${step}_$part"
      vapor_say_end 0 "$step" "$part"
    done
    return 0
  fi

  echo "[$step] side by side: $*. The logs are $logs/$step-<part>.log"
  VAPOR_CHAINS_GROUPS=()
  # Each part is a process group of its own, so a signal ends the compiler
  # and the tests of the part too, and not only its shell.
  # One that comes while the parts start waits until each is in the list.
  trap 'stopped=130' INT
  trap 'stopped=143' TERM
  trap 'stopped=129' HUP
  exec 4>&1
  set -m
  for part in "$@"; do
    [[ -z "$stopped" ]] || break
    (
      SECONDS=0
      # A part that a signal stopped did not pass, and says nothing. The signal can come
      # right after the first line here. It goes to each process of the part, and the one
      # that this shell waits for can end first.
      trap 'trap - EXIT; exit 143' TERM
      trap 'status=$?; [[ "$status" -eq 143 ]] || vapor_say_end "$status" "$step" "$part" >&4' EXIT
      # What a part leaves behind must not hold the output of the script.
      ("${step}_$part") 4>&-
    ) >"$logs/$step-$part.log" 2>&1 </dev/null &
    VAPOR_CHAINS_GROUPS+=("$!")
  done
  set +m
  trap 'vapor_end_chains 130' INT
  trap 'vapor_end_chains 143' TERM
  trap 'vapor_end_chains 129' HUP
  [[ -z "$stopped" ]] || vapor_end_chains "$stopped"

  for part in "$@"; do
    status=0
    wait "${VAPOR_CHAINS_GROUPS[$index]}" || status=$?
    [[ "$status" -eq 0 ]] || failed+=("$part")
    index=$((index + 1))
  done
  exec 4>&-
  trap - INT TERM HUP

  [[ ${#failed[@]} -gt 0 ]] || return 0
  for part in "${failed[@]}"; do
    echo "[$step] the log of $part:"
    cat "$logs/$step-$part.log"
  done
  echo "[$step] FAILED: ${failed[*]}" >&2
  exit 1
}

vapor_say_end() {
  if [[ "$1" -eq 0 ]]; then
    echo "[$2] $3 passed after $SECONDS s"
  else
    echo "[$2] $3 FAILED with status $1 after $SECONDS s"
  fi
}

# Ends every chain, and then the script with the status $1. The signal goes
# out again every two seconds: a shell that was just forked can lose the
# first one. The script ends after the last process, because its lane is
# free then.
vapor_end_chains() {
  local group rounds=0 alive=true
  trap '' INT TERM HUP
  while [[ "$alive" == true ]]; do
    alive=false
    for group in ${VAPOR_CHAINS_GROUPS[@]+"${VAPOR_CHAINS_GROUPS[@]}"}; do
      kill -0 -- "-$group" 2>/dev/null || continue
      alive=true
      [[ $((rounds % 20)) -ne 0 ]] || kill -TERM -- "-$group" 2>/dev/null || true
    done
    rounds=$((rounds + 1))
    [[ "$alive" == false ]] || sleep 0.1
  done
  wait
  exit "$1"
}
