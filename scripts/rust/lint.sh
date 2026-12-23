#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# usage: lint.sh [clippy | deny]
#   (none)  both
#   clippy  the lint
#   deny    the dependency check
MODE="${1:-all}"
case "$MODE" in
  all | clippy | deny) ;;
  *)
    echo "usage: $0 [clippy | deny]" >&2
    exit 2
    ;;
esac

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
export VAPOR_ENV="${VAPOR_ENV:-dev}"
mkdir -p "$VAPOR_DIR/logs" "$VAPOR_DIR/state"

"$ROOT_DIR/scripts/version.sh" check-sync >/dev/null

MANIFEST="$ROOT_DIR/Cargo.toml"

toolchain_notice=""

# CI installs the latest stable Rust at each run. A local toolchain
# that is older passes clippy on code that the newer one rejects, and
# the difference then costs a CI run. Say so before the lint and
# after it.
look_for_a_newer_rust() {
  command -v rustup >/dev/null 2>&1 || return 0
  # The answer is read whole before it is searched: a search that
  # stops at its first match ends the pipe, and `pipefail` then reads
  # the stopped `rustup` as "no update". Some versions of rustup also
  # exit non-zero when an update exists.
  local toolchain_state
  toolchain_state="$(rustup check 2>/dev/null || true)"
  if grep -q '^stable.*Update available' <<<"$toolchain_state"; then
    toolchain_notice="[rust-lint] A newer stable Rust is out, and CI lints with it. Run: rustup update stable"
    echo "$toolchain_notice"
  fi
}

# The dependency check (deny.toml): RustSec advisories and yanked
# crates, licenses, and crate sources. The advisory database comes from
# the network, so this step needs a connection.
check_dependencies() {
  if ! cargo deny --version >/dev/null 2>&1; then
    echo "[rust-lint] 'cargo deny' is required but not installed."
    echo "[rust-lint] Install it with: cargo install cargo-deny --locked"
    exit 1
  fi
  echo "[rust-lint] cargo deny check for ${MANIFEST}"
  cargo deny --manifest-path "$MANIFEST" check
  # The cargo-fuzz crate is outside the workspace and builds with the
  # workspace's lock (scripts/fuzz.sh). It never ships, so its licenses
  # are not checked; the crates it adds are.
  local fuzz_manifest="$ROOT_DIR/tools/fuzz/libfuzzer/Cargo.toml"
  cp "$ROOT_DIR/Cargo.lock" "$ROOT_DIR/tools/fuzz/libfuzzer/Cargo.lock"
  echo "[rust-lint] cargo deny check advisories bans sources for ${fuzz_manifest}"
  cargo deny --manifest-path "$fuzz_manifest" --config "$ROOT_DIR/deny.toml" check advisories bans sources
}

if [[ "$MODE" != "deny" ]]; then
  look_for_a_newer_rust
  echo "[rust-lint] cargo clippy for ${MANIFEST}"
  cargo clippy --manifest-path "$MANIFEST" --all-targets --all-features -- -D warnings
fi
if [[ "$MODE" != "clippy" ]]; then
  check_dependencies
fi

if [[ -n "$toolchain_notice" ]]; then
  echo "$toolchain_notice"
fi
