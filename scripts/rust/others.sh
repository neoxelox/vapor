#!/usr/bin/env bash
set -euo pipefail

# The runner that scripts/rust/test.sh --others gives to cargo. Cargo starts
# it for each test program of the workspace, with the name of the crate in
# CARGO_PKG_NAME. A program of the daemon runs only its tests with one of the
# names, and none when there is no name. Each other program runs all of its
# tests.
#
# usage: others.sh <name>... -- <test program> [<argument>...]
names=()
while [[ "$1" != "--" ]]; do
  names+=("$1")
  shift
done
shift
[[ "$CARGO_PKG_NAME" == vapor-daemon ]] || exec "$@"
[[ ${#names[@]} -gt 0 ]] || exit 0
exec "$@" "${names[@]}"
