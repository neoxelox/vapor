#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
mkdir -p "$VAPOR_DIR/logs" "$VAPOR_DIR/state"

# usage: test.sh [--changed | --branch] [--no-run]
#        test.sh --suites | --daemon | --daemon-rest | --others | --app [--no-run]
#        test.sh --scripts
#   (none)     Tier 1
#   --changed  the tests of what the next commit changes: the staged
#              files, or every change of the checkout when nothing is
#              staged, or the whole branch when the checkout is clean. The
#              tests of the crates that use a changed crate compile and do
#              not run.
#   --branch   the same for the whole branch, whatever is in the checkout.
#   --no-run   compile the tests and run none. The pre-commit hook does
#              this for what the commit changes, and CI runs all of Tier 1.
#   --suites   Tier 1 without the script tests: the `test` jobs of CI
#   --daemon, --daemon-rest, --others, --app
#              the four parts of --suites: most tests of the daemon, the rest
#              of them (scripts/rust/test.sh has the list), those of every
#              other crate, and those of the Mac app. The macOS jobs of CI run
#              them apart, and each part has the time budget for itself.
#   --scripts  the script tests alone: the `lint` jobs of CI. There they
#              share no cores with the suites, which have a time budget.
MODE=all
no_run=false
for option in "$@"; do
  case "$MODE $option" in
    "$MODE --no-run") no_run=true ;;
    "all --changed" | "all --branch" | "all --suites" | "all --daemon" | "all --daemon-rest" | "all --others" | "all --app" | "all --scripts") MODE="$option" ;;
    *) MODE=unknown ;;
  esac
done
case "$MODE $no_run" in
  unknown* | "--scripts true")
    echo "usage: $0 [--changed | --branch | --suites | --daemon | --daemon-rest | --others | --app] [--no-run] | --scripts" >&2
    exit 2
    ;;
esac

case "$(uname -s 2>/dev/null || echo unknown)" in
  Darwin) OS=macos ;;
  MINGW* | MSYS* | CYGWIN*) OS=windows ;;
  *) OS=linux ;;
esac

# Whether the test scripts/tests/<name>.sh runs on this system.
script_test_runs_here() {
  case "$1:$OS" in
    # The functions that the tests share.
    cases:*) return 1 ;;
    # The installer's script and the checks of a package build are a
    # macOS matter: they need codesign and pkgbuild, and the links of the
    # script mean nothing to the filesystem of a Windows runner. The
    # check of the titles reads the sources of the Mac app.
    installer:macos | package:macos | titles:macos) return 0 ;;
    installer:* | package:* | titles:*) return 1 ;;
    # The bash of Git for Windows emulates `fork`, and it can run the
    # body of a `$( )` twice at the same time, so a test fails with no
    # fault in the script. Each process that a test starts is one more
    # chance, and the tests of version.sh and scope.sh start thousands.
    # The fake `gh` of the rollback test is a shell script, which Python
    # cannot start on Windows. That bash has no program that locks a
    # file, so heavy.sh locks nothing. The release gate runs on a Mac
    # only, because of its Tier VM leg.
    failures:windows | dotenv:windows | notes:windows) return 0 ;;
    *:windows) return 1 ;;
  esac
}

# What runs. No crate means the whole workspace.
rust=true
crates=()
swift=true
script_tests=()
plan=""
for file in "$ROOT_DIR"/scripts/tests/*.sh; do
  name="${file##*/}"
  name="${name%.sh}"
  if script_test_runs_here "$name"; then
    script_tests+=("$name")
  fi
done

half=()
if [[ "$MODE" == "--suites" ]]; then
  script_tests=()
elif [[ "$MODE" == "--daemon" || "$MODE" == "--daemon-rest" || "$MODE" == "--others" ]]; then
  script_tests=() swift=false
  half=("$MODE")
elif [[ "$MODE" == "--app" ]]; then
  script_tests=() rust=false
elif [[ "$MODE" == "--scripts" ]]; then
  rust=false swift=false
elif [[ "$MODE" == --* ]]; then
  # shellcheck source=scripts/parts.sh
  source "$ROOT_DIR/scripts/parts.sh"
  parts="$(vapor_changed_parts "$MODE")"
  plan="everything"
  if ! vapor_has_part everything "$parts"; then
    rust=false swift=false script_tests=()
    plan=""
    # A file that a test only reads gives the compiler nothing to do.
    kinds="crate|reader"
    [[ "$no_run" == false ]] || kinds=crate
    while read -r name; do
      [[ -z "$name" ]] || crates+=("$name")
    done <<<"$(vapor_names_of "$kinds" "$parts")"
    if [[ ${#crates[@]} -gt 0 ]]; then
      rust=true
      plan+=", the tests of ${crates[*]}"
    fi
    if vapor_has_part app "$parts" || vapor_has_part driver "$parts"; then
      swift=true
      plan+=", the Swift tests"
    fi
    while read -r name; do
      # The test of a script that is gone is gone too.
      if [[ -f "$ROOT_DIR/scripts/tests/$name.sh" ]] && script_test_runs_here "$name"; then
        script_tests+=("$name")
      fi
    done <<<"$(vapor_names_of script "$parts")"
    [[ ${#script_tests[@]} -eq 0 ]] || plan+=", the script tests of ${script_tests[*]}"
    plan="${plan#, }"
    plan="${plan:-no test}"
  fi
fi

if [[ "$no_run" == true ]]; then
  script_tests=()
  if [[ -n "$plan" ]]; then
    plan="no test, and compiles"
    case "$rust $swift" in
      "true true") plan+=" the Rust and the Swift code with its tests" ;;
      "true false") plan+=" the Rust code with its tests" ;;
      "false true") plan+=" the Swift code with its tests" ;;
      *) plan+=" nothing" ;;
    esac
  fi
fi

if [[ "$rust" == true || "$swift" == true || ${#script_tests[@]} -gt 0 ]]; then
  # shellcheck source=scripts/heavy.sh
  source "$ROOT_DIR/scripts/heavy.sh"
  vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"
fi
[[ -z "$plan" ]] || vapor_say_plan test "$parts" "$plan"

build_rust() { "$ROOT_DIR/scripts/rust/test.sh" build ${half[@]+"${half[@]}"}; }
build_swift() { "$ROOT_DIR/scripts/swift/test.sh" build; }
run_rust() { "$ROOT_DIR/scripts/rust/test.sh" run ${half[@]+"${half[@]}"} ${crates[@]+"${crates[@]}"}; }
run_swift() { "$ROOT_DIR/scripts/swift/test.sh" run; }
# Every script test runs, also after one that failed, and the last line
# names those.
run_scripts() {
  local name started failed=()
  for name in "${script_tests[@]}"; do
    started="$(date +%s)"
    bash "$ROOT_DIR/scripts/tests/$name.sh" || failed+=("scripts/tests/$name.sh")
    echo "[test] scripts/tests/$name.sh took $(($(date +%s) - started)) s"
  done
  [[ ${#failed[@]} -gt 0 ]] || return 0
  echo "[test] FAILED: ${failed[*]}" >&2
  return 1
}

steps=()
if [[ "$rust" == true ]]; then
  steps+=(rust)
fi
if [[ "$swift" == true && "$OS" == macos ]]; then
  steps+=(swift)
elif [[ "$swift" == true ]]; then
  echo "[test] Host is not macOS. Skipping Swift tests (apps/macos is macOS-only)."
fi

# Compile first, outside the clock. The Tier 1 budget is for the suite:
# with the compiler inside it, a cold cache fails the gate with no slow
# test, and a warm cache hides one.
# shellcheck source=scripts/chains.sh
source "$ROOT_DIR/scripts/chains.sh"
vapor_side_by_side build ${steps[@]+"${steps[@]}"}
if [[ "$no_run" == true ]]; then
  [[ ${#steps[@]} -eq 0 ]] || echo "[test] compiled, and no test ran"
  exit 0
fi

started_at="$(date +%s)"
[[ ${#script_tests[@]} -eq 0 ]] || steps+=(scripts)
vapor_side_by_side run ${steps[@]+"${steps[@]}"}
elapsed=$(( $(date +%s) - started_at ))

if [[ -n "$plan" ]]; then
  echo "[test] the tests of the change ran in ${elapsed}s (compile time not counted)"
  exit 0
fi
if [[ "$MODE" == "--scripts" ]]; then
  echo "[test] the script tests ran in ${elapsed}s"
  exit 0
fi

# Tier 1 budget (AGENTS.md §9.1): CI sets VAPOR_TEST_MAX_SECONDS so a suite
# that outgrows its budget fails loudly instead of eroding the feedback
# loop; locally the variable stays unset so a slow machine never fails.
echo "[test] Tier 1 ran in ${elapsed}s (compile time not counted)"
if [[ -n "${VAPOR_TEST_MAX_SECONDS:-}" && "$elapsed" -gt "$VAPOR_TEST_MAX_SECONDS" ]]; then
  echo "[test] Tier 1 took ${elapsed}s, over the ${VAPOR_TEST_MAX_SECONDS}s budget." >&2
  echo "[test] Split slow tests into Tier 2 (scripts/perf.sh); see docs/architecture/testing-strategy.md §Discipline rules." >&2
  exit 1
fi
