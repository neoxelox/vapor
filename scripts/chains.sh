# shellcheck shell=bash
# Sourced by lint.sh and test.sh. Runs the parts of a step side by side:
# Rust, Swift, and the texts or the script tests share no build folder.
#
#   vapor_side_by_side <step> [+]<part>...
#       Calls the function <step>_<part> for each part. Call it as a
#       plain command, never in a condition: there bash ignores a failed
#       step inside the function.
#
# Side by side, the output of a part goes to a log of its own. A line
# says when a part ends and how long it took, and the whole log of each
# part that failed comes at the end. The script then ends with status 1.
#
# On a machine with few cores the parts run one after the other, with
# their output as it comes, because the tests of Rust and of Swift use
# all cores. The runners of CI are such machines, with 3 or 4 cores. Only
# a part with a `+` before its name runs next to them there: one that
# mostly waits. Its whole output comes after theirs, also when it passed,
# so the log of a CI job holds everything.
VAPOR_CHAINS_MIN_CORES=8

vapor_starts_groups() {
  case "$(uname -s 2>/dev/null || echo unknown)" in
    Darwin | Linux) return 0 ;;
    *) return 1 ;;
  esac
}

vapor_runs_side_by_side() {
  vapor_starts_groups && [[ "$(getconf _NPROCESSORS_ONLN)" -ge "$VAPOR_CHAINS_MIN_CORES" ]]
}

vapor_side_by_side() {
  local step="$1" part chain index status names logs="$VAPOR_DIR/logs"
  local chains=() failed=() in_order="" live=false
  shift
  # A chain is what runs in order: some names of parts in one string.
  if vapor_runs_side_by_side; then
    for part in "$@"; do chains+=("${part#+}"); done
  elif vapor_starts_groups; then
    for part in "$@"; do
      [[ "$part" == +* ]] || in_order+="${in_order:+ }$part"
    done
    if [[ -n "$in_order" ]]; then
      chains+=("$in_order")
      live=true
    fi
    for part in "$@"; do
      [[ "$part" != +* ]] || chains+=("${part#+}")
    done
  elif [[ $# -gt 0 ]]; then
    in_order="$*"
    chains=("${in_order//+/}")
  fi

  if [[ ${#chains[@]} -lt 2 ]]; then
    for part in ${chains[0]:-}; do
      SECONDS=0
      "${step}_$part"
      vapor_say_end 0 "$step" "$part"
    done
    return 0
  fi

  names="$(printf ', %s' "${chains[@]}")"
  echo "[$step] side by side: ${names#, }. The logs are $logs/$step-<part>.log"
  VAPOR_CHAINS_GROUPS=()
  : >"$logs/$step.failed"
  # Each chain is a process group of its own, so a signal ends the compiler
  # and the tests of a part too, and not only its shell.
  # One that comes while the chains start waits until each is in the list.
  local stopped=""
  trap 'stopped=130' INT
  trap 'stopped=143' TERM
  trap 'stopped=129' HUP
  exec 4>&1
  set -m
  for chain in "${chains[@]}"; do
    if [[ "$live" == true && "$chain" == "$in_order" ]]; then
      (vapor_run_chain "$step" "$chain" "$logs/$step.failed") 2>&1 </dev/null &
    else
      (vapor_run_chain "$step" "$chain" "$logs/$step.failed") >"$logs/$step-$chain.log" 2>&1 </dev/null &
    fi
    VAPOR_CHAINS_GROUPS+=("$!")
  done
  set +m
  trap 'vapor_end_chains 130' INT
  trap 'vapor_end_chains 143' TERM
  trap 'vapor_end_chains 129' HUP
  [[ -z "$stopped" ]] || vapor_end_chains "$stopped"

  index=0
  for chain in "${chains[@]}"; do
    status=0
    if [[ "$live" == true && "$chain" != "$in_order" ]]; then
      echo "[$step] the output of $chain:"
      vapor_follow "${VAPOR_CHAINS_GROUPS[$index]}" "$logs/$step-$chain.log"
    fi
    wait "${VAPOR_CHAINS_GROUPS[$index]}" || status=$?
    [[ "$status" -eq 0 ]] || failed+=("$chain")
    index=$((index + 1))
  done
  exec 4>&-
  trap - INT TERM HUP

  [[ ${#failed[@]} -gt 0 ]] || return 0
  if [[ "$live" == false ]]; then
    for chain in "${failed[@]}"; do
      echo "[$step] the log of $chain:"
      cat "$logs/$step-$chain.log"
    done
  fi
  # A chain that was killed wrote no name.
  names="$(tr '\n' ' ' <"$logs/$step.failed")"
  names="${names% }"
  echo "[$step] FAILED: ${names:-${failed[*]}}" >&2
  exit 1
}

# The parts of one chain, one after the other: <step> <parts> <file that
# gets the name of a part that failed>. It runs in a shell of its own. The
# names are not local, because the trap needs them after the function.
vapor_run_chain() {
  VAPOR_STEP="$1" VAPOR_PART="" VAPOR_FAILED_FILE="$3"
  trap 'vapor_say_end "$?" "$VAPOR_STEP" "$VAPOR_PART" >&4; echo "$VAPOR_PART" >>"$VAPOR_FAILED_FILE"' EXIT
  # A part that a signal stopped did not pass, and says nothing.
  trap 'trap - EXIT; exit 143' TERM
  for VAPOR_PART in $2; do
    SECONDS=0
    # What a part leaves behind must not hold the output of the script.
    ("${VAPOR_STEP}_$VAPOR_PART") 4>&-
    vapor_say_end 0 "$VAPOR_STEP" "$VAPOR_PART" >&4
  done
  trap - EXIT
}

# Prints a log as it grows, until the process <pid> ended: a test that
# never ends is in the output of CI then.
vapor_follow() {
  local pid="$1" log="$2" shown=0 running=true
  while [[ "$running" == true ]]; do
    kill -0 "$pid" 2>/dev/null || running=false
    tail -c "+$((shown + 1))" "$log" >"$log.new"
    cat "$log.new"
    shown=$((shown + $(wc -c <"$log.new")))
    [[ "$running" == false ]] || sleep 1
  done
  rm -f "$log.new"
}

vapor_say_end() {
  if [[ "$1" -eq 0 ]]; then
    echo "[$2] $3 passed after $SECONDS s"
  else
    echo "[$2] $3 FAILED with status $1 after $SECONDS s"
  fi
}

vapor_end_chains() {
  local group
  trap '' INT TERM HUP
  for group in ${VAPOR_CHAINS_GROUPS[@]+"${VAPOR_CHAINS_GROUPS[@]}"}; do
    kill -TERM -- "-$group" 2>/dev/null || true
  done
  wait
  # A process can take a moment to end after its shell. The script ends
  # after the last one, because its lane is free then.
  for group in ${VAPOR_CHAINS_GROUPS[@]+"${VAPOR_CHAINS_GROUPS[@]}"}; do
    while kill -0 -- "-$group" 2>/dev/null; do sleep 0.1; done
  done
  exit "$1"
}
