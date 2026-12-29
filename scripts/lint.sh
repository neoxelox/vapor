#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
mkdir -p "$VAPOR_DIR/logs" "$VAPOR_DIR/state"

# usage: lint.sh [docs | --changed | --branch]
#   (none)     every check
#   docs       the text checks only: what a change to documents needs, and
#              what CI runs when a change touches no code (scripts/scope.sh)
#   --changed  what the next commit needs: the staged files, or every
#              change of the checkout when nothing is staged, or the whole
#              branch when the checkout is clean. The pre-commit hook runs
#              this, and CI runs every check.
#   --branch   what the whole branch needs, whatever is in the checkout.
#              The hook runs it for a commit with nothing staged, such as
#              an amend after a rebase.
MODE="${1:-all}"
case "$MODE" in
  all | docs | --changed | --branch) ;;
  *)
    echo "usage: $0 [docs | --changed | --branch]" >&2
    exit 2
    ;;
esac

is_macos=false
if [[ "$(uname -s 2>/dev/null || echo unknown)" == "Darwin" ]]; then
  is_macos=true
fi

# What runs, next to the text checks.
clippy=true
deny=true
swift=true
plan=""

if [[ "$MODE" == "docs" ]]; then
  clippy=false deny=false swift=false
elif [[ "$MODE" == --* ]]; then
  # shellcheck source=scripts/parts.sh
  source "$ROOT_DIR/scripts/parts.sh"
  parts="$(vapor_changed_parts "$MODE")"
  plan="everything"
  if ! vapor_has_part everything "$parts"; then
    clippy=false deny=false swift=false
    plan="the text checks"
    if vapor_has_part crate "$parts"; then
      clippy=true
      plan+=", clippy for the changed crates and those that use them"
    fi
    if vapor_has_part deny "$parts"; then
      deny=true
      plan+=", the dependency check"
    fi
    if vapor_has_part app "$parts" || vapor_has_part driver "$parts"; then
      swift=true
      plan+=", the Swift lint"
    fi
  fi
fi

if [[ "$clippy" == true || "$deny" == true || "$swift" == true ]]; then
  # shellcheck source=scripts/heavy.sh
  source "$ROOT_DIR/scripts/heavy.sh"
  vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"
fi
[[ -z "$plan" ]] || vapor_say_plan lint "$parts" "$plan"

lint_rust() {
  if [[ "$clippy" == true ]]; then
    # The whole workspace: cargo compiles the changed crates and those
    # that use them, and nothing else.
    "$ROOT_DIR/scripts/rust/lint.sh" clippy
    "$ROOT_DIR/scripts/rust/format.sh" check
  fi
  if [[ "$deny" == true ]]; then
    "$ROOT_DIR/scripts/rust/lint.sh" deny
  fi
}

lint_swift() {
  "$ROOT_DIR/scripts/swift/lint.sh"
}

lint_texts() {
  # The locale catalogs parse as JSON: a broken catalog fails here, not
  # at the first build of the app.
  local catalog em_dash
  for catalog in "$ROOT_DIR"/assets/locales/*.json; do
    [[ -f "$catalog" ]] || continue
    if ! python3 -m json.tool "$catalog" >/dev/null; then
      echo "[lint] $catalog is not valid JSON"
      exit 1
    fi
  done

  # The titles of the Mac app are in title case (AGENTS.md §8.7).
  "$ROOT_DIR/scripts/titles.sh"

  # The lines of the next version, and whether this change has one.
  "$ROOT_DIR/scripts/changelog.sh" check

  # No tracked text file holds an em dash (AGENTS.md §8.11). The
  # character is written as bytes here so this file passes its own check.
  em_dash=$'\xe2\x80\x94'
  if git -C "$ROOT_DIR" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    if git -C "$ROOT_DIR" grep -n -I "$em_dash" -- .; then
      echo "[lint] The lines above hold an em dash. Use a comma, a colon, or two sentences."
      exit 1
    fi
  fi

  echo "[lint] text checks passed"
}

steps=()
if [[ "$clippy" == true || "$deny" == true ]]; then
  steps+=(rust)
fi
if [[ "$swift" == true && "$is_macos" == true ]]; then
  steps+=(swift)
elif [[ "$swift" == true ]]; then
  echo "[lint] Host is not macOS. Skipping Swift lint (apps/macos is macOS-only)."
fi

# shellcheck source=scripts/chains.sh
source "$ROOT_DIR/scripts/chains.sh"
vapor_side_by_side lint ${steps[@]+"${steps[@]}"} texts
