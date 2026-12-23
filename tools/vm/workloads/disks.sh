#!/bin/bash
# disks: runs the tests that attach real disk images (`in_a_guest`) in
# the manual guest of this checkout. Runs on the host: it builds the
# test binaries, puts them where the guest sees them, and runs them
# there. The tests make, attach, and detach images, and refuse to run on
# a Mac that is not a virtual machine.
#
#   ./scripts/vm.sh --guest --second
#   tools/vm/workloads/disks.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd -P)"
cd "$ROOT"
RESULTS="$(ls -td .vapor/vm/manual-*/ 2>/dev/null || true)"
RESULTS="${RESULTS%%$'\n'*}"
if [ -z "$RESULTS" ]; then
  echo "disks: no manual guest of this checkout; start one with ./scripts/vm.sh --guest" >&2
  exit 1
fi
rm -rf "$RESULTS/tools/tests"
mkdir -p "$RESULTS/tools/tests"
# The project environment, as the wrappers set it. A build runs no test.
VAPOR_DIR="$ROOT/.vapor" VAPOR_ENV=dev cargo test --no-run --quiet \
  --message-format=json -p vapor-platform -p vapor-daemon --lib |
  python3 -c '
import json, sys
for line in sys.stdin:
    try:
        message = json.loads(line)
    except ValueError:
        continue
    if message.get("profile", {}).get("test") and message.get("executable"):
        print(message["executable"])' |
  while read -r binary; do cp "$binary" "$RESULTS/tools/tests/"; done
status=0
for binary in "$RESULTS"/tools/tests/*; do
  name="$(basename "$binary")"
  "$ROOT/tools/vm/workloads/in-guest.sh" \
    "mkdir -p \"\$R/vapor-dir\" && VAPOR_DIR=\"\$R/vapor-dir\" VAPOR_ENV=dev \"\$R/tools/tests/$name\" --ignored --test-threads=1 in_a_guest" ||
    status=1
done
exit "$status"
