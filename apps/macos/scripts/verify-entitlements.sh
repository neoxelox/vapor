#!/usr/bin/env bash
# Checks that no executable of the app is signed with an entitlement.
#
#   verify-entitlements.sh <Vapor.app>
#
# An entitlement lets a process do what macOS refuses it by default.
# Vapor needs none, so one that shows up in a build is a mistake, or a
# right that nobody reviewed. A build that needs an entitlement changes
# the rule here, in the change that asks for it.
set -euo pipefail

APP="${1:-}"

fail() {
  echo "[verify-entitlements] $1"
  exit 1
}

[[ -d "$APP/Contents" ]] || fail "no app bundle at '$APP'"

checked=0
while IFS= read -r executable; do
  name="${executable#"$APP/"}"
  # codesign prints nothing for a signature with no entitlement, and
  # fails when it cannot read a signature. The second is not a pass.
  if ! entitlements="$(codesign --display --entitlements - --xml "$executable" 2>/dev/null)"; then
    fail "codesign cannot read the signature of $name: $(codesign --display "$executable" 2>&1 | tail -n 1)"
  fi
  if [[ -n "$entitlements" ]]; then
    fail "$name is signed with entitlements, and no executable of Vapor may have one: $entitlements"
  fi
  checked=$((checked + 1))
done < <(find "$APP/Contents" -type f -perm -u+x | sort)

((checked > 0)) || fail "$APP holds no executable"
echo "[verify-entitlements] $checked executables of $APP checked: none has an entitlement"
