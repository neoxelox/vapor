#!/usr/bin/env bash
# The checks that a package build runs on its own output, against small
# bundles and installers that stand in for Vapor's. Nothing here is
# installed or opened.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures
SCRIPTS="$ROOT_DIR/apps/macos/scripts"
EXECUTABLES=(Contents/MacOS/Vapor Contents/MacOS/vapord Contents/Helpers/vapor)
NOTICES=Contents/Resources/Acknowledgments.txt
LIBRARY_NOTICES=Contents/Resources/Acknowledgments-RustStandardLibrary.html
LUCIDE_PART='Lucide (https://lucide.dev): the glyphs.\n\nISC License\n\n'
ICONS_PART="${LUCIDE_PART}Phosphor (https://phosphoricons.com): the icons.\n\nCopyright (c) 2023 Phosphor Icons\n\nGoogle Drive is a trademark of Google Inc.\n\n"
CRATES_PART='Rust crates\n\nclap 4.5.50: MIT OR Apache-2.0 [MIT]\nring 0.17.14: Apache-2.0 AND ISC [Apache-2.0 AND ISC]\nrusqlite 0.37.0: MIT [MIT]\n'
ENTITLEMENT="com.apple.security.cs.disable-library-validation"

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT

# Runs a command. Sets `said` and `status`.
check() {
  said="$("$@" 2>&1)" && status=0 || status=$?
}

expect() {
  [[ "$status" == "$1" ]] || fail "exit $status, expected $1: $said"
  [[ "$said" == *"$2"* ]] || fail "expected '$2' in: $said"
}

# An app bundle at $1, its executables signed ad hoc with no
# entitlement. Each is a copy of a system tool that never runs.
make_app() {
  local app="$1" executable
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" "$app/Contents/Resources"
  printf '%b' "$ICONS_PART$CRATES_PART" >"$app/$NOTICES"
  echo '<p>hashbrown</p>' >"$app/$LIBRARY_NOTICES"
  cat >"$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>sh.arn.vapor.test</string>
  <key>CFBundleExecutable</key><string>Vapor</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1.0</string>
</dict></plist>
PLIST
  for executable in "${EXECUTABLES[@]}"; do
    cp /usr/bin/true "$app/$executable"
    codesign --force --sign - "$app/$executable"
  done
}

# The form of a release build (the hardened runtime) and the form of a
# build with no certificate both pass.
no_entitlement_passes() {
  local app="$TEST_ROOT/plain/Vapor.app"
  make_app "$app"
  check "$SCRIPTS/verify-entitlements.sh" "$app"
  expect 0 "3 executables"

  codesign --force --options runtime --sign - "$app/Contents/MacOS/vapord"
  check "$SCRIPTS/verify-entitlements.sh" "$app"
  expect 0 "3 executables"
}

# In each executable, and in one that the bundle does not have today.
an_entitlement_fails() {
  local app="$TEST_ROOT/entitled/Vapor.app" plist="$TEST_ROOT/entitlements.plist" executable
  make_app "$app"
  plutil -create xml1 "$plist"
  plutil -insert "${ENTITLEMENT//./\\.}" -bool true "$plist"
  mkdir -p "$app/Contents/PlugIns"
  cp /usr/bin/true "$app/Contents/PlugIns/another"
  codesign --force --sign - "$app/Contents/PlugIns/another"
  for executable in "${EXECUTABLES[@]}" Contents/PlugIns/another; do
    codesign --force --options runtime --entitlements "$plist" --sign - "$app/$executable"
    check "$SCRIPTS/verify-entitlements.sh" "$app"
    expect 1 "$executable is signed with entitlements"
    expect 1 "$ENTITLEMENT"
    codesign --force --sign - "$app/$executable"
  done
  check "$SCRIPTS/verify-entitlements.sh" "$app"
  expect 0 "4 executables"
}

# What the check cannot read is not a pass.
an_unreadable_signature_fails() {
  local app="$TEST_ROOT/unsigned/Vapor.app"
  make_app "$app"
  codesign --remove-signature "$app/Contents/Helpers/vapor"
  check "$SCRIPTS/verify-entitlements.sh" "$app"
  expect 1 "cannot read the signature of Contents/Helpers/vapor"

  check "$SCRIPTS/verify-entitlements.sh" "$TEST_ROOT/missing/Vapor.app"
  expect 1 "no app bundle"
  mkdir -p "$TEST_ROOT/empty/Vapor.app/Contents"
  check "$SCRIPTS/verify-entitlements.sh" "$TEST_ROOT/empty/Vapor.app"
  expect 1 "holds no executable"
}

# An installer at $1/$2.pkg of the app under $1/root. $3 says whether
# Installer checks the version of the app bundle.
make_installer() {
  local work="$1" name="$2" version_checked="$3"
  mkdir -p "$work/packages"
  pkgbuild --analyze --root "$work/root" "$work/component.plist" >/dev/null
  plutil -replace 0.BundleIsRelocatable -bool false "$work/component.plist"
  plutil -replace 0.BundleIsVersionChecked -bool "$version_checked" "$work/component.plist"
  cat >"$work/distribution.xml" <<'XML'
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <options customize="never" hostArchitectures="arm64"/>
  <choices-outline><line choice="vapor"/></choices-outline>
  <choice id="vapor"><pkg-ref id="sh.arn.vapor.test.pkg"/></choice>
  <pkg-ref id="sh.arn.vapor.test.pkg">Vapor.pkg</pkg-ref>
</installer-gui-script>
XML
  pkgbuild --root "$work/root" --component-plist "$work/component.plist" \
    --identifier sh.arn.vapor.test.pkg --version 1.0 --install-location / \
    --scripts "$SCRIPTS/installer" "$work/packages/Vapor.pkg" >/dev/null
  productbuild --distribution "$work/distribution.xml" --package-path "$work/packages" \
    "$work/$name.pkg" >/dev/null
}

# An installer with a version check on the app leaves a newer app where
# it is. The host's pkgbuild writes both packages, so a new form of
# PackageInfo that hides the version check from verify-package.sh fails
# here.
an_installer_that_refuses_a_rollback_fails() {
  local work="$TEST_ROOT/installer" version_checked
  make_app "$work/root/Applications/Vapor.app"
  for version_checked in true false; do
    make_installer "$work" "$version_checked" "$version_checked"
  done
  check "$SCRIPTS/verify-package.sh" "$work/true.pkg"
  expect 1 "an older installer does not replace a newer app"
  check "$SCRIPTS/verify-package.sh" "$work/false.pkg"
  expect 0 "holds the app, the daemon, and the CLI"
}

# The licences of the work of other projects ask for their notice in
# each copy of the app: the files, with the text of each licence in them.
an_installer_without_the_notices_fails() {
  local work="$TEST_ROOT/notices"
  local notices="$work/root/Applications/Vapor.app/$NOTICES"
  local library="$work/root/Applications/Vapor.app/$LIBRARY_NOTICES"
  make_app "$work/root/Applications/Vapor.app"
  echo "another text" >"$notices"
  make_installer "$work" other false
  check "$SCRIPTS/verify-package.sh" "$work/other.pkg"
  expect 1 "the notices in the installer do not hold the licence of the Lucide icons"

  # The ISC text of a crate is not the licence of the Lucide icons.
  printf '%b' "Lucide (https://lucide.dev): the glyphs.\n\n$CRATES_PART\nISC License\n" >"$notices"
  make_installer "$work" crate-isc false
  check "$SCRIPTS/verify-package.sh" "$work/crate-isc.pkg"
  expect 1 "the notices in the installer do not hold the licence of the Lucide icons"

  printf '%b' "$LUCIDE_PART$CRATES_PART" >"$notices"
  make_installer "$work" one-set false
  check "$SCRIPTS/verify-package.sh" "$work/one-set.pkg"
  expect 1 "the notices in the installer do not hold the licence of the Phosphor icons"

  printf '%b' "$ICONS_PART" >"$notices"
  make_installer "$work" icons false
  check "$SCRIPTS/verify-package.sh" "$work/icons.pkg"
  expect 1 "the notices in the installer do not hold the notices of the Rust crates"

  printf '%b' "${ICONS_PART}Rust crates\n\nserde 1.0.228: MIT OR Apache-2.0 [MIT]\n" >"$notices"
  make_installer "$work" no-clap false
  check "$SCRIPTS/verify-package.sh" "$work/no-clap.pkg"
  expect 1 "the notices in the installer list no crate clap"

  printf '%b' "$ICONS_PART$CRATES_PART" >"$notices"
  echo '<p>another text</p>' >"$library"
  make_installer "$work" library-text false
  check "$SCRIPTS/verify-package.sh" "$work/library-text.pkg"
  expect 1 "the installer holds no notices of the Rust standard library"

  rm "$library"
  make_installer "$work" no-library false
  check "$SCRIPTS/verify-package.sh" "$work/no-library.pkg"
  expect 1 "the installer does not hold ./Applications/Vapor.app/$LIBRARY_NOTICES"

  rm "$notices"
  make_installer "$work" none false
  check "$SCRIPTS/verify-package.sh" "$work/none.pkg"
  expect 1 "the installer does not hold ./Applications/Vapor.app/$NOTICES"
}

run_cases package-test "$TEST_ROOT" \
  no_entitlement_passes \
  an_entitlement_fails \
  an_unreadable_signature_fails \
  an_installer_that_refuses_a_rollback_fails \
  an_installer_without_the_notices_fails

echo "[package-test] OK"
