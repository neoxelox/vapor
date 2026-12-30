#!/usr/bin/env bash
# Sourced by the scripts that compile the `vapor`, `vapors`, and `vapord` that ship
# (`scripts/rust/build.sh`, `apps/macos/scripts/package.sh`); not an
# entrypoint.
#
# Cargo joins the features of all the packages that a command selects, so
# another selection compiles the core again and gives other binaries.
# Both scripts build here: what the first one checks is what the second
# one packages, and it compiles nothing.
vapor_build_shipping_binaries() {
  # Both scripts source scripts/heavy.sh before this file.
  vapor_heavy build \
    cargo build --manifest-path "$1/Cargo.toml" --locked --release \
    --package vapor-daemon --bin vapord \
    --package vapor-cli --bin vapor --bin vapors
}
