#!/usr/bin/env bash
# Virtual machine verification (Tier VM): builds the installer, then
# installs it in a macOS guest made with Tart and acts on the app as a
# user does. A run writes its screenshots and its report under
# `<repo>/.vapor/vm/`, and deletes every guest it made.
#
# The harness lives in `tools/vm` (crate `vapor-vm`) and the driver
# that works inside a guest in `tools/vm/driver`; this wrapper builds
# both and forwards arguments.
#
# Usage:
#   ./scripts/vm.sh [run options]   run the scenario suite
#   ./scripts/vm.sh --e2e           run each scenario of Tier E2E that no
#                                   contributor's Mac runs, in a guest: it
#                                   attaches a disk image or installs a
#                                   real job. --only S95,R01 names some.
#                                   It builds no installer
#   ./scripts/vm.sh --drive         run the scenarios against Google
#                                   Drive, in a guest with a route to the
#                                   Internet and the dedicated test
#                                   account. The sign-in of that account
#                                   ends after 7 days: with none, or with
#                                   one that is over, no guest starts
#   ./scripts/vm.sh --setup         download the installers of the published
#                                   versions and pull the guest image (one
#                                   time, 36 GB)
#   ./scripts/vm.sh --setup --installers  the installers only, for the
#                                   scenarios of an update
#   ./scripts/vm.sh --guest         start a guest for manual work
#   ./scripts/vm.sh --guest --window  the same, with its screen in a
#                                   window, for a person to use by hand
#   ./scripts/vm.sh --guest --second  the same, in the place of the
#                                   fresh guests, for a long session
#   ./scripts/vm.sh --guest --internet  the same, with a route to the
#                                   Internet, for what needs it, such
#                                   as a real cloud provider
#   ./scripts/vm.sh --guest-stop    stop and delete every guest of this
#                                   checkout: manual, kept, or left over
#   ./scripts/vm.sh --build-only    build what a run needs, and start no
#                                   guest; also with --e2e or --guest
#   ./scripts/vm.sh --list          list scenarios
#   ./scripts/vm.sh --clean         delete this checkout's guests, and
#                                   the prepared guests unless another
#                                   checkout needs them; the image stays
#
#   ./scripts/vm.sh --help          print this text
#
# Run options (see `vapor-vm run --help`): --only V01,V10  --look  --keep
# --video  --skip-build  --json <path>  --wait <seconds>
# --previous <installer>  --seed <number>
#
# `--look` runs the few scenarios that show each page, the menu, the setup,
# and the questions. It is for a change of the look and of nothing else:
# the whole suite runs before a release.
#
# The scenarios of an update start from the published versions, whose
# installers `--setup --installers` downloads. None updates from the version
# that the build itself has. With no installer or no other version left,
# they are a skip.
# `--previous` gives another older build to the scenarios of a rollback.
# `--seed` repeats the steps of a scenario that draws them.
#
# `--drive` reads the OAuth client and the sign-in of the test account
# from the environment or from the gitignored `.env`, as Google Drive mode
# of ./scripts/e2e.sh does. Renew the sign-in with
# ./scripts/e2e.sh --drive-sign-in. A normal run never uses the account.
#
# A Mac has two places for guests, and every checkout shares them. A
# run or a `--guest` that finds its place taken waits in a queue;
# `--wait` says for how long behind a guest that no run owns.
#
# Needs a Mac with Apple silicon, macOS 27, and Tart, which the
# contributor installs by hand. This script never runs Homebrew.
#
# Process doc: docs/development/vm-verification.md
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The usage text is the comment at the top of this file. It prints on
# any host.
for arg in "$@"; do
  if [[ "$arg" == "-h" || "$arg" == "--help" ]]; then
    awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"
    exit 0
  fi
done

if [[ "$(uname -s 2>/dev/null || echo unknown)" != "Darwin" || "$(uname -m)" != "arm64" ]]; then
  echo "[vm] Tier VM runs macOS guests, which needs a Mac with Apple silicon."
  exit 2
fi

VM_ROOT="$ROOT_DIR/.vapor/vm"
VM_BIN="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/debug/vapor-vm"

subcommand="run"
args=()
skip_build=0
build_only=0
drive=0
installers=0
for arg in "$@"; do
  case "$arg" in
    --setup) subcommand="setup" ;;
    --e2e) subcommand="e2e" ;;
    --guest) subcommand="guest" ;;
    --guest-stop) subcommand="guest-stop" ;;
    --list) subcommand="list" ;;
    --clean) subcommand="clean" ;;
    --skip-build) skip_build=1 ;;
    --build-only) build_only=1 ;;
    --drive)
      drive=1
      args+=("$arg")
      ;;
    --installers)
      installers=1
      args+=("$arg")
      ;;
    *) args+=("$arg") ;;
  esac
done

# What a run against Google Drive needs in its environment. Only after the
# builds, because the harness is built with no client. It reads the
# sign-in from `.env` itself and hands it to the guest on a pipe, so it is
# in no environment and on no command line.
drive_environment() {
  # shellcheck source=scripts/dotenv.sh
  source "$ROOT_DIR/scripts/dotenv.sh"
  vapor_load_build_env "$ROOT_DIR"
  # The harness is a client of Google Drive here, and the provider crate
  # logs under the runtime directory of its process. That is a directory
  # of the harness, never the one of a real install.
  export VAPOR_ENV="dev" VAPOR_DIR="$ROOT_DIR/.vapor/e2e/harness"
}

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
case "$subcommand" in
  run | e2e | guest | setup)
    # A download of installers starts no guest.
    if [[ "$build_only" -eq 0 && "$installers" -eq 0 ]]; then
      # Two jobs, one after the other: every build, then the run. So no
      # guest run waits for a build while it keeps the lane of the guests.
      # A manual guest stays up after its command ended.
      "$BASH" "${BASH_SOURCE[0]}" --build-only "$@"
      if [[ "$drive" -eq 1 ]]; then
        drive_environment
      fi
      vapor_heavy_exec guest \
        "$VM_BIN" --repo-root "$ROOT_DIR" "$subcommand" ${args[@]+"${args[@]}"}
    fi
    vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"
    ;;
esac

mkdir -p "$VM_ROOT"
# A run can wait for the place of a manual guest. So the commands that
# stop a guest use the harness that is there, and wait for no job.
if [[ ("$subcommand" != "guest-stop" && "$subcommand" != "clean") || ! -x "$VM_BIN" ]]; then
  # The harness links the provider crate, which takes the Google Drive
  # OAuth client from the build environment. It is built with none.
  vapor_heavy build \
    env -u VAPOR_GDRIVE_CLIENT_ID -u VAPOR_GDRIVE_CLIENT_SECRET \
    cargo build --quiet --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-vm
fi
# The harness reads the options before anything else is built, so an
# option that it does not know ends here and starts nothing.
"$VM_BIN" --repo-root "$ROOT_DIR" --check-options "$subcommand" ${args[@]+"${args[@]}"}

build_driver() {
  vapor_heavy build \
    swift build --quiet -c release \
    --package-path "$ROOT_DIR/tools/vm/driver" \
    --scratch-path "$VM_ROOT/driver-build"
}

# The e2e harness runs inside a guest. It refuses binaries with a
# built-in Google Drive client, so these are built without one, as
# `scripts/e2e.sh` builds them.
build_e2e() {
  vapor_heavy build \
    env -u VAPOR_GDRIVE_CLIENT_ID -u VAPOR_GDRIVE_CLIENT_SECRET \
    cargo build --quiet --manifest-path "$ROOT_DIR/Cargo.toml" \
    -p vapor-e2e -p vapor-cli -p vapor-daemon
}

case "$subcommand" in
  setup)
    if [[ "$installers" -eq 0 ]]; then
      build_driver
    fi
    ;;
  e2e)
    if [[ "$skip_build" -eq 0 ]]; then
      build_e2e
    fi
    build_driver
    ;;
  run | guest)
    if [[ "$skip_build" -eq 0 ]]; then
      echo "[vm] building the installer (./scripts/build.sh package)"
      "$ROOT_DIR/scripts/build.sh" package >"$VM_ROOT/build.log" 2>&1 || {
        tail -n 40 "$VM_ROOT/build.log"
        echo "[vm] the installer did not build; full log: $VM_ROOT/build.log"
        exit 2
      }
    fi
    build_driver
    ;;
esac

if [[ "$build_only" -eq 0 ]]; then
  exec "$VM_BIN" --repo-root "$ROOT_DIR" "$subcommand" ${args[@]+"${args[@]}"}
fi
