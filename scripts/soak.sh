#!/usr/bin/env bash
# Soak verification (Tier S): hours of seeded file churn on both sides
# of a real `vapor` + `vapord` daemon, fault injection, and a model
# that checks after every phase that nothing was lost and both trees
# converged. Everything lives under `<repo>/.vapor/e2e/soak-<id>/`.
#
# The driver lives in `tools/soak` (crate `vapor-soak`); this wrapper
# only sets the project environment and forwards arguments.
#
# Usage:
#   ./scripts/soak.sh [run options]          run a soak (see `vapor-soak run --help`)
#   ./scripts/soak.sh --status <status.json> one-line status of a run
#   ./scripts/soak.sh --verify <sandbox>     re-run the oracle on a preserved sandbox
#   ./scripts/soak.sh --cells <list> [run options]
#                                            cells of the release gate by name,
#                                            all at the same time
#
# A cell is one combination of mode, load, faults, and throttle; the names
# are in `cell_arguments` below. A name with a number, `person:3`, is so
# many copies. Each copy takes the next seed after `--seed`, so no two of
# them are one soak. A soak waits most of its time, and ten cells side by
# side leave most of a machine free. One line for each cell ends the run,
# and one red or skipped cell makes it red.
#
# Run options: --duration 2h  --seed 7  --mode two-way|pull-only|push-only
# --load mixed|steady|trickle|coding|bulk|large  --faults none|crash|all|<list>
# --throttle static|walk  --daemon vapor-run|vapord  --cloud-image-mb 256
# --cloud-image-fs apfs|apfs-case-sensitive|exfat  --local-image-mb 1024
# --local-image-fs apfs|apfs-case-sensitive|exfat  --release  --keep
# --continue-on-violation  --converge-deadline 20m  --skip-build
# --provider filesystem|gdrive  --drive-prefix VaporSoak-  --least-cycles 1
#
# Short stories of a person on two devices: --load person, with
# --people 8 (side by side), --rounds 50, and --round 17 (one again).
#
# `--no-skip` is the wrapper's own and never reaches the driver: a host
# that cannot run the cell fails the run (exit 3) in place of a skip.
# ./scripts/release.sh passes it, so a leg that did not run fails the gate.
# With `--cells` a skip is always a failure.
#
# Google Drive mode (`--provider gdrive`) uses the dedicated test
# account. It reads the OAuth client and the sign-in of that account
# from the environment or from the gitignored `.env`, as
# `./scripts/e2e.sh --provider gdrive` does.
#
# Process doc: docs/development/soak-testing.md
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

export VAPOR_ENV="dev"
# The driver scopes the daemon to its own sandbox home; VAPOR_DIR from
# the invoking shell must never leak into it.
unset VAPOR_DIR

SOAK_BIN="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/debug/vapor-soak"
if [[ "$(uname -s 2>/dev/null || echo unknown)" == MINGW* || "$(uname -s 2>/dev/null || echo unknown)" == MSYS* ]]; then
  SOAK_BIN="$SOAK_BIN.exe"
fi

# The cells of the release gate. A machine that is too slow for one full cycle of
# phases checks less than its cell is for, so that is red. A person ends about ten
# rounds in 15 minutes, and three are the least.
cell_arguments() {
  case "$1" in
    two-way-mixed-all-faults)
      echo "--mode two-way --load mixed --faults all --throttle walk --cloud-image-mb 512 --least-cycles 1" ;;
    two-way-mixed-no-disk-full)
      echo "--mode two-way --load mixed --throttle walk --faults crash,crash-mid-transfer,freeze,pause-resume,config-reload,cloud-root-vanish,cloud-root-permissions,throttle-walk --least-cycles 1" ;;
    two-way-coding-crash) echo "--mode two-way --load coding --faults crash --least-cycles 1" ;;
    two-way-large-crash) echo "--mode two-way --load large --faults crash-mid-transfer,freeze --least-cycles 1" ;;
    pull-only-bulk) echo "--mode pull-only --load bulk --faults pause-resume,config-reload --least-cycles 1" ;;
    push-only-mixed) echo "--mode push-only --load mixed --faults crash,cloud-root-vanish --least-cycles 1" ;;
    person) echo "--load person --people 4 --least-cycles 3" ;;
    *) return 1 ;;
  esac
}

subcommand="run"
by_name=0
cells=""
args=()
skip_build=0
drive_mode=0
no_skip=0
previous=""
for arg in "$@"; do
  if [[ "$previous" == "--cells" ]]; then
    cells="$arg"
    previous=""
    continue
  fi
  case "$arg" in
    --cells) by_name=1 ;;
    --cells=*) by_name=1; cells="${arg#*=}" ;;
    --status) subcommand="status" ;;
    --verify) subcommand="verify" ;;
    --skip-build) skip_build=1; args+=("$arg") ;;
    --no-skip) no_skip=1 ;;
    --provider=gdrive) drive_mode=1; args+=("$arg") ;;
    gdrive)
      [[ "$previous" == "--provider" ]] && drive_mode=1
      args+=("$arg")
      ;;
    *) args+=("$arg") ;;
  esac
  previous="$arg"
done
# `status` and `verify` take no build flag; drop it for them.
if [[ "$subcommand" != "run" ]]; then
  filtered=()
  for arg in ${args[@]+"${args[@]}"}; do
    [[ "$arg" == "--skip-build" ]] || filtered+=("$arg")
  done
  args=(${filtered[@]+"${filtered[@]}"})
  skip_build=1
fi

# One line for each cell to run, with its name and its seed.
cell_runs=()
if [[ "$by_name" -eq 1 ]]; then
  # Each cell gets a seed of its own, so the first one is taken out here.
  seed=1
  rest=()
  previous=""
  for arg in ${args[@]+"${args[@]}"}; do
    if [[ "$previous" == "--seed" ]]; then
      seed="$arg"
      previous=""
      continue
    fi
    case "$arg" in
      --seed) seed="" ;;
      --seed=*) seed="${arg#*=}" ;;
      *) rest+=("$arg") ;;
    esac
    previous="$arg"
  done
  args=(${rest[@]+"${rest[@]}"})
  if [[ -z "$cells" || ! "$seed" =~ ^(0|[1-9][0-9]*)$ || "$subcommand" != "run" || "$drive_mode" -eq 1 ]]; then
    echo "[soak] --cells takes a list of cells, a number as --seed, and no other form of a run" >&2
    exit 2
  fi
  next="$seed"
  images=0
  IFS=, read -r -a names <<<"$cells"
  for cell in ${names[@]+"${names[@]}"}; do
    copies=1
    [[ "$cell" != *:* ]] || copies="${cell#*:}"
    if ! arguments="$(cell_arguments "${cell%%:*}")" || [[ ! "$copies" =~ ^[1-9][0-9]?$ ]]; then
      echo "[soak] no cell of the gate is named '$cell'" >&2
      exit 2
    fi
    [[ "$arguments" != *-image-mb* ]] || images=$((images + copies))
    # macOS can give the number of a disk that goes to one that comes. The
    # lock that keeps the two apart holds for one process.
    if [[ "$images" -gt 1 ]]; then
      echo "[soak] only one cell with a disk image runs at a time on a machine" >&2
      exit 2
    fi
    for ((copy = 0; copy < copies; copy++)); do
      cell_runs+=("${cell%%:*} $next")
      next=$((next + 1))
    done
  done
fi

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
# `--status` and `--verify` wait for no job: a person reads the status of
# a soak while that soak runs.
if [[ "$subcommand" == "run" ]]; then
  vapor_heavy_script "guest build" "${BASH_SOURCE[0]}" "$@"
fi

# The driver links the provider crate, which takes the Google Drive
# OAuth client from the build environment. Neither the driver nor the
# binaries under test are built with one: a run gets it at run time.
if [[ "$skip_build" -eq 0 || ! -x "$SOAK_BIN" ]]; then
  vapor_heavy build env -u VAPOR_GDRIVE_CLIENT_ID -u VAPOR_GDRIVE_CLIENT_SECRET \
    cargo build --quiet --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-soak
fi
# Cells next to each other share one build. Each cargo puts the programs into
# place again, also when nothing changed, and a cell that looks in that moment
# finds none.
if [[ ${#cell_runs[@]} -gt 0 && "$skip_build" -eq 0 ]]; then
  profile=()
  [[ " ${args[*]-} " != *" --release "* ]] || profile=(--release)
  vapor_heavy build env -u VAPOR_GDRIVE_CLIENT_ID -u VAPOR_GDRIVE_CLIENT_SECRET \
    cargo build --quiet ${profile[@]+"${profile[@]}"} --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-cli -p vapor-daemon
  args+=(--skip-build)
fi
[[ ${#cell_runs[@]} -eq 0 ]] || args+=(--side-by-side "${#cell_runs[@]}")

if [[ "$subcommand" == "run" && "$drive_mode" -eq 1 ]]; then
  # The OAuth client reaches the driver and the daemon in their
  # environment. The sign-in of the test account does not: the driver
  # reads it from `.env` itself and hands it to the sandbox on a pipe.
  # shellcheck source=scripts/dotenv.sh
  source "$ROOT_DIR/scripts/dotenv.sh"
  vapor_load_build_env "$ROOT_DIR"
  # The driver is a client of Google Drive here, and the provider crate
  # logs under the runtime directory of its process: a directory of the
  # harness, never the one of a real install.
  export VAPOR_DIR="$ROOT_DIR/.vapor/e2e/harness"
fi

if [[ ${#cell_runs[@]} -gt 0 ]]; then
  # Every line that a cell prints names the cell, here and in its log.
  one_cell() {
    local arguments
    read -r -a arguments <<<"$(cell_arguments "$1")"
    "$SOAK_BIN" --repo-root "$ROOT_DIR" run ${args[@]+"${args[@]}"} "${arguments[@]}" --seed "$2" 2>&1 \
      | while IFS= read -r line || [[ -n "$line" ]]; do printf '[%s %s] %s\n' "$1" "$2" "$line"; done
  }
  pids=()
  for run in "${cell_runs[@]}"; do
    # The two words of a line are the two arguments.
    # shellcheck disable=SC2086
    one_cell $run &
    pids+=("$!")
  done
  red=0
  results=()
  for index in "${!pids[@]}"; do
    status=0
    wait "${pids[$index]}" || status=$?
    word="passed"
    [[ "$status" -ne 3 ]] || word="FAILED: this host cannot run it"
    [[ "$status" -eq 0 || "$status" -eq 3 ]] || word="FAILED"
    [[ "$status" -eq 0 ]] || red=1
    results+=("[soak] ${cell_runs[$index]}: $word")
  done
  printf '%s\n' "${results[@]}"
  exit "$red"
fi

# Exit 3 from the driver names a host need the cell cannot do without
# (no native watcher on this OS, no Unix signals, a disk image on a Mac
# that is not a virtual machine).
# That is a skip, not a failure: the run is reported as skipped and the
# wrapper exits clean, the way the e2e harness treats a scenario whose
# need the host cannot meet. With `--no-skip` it stays a failure.
status=0
"$SOAK_BIN" --repo-root "$ROOT_DIR" "$subcommand" ${args[@]+"${args[@]}"} || status=$?
if [[ "$subcommand" == "run" && "$status" -eq 3 ]]; then
  if [[ "$no_skip" -eq 1 ]]; then
    echo "[soak] FAIL: this host cannot run the cell (reasons above), and --no-skip makes that a failure" >&2
    exit 3
  fi
  echo "[soak] skipped: this host cannot run the cell (reasons above)"
  exit 0
fi
exit "$status"
