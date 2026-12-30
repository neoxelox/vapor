#!/usr/bin/env bash
# Fuzz targets for the parsers that read input Vapor did not write: the
# ignore rules, an IPC frame, vapor.json, and the path of a filesystem
# event (tools/fuzz). Tier 1 replays their corpus on every run of
# ./scripts/test.sh. This script runs the long kinds of run:
#
#   ./scripts/fuzz.sh                   cargo-fuzz (libFuzzer) on each
#                                       target for the time of the gate;
#                                       needs the nightly toolchain and
#                                       the cargo-fuzz named below
#   ./scripts/fuzz.sh --seconds <n>     each target for n seconds
#   ./scripts/fuzz.sh --target <name>   one target: config_file,
#                                       event_path, git_files, ignore_rules,
#                                       ipc_frame
#   ./scripts/fuzz.sh --stable          the bounded run on stable: proptest
#                                       edits the corpus, 4 000 cases for
#                                       each target (--cases <n> changes it)
#   ./scripts/fuzz.sh --install         install that nightly and cargo-fuzz;
#                                       a GitHub-hosted runner only
#
# The perf gate (perf.yml) runs the cargo-fuzz leg. A finding is a file
# under .vapor/fuzz/artifacts/<target>/ (cargo-fuzz) or
# .vapor/fuzz/findings/<target>/ (--stable). It goes into
# tools/fuzz/corpus/<target>/ with its fix, and Tier 1 replays it from
# then on. A cargo-fuzz run that finds no fault leaves the corpus it
# grew, merged with the seeds and minimized, in
# .vapor/fuzz/minimized/<target>/.
# Document: docs/architecture/testing-strategy.md (Fuzz tests).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The toolchain and the cargo-fuzz of the cargo-fuzz leg. Nightly is for
# this leg only: every crate that ships builds on stable.
FUZZ_TOOLCHAIN="nightly-2026-11-28"
CARGO_FUZZ_VERSION="0.13.2"

GATE_SECONDS=300
# An input that takes longer is a fault: no parser may take time that
# grows without bound with what it reads.
TIMEOUT_SECONDS=10
STABLE_CASES=4000

FUZZ_DIR="$ROOT_DIR/tools/fuzz/libfuzzer"
SEED_DIR="$ROOT_DIR/tools/fuzz/corpus"
TARGETS=(config_file event_path git_files ignore_rules ipc_frame)

# The largest input of each target: bigger inputs explore no new code
# and slow every run down.
max_len() {
  case "$1" in
    config_file) echo 16384 ;;
    event_path) echo 4096 ;;
    git_files) echo 8192 ;;
    ignore_rules) echo 8192 ;;
    ipc_frame) echo 65536 ;;
  esac
}

# A release build of the daemon code logs where VAPOR_DIR says; without
# it, the log would go to the home directory.
export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
export VAPOR_LOG_LEVEL="${VAPOR_LOG_LEVEL:-error}"
WORK_DIR="$VAPOR_DIR/fuzz"

# A bad invocation exits 2, never 1: exit 1 says that a target failed.
needs_value() {
  if [[ $# -lt 2 || -z "$2" ]]; then
    echo "[fuzz] $1 needs a value" >&2
    exit 2
  fi
}

# The loop below uses the arguments up, and the job gets them again.
arguments=("$@")
mode="libfuzzer"
seconds="$GATE_SECONDS"
cases="$STABLE_CASES"
only=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --seconds) needs_value "$@"; seconds="$2"; shift 2 ;;
    --cases) needs_value "$@"; cases="$2"; shift 2 ;;
    --target) needs_value "$@"; only="$2"; shift 2 ;;
    --stable) mode="stable"; shift ;;
    --install) mode="install"; shift ;;
    *) echo "[fuzz] unknown argument: $1" >&2; exit 2 ;;
  esac
done

for number in "$seconds" "$cases"; do
  if [[ ! "$number" =~ ^[1-9][0-9]*$ ]]; then
    echo "[fuzz] --seconds and --cases take a number from 1 up, and got: $number" >&2
    exit 2
  fi
done
if [[ -n "$only" ]]; then
  if [[ ! " ${TARGETS[*]} " == *" $only "* ]]; then
    echo "[fuzz] no target is named $only; the targets: ${TARGETS[*]}" >&2
    exit 2
  fi
  TARGETS=("$only")
fi

# Whether rustup already has the toolchain. Asked before any call names
# it: `cargo +<toolchain>` makes rustup install a toolchain it lacks.
has_fuzz_toolchain() {
  command -v rustup >/dev/null 2>&1 \
    && grep -q "^${FUZZ_TOOLCHAIN}-" <<<"$(rustup toolchain list 2>/dev/null)"
}

has_cargo_fuzz() {
  command -v cargo-fuzz >/dev/null 2>&1 \
    && [[ "$(cargo-fuzz --version 2>/dev/null)" == "cargo-fuzz $CARGO_FUZZ_VERSION" ]]
}

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"

if [[ "$mode" == "install" ]]; then
  # Only a runner that is thrown away after the job gets a toolchain
  # from this script. GitHub sets RUNNER_ENVIRONMENT to github-hosted on
  # its own runners and to self-hosted on any other; GITHUB_ACTIONS is
  # true on both.
  if [[ "${GITHUB_ACTIONS:-}" != "true" || "${RUNNER_ENVIRONMENT:-}" != "github-hosted" ]]; then
    echo "[fuzz] --install adds a toolchain, which this script does only on a GitHub-hosted runner (GITHUB_ACTIONS=true and RUNNER_ENVIRONMENT=github-hosted)" >&2
    exit 2
  fi
  rustup toolchain install "$FUZZ_TOOLCHAIN" --profile minimal
  if ! has_cargo_fuzz; then
    vapor_heavy build cargo install cargo-fuzz --version "=$CARGO_FUZZ_VERSION" --locked
  fi
  echo "[fuzz] $FUZZ_TOOLCHAIN and cargo-fuzz $CARGO_FUZZ_VERSION are installed"
  exit 0
fi

if [[ "$mode" == "libfuzzer" ]] && { ! has_fuzz_toolchain || ! has_cargo_fuzz; }; then
  echo "[fuzz] cargo-fuzz needs the toolchain $FUZZ_TOOLCHAIN and cargo-fuzz $CARGO_FUZZ_VERSION; this host lacks one of them, and this script installs neither here."
  echo "[fuzz] The perf gate runs this leg on a GitHub-hosted runner (perf.yml). On this host, run the bounded run on stable: ./scripts/fuzz.sh --stable"
  exit 3
fi

vapor_heavy_script build "${BASH_SOURCE[0]}" ${arguments[@]+"${arguments[@]}"}

if [[ "$mode" == "stable" ]]; then
  filters=()
  for target in "${TARGETS[@]}"; do
    filters+=("${target}_survives_edits_of_its_corpus")
  done
  echo "[fuzz] the bounded run on stable: $cases cases for each of ${TARGETS[*]}"
  PROPTEST_CASES="$cases" cargo test --manifest-path "$ROOT_DIR/Cargo.toml" \
    -p vapor-fuzz --test mutate --release -- --ignored --exact --nocapture \
    --test-threads=1 "${filters[@]}"
  exit 0
fi

# The crate is outside the workspace. The workspace's lock makes it
# build the versions of every crate that ship; cargo adds only the
# crates of libFuzzer.
cp "$ROOT_DIR/Cargo.lock" "$FUZZ_DIR/Cargo.lock"
echo "[fuzz] building the targets with $FUZZ_TOOLCHAIN"
cargo "+$FUZZ_TOOLCHAIN" fuzz build --fuzz-dir "$FUZZ_DIR"

# A target directory in memory, where the host has one: the targets make
# a temporary directory for each input.
run_tmp="${TMPDIR:-/tmp}"
if [[ -d /dev/shm && -w /dev/shm ]]; then
  run_tmp="/dev/shm"
fi

failed=()
for target in "${TARGETS[@]}"; do
  # New inputs go to a corpus outside the tree; the one in the tree
  # holds the seeds and every input that once found a fault.
  grown="$WORK_DIR/corpus/$target"
  artifacts="$WORK_DIR/artifacts/$target"
  log="$WORK_DIR/$target.log"
  mkdir -p "$grown" "$artifacts"
  echo "[fuzz] $target: ${seconds}s"
  status=0
  TMPDIR="$run_tmp" cargo "+$FUZZ_TOOLCHAIN" fuzz run --fuzz-dir "$FUZZ_DIR" "$target" \
    "$grown" "$SEED_DIR/$target" -- \
    -max_total_time="$seconds" -timeout="$TIMEOUT_SECONDS" -max_len="$(max_len "$target")" \
    -artifact_prefix="$artifacts/" -print_final_stats=1 >"$log" 2>&1 || status=$?
  runs="$(sed -n 's/^stat::number_of_executed_units: *//p' "$log" | tail -n 1)"
  if [[ "$status" -eq 0 ]]; then
    echo "[fuzz] $target: ${runs:-?} runs, no fault"
    # Each input once, and only those that reach code no other input
    # reaches stay.
    minimized="$WORK_DIR/minimized/$target"
    rm -rf "$minimized"
    mkdir -p "$minimized"
    TMPDIR="$run_tmp" cargo "+$FUZZ_TOOLCHAIN" fuzz run --fuzz-dir "$FUZZ_DIR" "$target" \
      "$minimized" "$SEED_DIR/$target" "$grown" -- \
      -merge=1 -timeout="$TIMEOUT_SECONDS" -max_len="$(max_len "$target")" \
      >"$WORK_DIR/$target.minimize.log" 2>&1 || {
      echo "[fuzz] FAIL $target: the merge of its corpus failed; the output is in $WORK_DIR/$target.minimize.log"
      failed+=("$target")
      continue
    }
    echo "[fuzz] $target: $(find "$minimized" -type f | wc -l | tr -d ' ') inputs in the minimized corpus"
  else
    echo "[fuzz] FAIL $target (exit $status) after ${runs:-?} runs; the input is in $artifacts, the output in $log"
    tail -n 40 "$log"
    failed+=("$target")
  fi
done

if [[ "${#failed[@]}" -gt 0 ]]; then
  echo "[fuzz] faults in: ${failed[*]}. Copy each input into tools/fuzz/corpus/<target>/ with its fix."
  exit 1
fi
echo "[fuzz] every target ran ${seconds}s with no fault"
