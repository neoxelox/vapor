#!/usr/bin/env bash
# End-to-end verification (Tier E2E): builds the `vapor-e2e` harness
# and the product binaries, then drives the real `vapor` + `vapord`
# black-box inside a disposable sandbox under `<repo>/.vapor/e2e/`.
#
# The harness itself lives in `tools/e2e` (crate `vapor-e2e`); this
# wrapper only sets the project environment and forwards arguments.
#
# Usage:
#   ./scripts/e2e.sh [run options]        run the scenario suite
#   ./scripts/e2e.sh --sandbox            provision a manual sandbox
#   ./scripts/e2e.sh --sandbox-stop       stop and remove manual sandboxes
#   ./scripts/e2e.sh --list               list scenarios
#   ./scripts/e2e.sh --drive-check        can Google Drive mode run here?
#   ./scripts/e2e.sh --drive-sign-in      renew the sign-in of the test account
#   ./scripts/e2e.sh -- <subcommand> ...  any other vapor-e2e subcommand
#
# Run options (see `vapor-e2e run --help`): --only S16,S23  --keep
# --skip-build  --full  --provider filesystem|gdrive  --daemon
# vapor-run|vapord  --json <path>
#
# Google Drive mode (`--provider gdrive`, `--drive-check`) uses the
# dedicated test account. It reads the OAuth client and the sign-in of
# that account from the environment or from the gitignored `.env`.
#
# Process doc: docs/development/e2e-verification.md
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

export VAPOR_ENV="dev"
# The harness scopes every daemon to its own sandbox home; VAPOR_DIR
# from the invoking shell must never leak into a scenario.
unset VAPOR_DIR

E2E_BIN="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/debug/vapor-e2e"
if [[ "$(uname -s 2>/dev/null || echo unknown)" == MINGW* || "$(uname -s 2>/dev/null || echo unknown)" == MSYS* ]]; then
  E2E_BIN="$E2E_BIN.exe"
fi

subcommand="run"
args=()
skip_harness_build=0
verbatim=0
drive_mode=0
full=0
# How many scenarios the run names, and how many of them are no more work
# for the machine than a build.
named=0
MOST_NEXT_TO_A_BUILD=10
previous=""
for arg in "$@"; do
  # Everything after `--` belongs to the harness as written. Google
  # Drive mode is still seen there, because it needs the setup below.
  if [[ "$verbatim" -eq 1 ]]; then
    case "$arg" in
      --provider=gdrive | drive-check | drive-sign-in) drive_mode=1 ;;
      gdrive) [[ "$previous" == "--provider" ]] && drive_mode=1 ;;
    esac
    previous="$arg"
    args+=("$arg")
    continue
  fi
  case "$arg" in
    --sandbox) subcommand="sandbox" ;;
    --sandbox-stop) subcommand="sandbox-stop" ;;
    --list) subcommand="list" ;;
    --providers) subcommand="providers" ;;
    --drive-check) subcommand="drive-check"; drive_mode=1 ;;
    --drive-sign-in) subcommand="drive-sign-in"; drive_mode=1 ;;
    --skip-build) skip_harness_build=1; args+=("$arg") ;;
    --full) full=1; args+=("$arg") ;;
    --) subcommand=""; verbatim=1 ;;
    --provider=gdrive) drive_mode=1; args+=("$arg") ;;
    gdrive)
      [[ "$previous" == "--provider" ]] && drive_mode=1
      args+=("$arg")
      ;;
    *) args+=("$arg") ;;
  esac
  if [[ "$previous" == "--only" || "$arg" == --only=* ]]; then
    commas="${arg//[!,]/}"
    named=$((named + 1 + ${#commas}))
  fi
  previous="$arg"
done

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
case "$subcommand" in
  # The harness that is there stops a sandbox. A person who stops one
  # does not wait for the job of another checkout.
  sandbox-stop) skip_harness_build=1 ;;
  # These read, or wait for a person in the browser. Only the build of
  # the harness is a job.
  list | providers | drive-check | drive-sign-in) ;;
  *)
    lanes="guest build"
    # A run against Google Drive waits for the network, and a few scenarios
    # wait for the timers of their daemons: both leave the processor free. As
    # a build job such a run still keeps its programs: two build jobs of one
    # checkout never run together.
    if [[ "$subcommand" == run && "$full" -eq 0 ]] &&
      [[ "$drive_mode" -eq 1 || ("$named" -gt 0 && "$named" -le "$MOST_NEXT_TO_A_BUILD") ]]; then
      lanes=build
    fi
    vapor_heavy_script "$lanes" "${BASH_SOURCE[0]}" "$@"
    ;;
esac

# The harness links the provider crate, which takes the Google Drive
# OAuth client from the build environment. Neither the harness nor the
# binaries under test are built with one: a run gets it at run time.
if [[ "$skip_harness_build" -eq 0 || ! -x "$E2E_BIN" ]]; then
  vapor_heavy build env -u VAPOR_GDRIVE_CLIENT_ID -u VAPOR_GDRIVE_CLIENT_SECRET \
    cargo build --quiet --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-e2e
fi

if [[ "$drive_mode" -eq 1 ]]; then
  # The OAuth client reaches the harness and the daemons it starts in
  # their environment. The sign-in of the test account does not: the
  # harness reads it from `.env` itself and hands it to a sandbox on a
  # pipe, so it is in no environment and on no command line.
  # shellcheck source=scripts/dotenv.sh
  source "$ROOT_DIR/scripts/dotenv.sh"
  vapor_load_build_env "$ROOT_DIR"
  # The harness is a client of Google Drive here, and the provider
  # crate logs under the runtime directory of its process. That is a
  # directory of the harness, never the one of a real install.
  export VAPOR_DIR="$ROOT_DIR/.vapor/e2e/harness"
fi

# What an exFAT or FAT32 card does with the renames of Vapor differs from
# one version of macOS to the next. The guests of Tier VM have one
# version and the runners another, so the tests with real cards run on
# both. On a Mac that is not a virtual one they do not start, and the
# harness refuses --full there.
if [[ "$subcommand" == "run" && "$full" -eq 1 && "$(uname -s)" == "Darwin" &&
  "$(sysctl -n kern.hv_vmm_present 2>/dev/null)" == "1" ]]; then
  cards_log="$ROOT_DIR/.vapor/cards.log"
  mkdir -p "${cards_log%/*}"
  cards=0
  VAPOR_DIR="$ROOT_DIR/.vapor" vapor_heavy build \
    env -u VAPOR_GDRIVE_CLIENT_ID -u VAPOR_GDRIVE_CLIENT_SECRET \
    cargo test --quiet --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-platform --lib -- \
    --ignored --nocapture --test-threads=1 on_a_card 2>&1 | tee "$cards_log" || cards=1
  # A filter that matches no test is green too.
  grep -q "^test result: ok\. [1-9]" "$cards_log" || cards=1
  if [[ "$cards" -ne 0 ]]; then
    "$E2E_BIN" --repo-root "$ROOT_DIR" "$subcommand" ${args[@]+"${args[@]}"} || true
    echo "e2e: the tests with real cards failed (above)" >&2
    exit 1
  fi
fi

if [[ -n "$subcommand" ]]; then
  exec "$E2E_BIN" --repo-root "$ROOT_DIR" "$subcommand" ${args[@]+"${args[@]}"}
fi
