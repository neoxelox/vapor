#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
mkdir -p "$VAPOR_DIR/logs" "$VAPOR_DIR/state"

is_macos=false
if [[ "$(uname -s 2>/dev/null || echo unknown)" == "Darwin" ]]; then
  is_macos=true
fi

# Compile first, outside the clock. The Tier 1 budget is for the suite:
# with the compiler inside it, a cold cache fails the gate with no slow
# test, and a warm cache hides one.
"$ROOT_DIR/scripts/rust/test.sh" build
if [[ "$is_macos" == true ]]; then
  "$ROOT_DIR/scripts/swift/test.sh" build
fi

started_at="$(date +%s)"

"$ROOT_DIR/scripts/rust/test.sh" run

if [[ "$is_macos" == true ]]; then
  "$ROOT_DIR/scripts/swift/test.sh" run
else
  echo "[test] Host is not macOS. Skipping Swift tests (apps/macos is macOS-only)."
fi

bash "$ROOT_DIR/scripts/tests/failures.sh"
bash "$ROOT_DIR/scripts/tests/dotenv.sh"
bash "$ROOT_DIR/scripts/tests/notes.sh"
# The bash of Git for Windows emulates `fork`, and it can run the body of
# a `$( )` twice at the same time, so a test fails with no fault in the
# script. Each process that a test starts is one more chance, and the
# tests of version.sh and scope.sh start thousands. The fake `gh` of the
# rollback test is a shell script, which Python cannot start on Windows.
# That bash has no program that locks a file, so heavy.sh locks nothing.
# The release gate runs on a Mac only, because of its Tier VM leg.
case "$(uname -s 2>/dev/null || echo unknown)" in
  MINGW* | MSYS* | CYGWIN*)
    echo "[test] Host is Windows. Skipping the script tests of version.sh, scope.sh, rollback.sh, release.sh, and heavy.sh."
    ;;
  *)
    bash "$ROOT_DIR/scripts/tests/version.sh"
    bash "$ROOT_DIR/scripts/tests/scope.sh"
    bash "$ROOT_DIR/scripts/tests/rollback.sh"
    bash "$ROOT_DIR/scripts/tests/release.sh"
    bash "$ROOT_DIR/scripts/tests/heavy.sh"
    ;;
esac
# The installer's script and the checks of a package build are a macOS
# matter: they need codesign and pkgbuild, and the links of the script
# mean nothing to the filesystem of a Windows runner. The check of the
# titles reads the sources of the Mac app.
if [[ "$is_macos" == true ]]; then
  bash "$ROOT_DIR/scripts/tests/titles.sh"
  bash "$ROOT_DIR/scripts/tests/installer.sh"
  bash "$ROOT_DIR/scripts/tests/package.sh"
fi

# Tier 1 budget (AGENTS.md §9.1): CI sets VAPOR_TEST_MAX_SECONDS so a suite
# that outgrows its budget fails loudly instead of eroding the feedback
# loop; locally the variable stays unset so a slow machine never fails.
elapsed=$(( $(date +%s) - started_at ))
echo "[test] Tier 1 ran in ${elapsed}s (compile time not counted)"
if [[ -n "${VAPOR_TEST_MAX_SECONDS:-}" && "$elapsed" -gt "$VAPOR_TEST_MAX_SECONDS" ]]; then
  echo "[test] Tier 1 took ${elapsed}s, over the ${VAPOR_TEST_MAX_SECONDS}s budget." >&2
  echo "[test] Split slow tests into Tier 2 (scripts/perf.sh); see docs/architecture/testing-strategy.md §Discipline rules." >&2
  exit 1
fi
