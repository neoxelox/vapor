#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SWIFT_DIR="$ROOT_DIR/apps/macos"
# The Tier VM driver acts on a guest only. Its tests cover what it
# decides, and compiling them keeps it buildable on every pull request.
DRIVER_DIR="$ROOT_DIR/tools/vm/driver"
DRIVER_BUILD_DIR="$ROOT_DIR/.vapor/vm/driver-build"

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
mkdir -p "$VAPOR_DIR/logs" "$VAPOR_DIR/state"

# usage: test.sh [build|run]
#   build  compile the tests and run none
#   run    run the tests (compiles what is missing)
#   (none) both, in one step
MODE="${1:-all}"
case "$MODE" in
  build | run | all) ;;
  *)
    echo "usage: $0 [build|run]" >&2
    exit 2
    ;;
esac

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"

if [[ ! -d "$SWIFT_DIR" ]]; then
  echo "[swift-test] apps/macos not found. Skipping Swift tests."
  exit 0
fi

"$ROOT_DIR/scripts/swift/resources.sh"

if [[ ! -f "$SWIFT_DIR/Package.swift" ]]; then
  echo "[swift-test] Package.swift not found in apps/macos. Skipping Swift tests."
  exit 0
fi

if [[ "$MODE" != "run" ]]; then
  # `./scripts/vm.sh` stages the release build of the driver.
  echo "[swift-test] swift build -c release --package-path $DRIVER_DIR"
  swift build --quiet -c release --package-path "$DRIVER_DIR" --scratch-path "$DRIVER_BUILD_DIR"
fi

if [[ "$MODE" == "build" ]]; then
  echo "[swift-test] swift build --build-tests --package-path $DRIVER_DIR"
  swift build --quiet --build-tests --package-path "$DRIVER_DIR" --scratch-path "$DRIVER_BUILD_DIR"
  echo "[swift-test] swift build --build-tests --package-path $SWIFT_DIR"
  swift build --build-tests --package-path "$SWIFT_DIR"
  exit 0
fi

echo "[swift-test] swift test --package-path $DRIVER_DIR"
swift test --package-path "$DRIVER_DIR" --scratch-path "$DRIVER_BUILD_DIR"
echo "[swift-test] swift test --package-path $SWIFT_DIR"
swift test --package-path "$SWIFT_DIR"
