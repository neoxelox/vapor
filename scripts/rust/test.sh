#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
mkdir -p "$VAPOR_DIR/logs" "$VAPOR_DIR/state"

# usage: test.sh [build | run [<crate>...] [-- <name>...]] [--daemon | --daemon-rest | --others]
#   build  compile the tests and run none
#   run    run the tests (compiles what is missing), or only those of the
#          crates, or only those with one of the names in theirs
#   (none) both, in one step
#   --daemon, --daemon-rest, --others
#          the three parts, for more than one machine or step. --daemon has the
#          tests of the daemon without those that REST_OF_THE_DAEMON names,
#          --daemon-rest has the named ones, and --others the tests of every
#          other crate. Cargo compiles only the crates of the part, with a set
#          of features that can differ from the one of the workspace. A part
#          is whole: it takes no crate and no name.
MODE="${1:-all}"
case "$MODE" in
  build | run | all) ;;
  *)
    echo "usage: $0 [build | run [<crate>...] [-- <name>...]] [--daemon | --daemon-rest | --others]" >&2
    exit 2
    ;;
esac

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"

"$ROOT_DIR/scripts/version.sh" check-sync >/dev/null

MANIFEST="$ROOT_DIR/Cargo.toml"

# The tests of the daemon that have a step alone, so that no step comes near its
# limit on a slow machine. On Windows this step is in the job of the other crates,
# and the tests of the two jobs take about the same time (docs/ci/overview.md).
# Each name is a part of the full name of tests. One step runs what the names
# match, and the other one leaves it out, so each test is in one of the two,
# whatever the list holds.
REST_OF_THE_DAEMON=(
  runtime::cloud_rename_tests::drive_model::
  runtime::cloud_rename_tests::put_back::
  runtime::cloud_rename_tests::rule_orders::
  runtime::tests::repository_orders::
)

crates=()
names=()
half=()
runner=()
if [[ " ${*:2} " =~ " --"(daemon|daemon-rest|others)" " ]] && [[ $# -gt 2 ]]; then
  echo "$0: $2 takes no other argument, because a part is whole" >&2
  exit 2
fi
for argument in "${@:2}"; do
  if [[ "$argument" == "--" || ${#names[@]} -gt 0 ]]; then
    names+=("$argument")
  elif [[ "$argument" == --daemon ]]; then
    half=(--package vapor-daemon)
    names=(--)
    for name in ${REST_OF_THE_DAEMON[@]+"${REST_OF_THE_DAEMON[@]}"}; do names+=(--skip "$name"); done
  elif [[ "$argument" == --daemon-rest ]]; then
    half=(--package vapor-daemon)
    # With no name a test program runs everything. Every name has the empty one
    # in it, so that one leaves out all.
    names=(-- ${REST_OF_THE_DAEMON[@]+"${REST_OF_THE_DAEMON[@]}"})
    [[ ${#names[@]} -gt 1 ]] || names+=(--skip "")
  elif [[ "$argument" == --others ]]; then
    half=(--workspace --exclude vapor-daemon)
  else
    crates+=("$argument")
  fi
done
if [[ ${#crates[@]} -gt 0 ]]; then
  # As a list in the form of TOML, so a path with a space is one word.
  list="'bash', '$ROOT_DIR/scripts/rust/only.sh'"
  for crate in "${crates[@]}"; do list+=", '$crate'"; done
  runner=(--config "target.'cfg(all())'.runner=[$list, '--']")
fi

if [[ "$MODE" == "build" ]]; then
  echo "[rust-test] cargo test --no-run for ${MANIFEST}"
  cargo test --manifest-path "$MANIFEST" ${half[@]+"${half[@]}"} --all-targets --all-features --no-run
  exit 0
fi

# Thousands of tests share one log file. Each line costs a write and a turn at
# the file, and nobody reads them: a red test prints what it knows.
export VAPOR_LOG_LEVEL="${VAPOR_LOG_LEVEL:-warning}"

echo "[rust-test] cargo test for ${*:2}${2:+ in }${MANIFEST}"
# --no-fail-fast: keep running the remaining crates after one fails, so a
# single red crate cannot hide failures in the crates tested after it.
cargo test --manifest-path "$MANIFEST" ${half[@]+"${half[@]}"} ${runner[@]+"${runner[@]}"} --all-targets --all-features --no-fail-fast ${names[@]+"${names[@]}"}
