#!/usr/bin/env bash
# Runs the contract of the platform trait `ServiceInstaller` against the
# real systemd of this user, on Linux. It builds `vapor-service-contract`
# (`tools/vm`), which registers user units under `sh.arn.vapor.contract.*`,
# checks each promise of the trait on them, and removes them. It takes
# about two minutes: the contract also watches that nothing happens.
#
# Usage: ./scripts/service-contract.sh
#
# The program refuses a machine that is not a virtual machine, and a
# container. The systemd of the user has to run already: this script
# starts none and changes no setting of the machine (the Linux job of
# `test.yml` does, on a runner that is thrown away).
#
# macOS runs the same contract in a guest: ./scripts/vm.sh --only V28
#
# Process doc: docs/development/vm-verification.md
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ "$(uname -s 2>/dev/null || echo unknown)" != "Linux" ]]; then
  echo "[contract] This script is for Linux. On a Mac: ./scripts/vm.sh --only V28"
  exit 2
fi

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
# `systemctl --user` finds the systemd of the user here. A step of a CI
# job has no login session that sets it.
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy build cargo build --quiet --manifest-path "$ROOT_DIR/Cargo.toml" \
  -p vapor-vm --bin vapor-service-contract

WORK_DIR="$ROOT_DIR/.vapor/service-contract"
rm -rf "$WORK_DIR"
mkdir -p "$WORK_DIR"
exec "${CARGO_TARGET_DIR:-$ROOT_DIR/target}/debug/vapor-service-contract" run \
  --work "$WORK_DIR/jobs" --report "$WORK_DIR/report.json"
