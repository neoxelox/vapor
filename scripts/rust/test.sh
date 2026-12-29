#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
mkdir -p "$VAPOR_DIR/logs" "$VAPOR_DIR/state"

# usage: test.sh [build | run [<crate>...] [-- <name>...]] [--daemon | --others]
#   build  compile the tests and run none
#   run    run the tests (compiles what is missing), or only those of the
#          crates, or only those with one of the names in theirs
#   (none) both, in one step
#   --daemon, --others
#          the tests of the daemon, or those of every other crate. Cargo
#          compiles only that half, with a set of features that can differ
#          from the one of the workspace: for a machine that runs one half.
MODE="${1:-all}"
case "$MODE" in
  build | run | all) ;;
  *)
    echo "usage: $0 [build | run [<crate>...] [-- <name>...]] [--daemon | --others]" >&2
    exit 2
    ;;
esac

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"

"$ROOT_DIR/scripts/version.sh" check-sync >/dev/null

MANIFEST="$ROOT_DIR/Cargo.toml"

crates=()
names=()
half=()
for argument in "${@:2}"; do
  if [[ "$argument" == "--" || ${#names[@]} -gt 0 ]]; then
    names+=("$argument")
  elif [[ "$argument" == --daemon ]]; then
    half=(--package vapor-daemon)
  elif [[ "$argument" == --others ]]; then
    half=(--workspace --exclude vapor-daemon)
  else
    crates+=("$argument")
  fi
done
runner=()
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
