#!/usr/bin/env bash
set -euo pipefail

# The runner that scripts/rust/test.sh gives to cargo to run the tests of
# some crates only. Cargo starts it for each test program of the
# workspace, with the name of the crate in CARGO_PKG_NAME. The program of
# another crate does not run, and it counts as passed.
#
# `cargo test -p <crate>` is no way to do this: with fewer crates the
# dependencies get other features, and cargo compiles them again.
#
# usage: only.sh <crate>... -- <test program> [<argument>...]
wanted=()
while [[ "$1" != "--" ]]; do
  wanted+=("$1")
  shift
done
shift
for crate in "${wanted[@]}"; do
  if [[ "$crate" == "$CARGO_PKG_NAME" ]]; then
    exec "$@"
  fi
done
