#!/usr/bin/env bash
# Checks the installer that package.sh wrote.
#
#   verify-package.sh [package]            what is inside it
#   verify-package.sh [package] --install  and what it leaves on the host,
#                                          also when a newer Vapor is there
#
# The install needs root and changes the host: it puts Vapor.app in
# /Applications and a link in /usr/local/bin. It is for a disposable
# GitHub Actions runner, and it refuses to run anywhere else. It never
# opens the app.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
PACKAGE="$ROOT_DIR/dist/Vapor-macos-arm64.pkg"
INSTALL=false
for argument in "$@"; do
  case "$argument" in
    --install) INSTALL=true ;;
    *) PACKAGE="$argument" ;;
  esac
done

fail() {
  echo "[verify-package] $1"
  exit 1
}

[[ -f "$PACKAGE" ]] || fail "no installer at $PACKAGE"

# The three executables, and the licence notices of the work of other
# projects in the app.
payload="$(pkgutil --payload-files "$PACKAGE")"
for file in \
  ./Applications/Vapor.app/Contents/MacOS/Vapor \
  ./Applications/Vapor.app/Contents/MacOS/vapord \
  ./Applications/Vapor.app/Contents/Helpers/vapor \
  ./Applications/Vapor.app/Contents/Resources/Acknowledgments.txt \
  ./Applications/Vapor.app/Contents/Resources/Acknowledgments-RustStandardLibrary.html; do
  grep -qxF "$file" <<<"$payload" || fail "the installer does not hold $file"
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pkgutil --expand-full "$PACKAGE" "$work/expanded"
# A file with another text in the place of the notices is no notice.
# The licences of the icons come before the part of the Rust crates.
# `clap` is in the CLI, `ring` and `rusqlite` are in both binaries, and
# `hashbrown` is in the Rust standard library.
resources="$work/expanded/Vapor.pkg/Payload/Applications/Vapor.app/Contents/Resources"
notices="$resources/Acknowledgments.txt"
sed '/^Rust crates$/,$d' "$notices" >"$work/icons.txt"
grep -qF "Lucide (https://lucide.dev)" "$work/icons.txt" && grep -q "ISC License" "$work/icons.txt" \
  || fail "the notices in the installer do not hold the licence of the Lucide icons"
grep -qF "Phosphor (https://phosphoricons.com)" "$work/icons.txt" \
  && grep -q "Phosphor Icons" "$work/icons.txt" \
  || fail "the notices in the installer do not hold the licence of the Phosphor icons"
grep -q "Google Drive is a trademark of Google" "$work/icons.txt" \
  || fail "the notices in the installer do not hold the line about the trademark of Google Drive"
grep -qx "Rust crates" "$notices" \
  || fail "the notices in the installer do not hold the notices of the Rust crates"
for linked in clap ring rusqlite; do
  grep -Eq "^$linked [0-9][^ ]*: " "$notices" \
    || fail "the notices in the installer list no crate $linked"
done
[[ -s "$resources/Acknowledgments-RustStandardLibrary.html" ]] \
  && grep -q hashbrown "$resources/Acknowledgments-RustStandardLibrary.html" \
  || fail "the installer holds no notices of the Rust standard library"
[[ -x "$work/expanded/Vapor.pkg/Scripts/postinstall" ]] \
  || fail "the installer has no postinstall script, so nothing links the CLI"
grep -q 'hostArchitectures="arm64"' "$work/expanded/Distribution" \
  || fail "the installer does not refuse an Intel Mac"
# A relocatable bundle is installed over any copy of the app that the
# machine has, wherever it is, and not into /Applications.
if ! grep -q 'relocatable="false"' "$work/expanded/Vapor.pkg/PackageInfo" \
  || grep -q "<relocate>" "$work/expanded/Vapor.pkg/PackageInfo"; then
  fail "the app bundle is relocatable"
fi
# A rollback is the install of an older installer. With a version check
# on the app bundle, Installer leaves a newer app where it is.
if grep -q "<bundle-version>" "$work/expanded/Vapor.pkg/PackageInfo"; then
  fail "the app bundle has a version check, so an older installer does not replace a newer app"
fi

# An unsigned installer is what a prerelease ships; the line says which
# one this is.
signature="$( (pkgutil --check-signature "$PACKAGE" 2>&1 || true) | sed -n 's/^ *Status: *//p' | head -n 1)"
echo "[verify-package] $PACKAGE holds the app, the daemon, and the CLI (signature: ${signature:-unknown})"

if [[ "$INSTALL" != "true" ]]; then
  exit 0
fi

# `GITHUB_ACTIONS`, not `CI`: a developer shell or an agent harness can
# carry `CI`, and this would replace the Vapor that the machine runs.
[[ "${GITHUB_ACTIONS:-}" == "true" ]] \
  || fail "--install changes the host; it runs on a GitHub Actions runner only"

sudo installer -pkg "$PACKAGE" -target /

app="/Applications/Vapor.app"
link="/usr/local/bin/vapor"
for executable in "$app/Contents/MacOS/Vapor" "$app/Contents/MacOS/vapord" "$app/Contents/Helpers/vapor"; do
  [[ -x "$executable" ]] || fail "the install left no $executable"
done
[[ -L "$link" ]] || fail "the install left no link at $link"
[[ "$(readlink "$link")" == "$app/Contents/Helpers/vapor" ]] \
  || fail "$link points at $(readlink "$link")"

# The link is on the PATH of a new shell, and the CLI behind it is this
# version.
resolved="$(PATH="/usr/local/bin:/usr/bin:/bin" command -v vapor)"
[[ "$resolved" == "$link" ]] || fail "vapor on the PATH is $resolved"
expected_version="$(tr -d '[:space:]' <"$ROOT_DIR/VERSION")"
installed_version="$("$link" version)"
[[ "$installed_version" == *"$expected_version"* ]] \
  || fail "vapor version says '$installed_version', expected $expected_version"

# Started through the link, the CLI finds the daemon inside the app.
daemon="$(VAPOR_DIR="$work/runtime" "$link" doctor --json |
  python3 -c 'import json,sys; print(next(c["detail"] for c in json.load(sys.stdin)["checks"] if c["name"] == "vapord-binary"))' || true)"
[[ "$daemon" == *"$app/Contents/MacOS/vapord"* ]] \
  || fail "through the link the CLI does not find the daemon in the app: ${daemon:-no answer}"

echo "[verify-package] installed: $link -> $(readlink "$link"), $installed_version"

# A rollback, as a user does it: a newer Vapor is on the Mac, and this
# installer goes over it. The newer one is this app with a higher
# version and a CLI that says so.
plist="$app/Contents/Info.plist"
app_version="$(plutil -extract CFBundleShortVersionString raw "$plist")"
newer_app="$work/newer/Applications/Vapor.app"
mkdir -p "$work/newer/Applications"
ditto "$app" "$newer_app"
plutil -replace CFBundleShortVersionString -string 999.0.0 "$newer_app/Contents/Info.plist"
plutil -replace CFBundleVersion -string 999.0.0 "$newer_app/Contents/Info.plist"
printf '#!/bin/sh\necho "vapor 999.0.0"\n' >"$newer_app/Contents/Helpers/vapor"
pkgbuild --analyze --root "$work/newer" "$work/newer.plist" >/dev/null
plutil -replace 0.BundleIsRelocatable -bool false "$work/newer.plist"
pkgbuild --root "$work/newer" --component-plist "$work/newer.plist" \
  --identifier sh.arn.vapor.pkg --version 999.0.0 --install-location / \
  "$work/newer.pkg" >/dev/null

sudo installer -pkg "$work/newer.pkg" -target /
[[ "$("$link" version)" == "vapor 999.0.0" ]] \
  || fail "the rollback check did not get its newer Vapor installed"
sudo installer -pkg "$PACKAGE" -target /
[[ "$("$link" version)" == "$installed_version" ]] \
  || fail "after a rollback vapor version says '$("$link" version)', expected '$installed_version'"
[[ "$(plutil -extract CFBundleShortVersionString raw "$plist")" == "$app_version" ]] \
  || fail "a rollback left the newer app in place"

echo "[verify-package] went back from 999.0.0 to $app_version"
