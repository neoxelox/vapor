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
#
# Run options: --duration 2h  --seed 7  --mode two-way|pull-only|push-only
# --load mixed|steady|trickle|coding|bulk|large  --faults none|crash|all|<list>
# --throttle static|walk  --daemon vapor-run|vapord  --cloud-image-mb 256
# --cloud-image-fs apfs|apfs-case-sensitive|exfat  --local-image-mb 1024
# --local-image-fs apfs|apfs-case-sensitive|exfat  --release  --keep
# --continue-on-violation  --converge-deadline 20m  --skip-build
# --provider filesystem|gdrive  --drive-prefix VaporSoak-
#
# Short stories of a person on two devices: --load person, with
# --people 8 (side by side), --rounds 50, and --round 17 (one again).
#
# `--no-skip` is the wrapper's own and never reaches the driver: a host
# that cannot run the cell fails the run (exit 3) in place of a skip.
# The release gate passes it, so a leg that did not run fails the gate.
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

subcommand="run"
args=()
skip_build=0
drive_mode=0
no_skip=0
previous=""
for arg in "$@"; do
  case "$arg" in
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
