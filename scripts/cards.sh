#!/usr/bin/env bash
set -euo pipefail

# The tests that attach real exFAT and FAT32 cards, as disk images. What
# such a card does with the renames of Vapor differs from one version of
# macOS to the next. The guests of Tier VM have one version and the runners
# of GitHub another, so the tests run on both: here, and in
# tools/vm/workloads/disks.sh.
#
# On a Mac that is not a virtual one they do not start (AGENTS.md §9.8).
#
# usage: cards.sh [--no-run]     --no-run compiles them and runs none

case "$#:${1:-}" in
  0: | 1:--no-run) ;;
  *)
    echo "usage: $0 [--no-run]" >&2
    exit 2
    ;;
esac

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ "$(uname -s)" != Darwin || "$(sysctl -n kern.hv_vmm_present 2>/dev/null)" != 1 ]]; then
  echo "[cards] these tests attach disk images, so they run on a virtual Mac only: a guest of Tier VM, or a runner of GitHub" >&2
  exit 2
fi

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"

export VAPOR_DIR="$ROOT_DIR/.vapor" VAPOR_ENV=dev
log="$VAPOR_DIR/cards.log"
mkdir -p "$VAPOR_DIR"
if [[ "${1:-}" == --no-run ]]; then
  env -u VAPOR_GDRIVE_CLIENT_ID -u VAPOR_GDRIVE_CLIENT_SECRET \
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-platform --lib --no-run
  exit 0
fi
env -u VAPOR_GDRIVE_CLIENT_ID -u VAPOR_GDRIVE_CLIENT_SECRET \
  cargo test --quiet --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-platform --lib -- \
  --ignored --nocapture --test-threads=1 on_a_card 2>&1 | tee "$log"
# A filter that matches no test is green too.
if ! grep -q "^test result: ok\. [1-9]" "$log"; then
  echo "[cards] no test with a card ran" >&2
  exit 1
fi
