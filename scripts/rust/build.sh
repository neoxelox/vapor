#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MODE="${1:-build}"

if [[ "$MODE" != "build" && "$MODE" != "package" ]]; then
  echo "Usage: scripts/rust/build.sh [build|package]"
  exit 1
fi

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script build "${BASH_SOURCE[0]}" "$@"

export VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}"
if [[ "$MODE" == "package" ]]; then
  export VAPOR_ENV="${VAPOR_ENV:-prod}"
else
  export VAPOR_ENV="${VAPOR_ENV:-dev}"
fi
mkdir -p "$VAPOR_DIR/logs" "$VAPOR_DIR/state"

"$ROOT_DIR/scripts/version.sh" check-sync >/dev/null

if [[ -f "$ROOT_DIR/Cargo.toml" ]]; then
  # shellcheck source=scripts/dotenv.sh
  source "$ROOT_DIR/scripts/dotenv.sh"
  vapor_load_build_env "$ROOT_DIR"
  vapor_report_build_env "rust-build"

  # The scripted transport is a test double of the Google Drive
  # provider. A feature of the providers crate compiles it, and only
  # the tests of another crate may turn that feature on. The build
  # that ships resolves its features without the edges of the tests,
  # so the feature must be off in that graph.
  shipped_providers="$(cargo tree --manifest-path "$ROOT_DIR/Cargo.toml" --workspace \
    -e no-dev --prefix none -f '{p} [{f}]' | grep '^vapor-providers ' | sort -u || true)"
  if [[ -z "$shipped_providers" ]]; then
    echo "[rust-build] vapor-providers is not in the build that ships: the check of its features found nothing." >&2
    exit 1
  fi
  # Only the list of features is read: the line holds the path of the
  # checkout too, and a path can hold any text.
  shipped_features="$(sed -E 's/^.*\[([^]]*)\][^][]*$/\1/' <<<"$shipped_providers")"
  if [[ "$shipped_features" == *scripted-transport* ]]; then
    echo "[rust-build] The build that ships compiles the scripted transport, a test double:" >&2
    echo "$shipped_providers" >&2
    echo "[rust-build] Turn the scripted-transport feature on under [dev-dependencies] only." >&2
    exit 1
  fi

  # The logger that ends the program at an id of Google Drive is for tests.
  shipped_shared="$(cargo tree --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-cli -p vapor-daemon \
    -e no-dev --prefix none -f '{p} [{f}]' | grep '^vapor-shared ' | sort -u || true)"
  if [[ -z "$shipped_shared" || "$shipped_shared" == *"[id-guard"* || "$shipped_shared" == *",id-guard"* ]]; then
    echo "[rust-build] The build that ships has the feature id-guard of vapor-shared, or none of its features could be read:" >&2
    echo "$shipped_shared" >&2
    echo "[rust-build] Turn it on under [dev-dependencies] only." >&2
    exit 1
  fi

  # The crate that tells a virtual Mac from the Mac of a person is for
  # tests and harnesses. `vapor` and `vapord` must not link it.
  shipped_crates="$(cargo tree --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-cli -p vapor-daemon \
    -e no-dev --prefix none)"
  if ! grep -q '^vapor-platform ' <<<"$shipped_crates"; then
    echo "[rust-build] vapor-platform is not among the crates of vapor and vapord: the check of them found nothing." >&2
    exit 1
  fi
  if grep -q '^vapor-virtual-mac ' <<<"$shipped_crates"; then
    echo "[rust-build] vapor or vapord depends on vapor-virtual-mac, a crate of the tests." >&2
    echo "[rust-build] Name it under [dev-dependencies] only." >&2
    exit 1
  fi

  # Only what ships: lint and the tests compile every other crate.
  echo "[rust-build] building the vapor, vapors, and vapord that ship"
  # shellcheck source=scripts/rust/shipping.sh
  source "$ROOT_DIR/scripts/rust/shipping.sh"
  vapor_build_shipping_binaries "$ROOT_DIR"

  # The shipping binaries stay small: each one under 25 MiB, stripped.
  # A dependency that grows one of them past that fails here, and not
  # after a release that every install has to download. Windows ships no
  # surface yet and links SQLite from source, so its sizes are printed
  # and not judged.
  size_limit=$((25 * 1024 * 1024))
  case "$(uname -s 2>/dev/null || echo unknown)" in
    MINGW* | MSYS* | CYGWIN*) size_is_judged=0 ;;
    *) size_is_judged=1 ;;
  esac
  target_dir="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/release"
  for binary in vapor vapors vapord; do
    file="$target_dir/$binary"
    [[ -f "$file" ]] || file="$file.exe"
    if [[ ! -f "$file" ]]; then
      echo "[rust-build] $binary was not built: nothing at $target_dir/$binary" >&2
      exit 1
    fi
    size="$(wc -c <"$file" | tr -d '[:space:]')"
    echo "[rust-build] $binary is $((size / 1024)) KiB"
    if [[ "$size_is_judged" -eq 1 && "$size" -gt "$size_limit" ]]; then
      echo "[rust-build] $binary is over the limit of $((size_limit / 1024)) KiB." >&2
      echo "[rust-build] Find what grew it (cargo tree, cargo bloat) before raising the limit." >&2
      exit 1
    fi
  done

  exit 0
fi

echo "[rust-build] No Cargo.toml found. Skipping Rust build."
