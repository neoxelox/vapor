#!/usr/bin/env bash
# The release gate: everything a release must pass, run by hand on the
# maintainer's machine on the release commit that ./scripts/version.sh
# made, before its branch is pushed, so the tree that it tests is the
# tree that merges. The immutable releases setting of the repository
# and the last release with an installer (both read with the
# maintainer's gh), format, lint, the Tier 1 suite, the e2e suite once
# per provider the harness knows, the app against Google Drive in a
# macOS guest, the e2e scenarios that attach a disk image in a macOS
# guest, one soak cell of 30 minutes against Google Drive, the latency
# cases against Google Drive, and the Tier VM suite, which installs the
# release's installer in a macOS guest. The Google Drive legs need the
# dedicated test account: its sign-in (VAPOR_E2E_GDRIVE_TOKEN) and the
# OAuth client (VAPOR_GDRIVE_CLIENT_ID, VAPOR_GDRIVE_CLIENT_SECRET),
# exported or in .env. They never run in CI and never against a personal
# account. The three legs in a guest need Tart and the guest image
# (./scripts/vm.sh --setup).
# A missing leg fails the gate: a release is not good to go until every
# provider and the installed app have run.
#
# Usage: ./scripts/release.sh [--previous <installer>]
#
# `--previous` gives the installer of the last release to Tier VM, for
# its scenarios of an update and a rollback. Without it the gate stops
# when a published release holds an installer, and says how to get it.
# While none does, those scenarios are a skip, and the last line of the
# gate names the skip.
# Process: docs/operations/release-process.md.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export VAPOR_ENV="dev"

# The loop below uses the arguments up, and the job gets them again.
arguments=("$@")
previous=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --previous)
      # Checked here and not at the Tier VM leg, which runs last: a
      # value such as --help would end that leg with its usage text.
      if [[ $# -lt 2 || ! -f "$2" || "$2" != *.pkg ]]; then
        echo "[release] --previous needs an installer: a file whose name ends with .pkg"
        exit 2
      fi
      previous=(--previous "$2")
      shift 2
      ;;
    -h | --help)
      awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      echo "[release] unknown option: $1 (see --help)"
      exit 2
      ;;
  esac
done

# The whole gate is one job: its legs measure times, and none of them
# waits for the job of another checkout.
# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script "guest build" "${BASH_SOURCE[0]}" ${arguments[@]+"${arguments[@]}"}

step() {
  echo
  echo "[release] $1"
}

# With the setting on, GitHub lets nobody change the files or the tag of
# a published release. The gate reads it because the release workflow
# cannot: only an admin of the repository can.
step "immutable releases: the setting of the repository"
if ! immutable="$(cd "$ROOT_DIR" && gh api "repos/{owner}/{repo}/immutable-releases" --jq .enabled)"; then
  echo "[release] cannot read the immutable releases setting, so the gate stops. The line above says why. HTTP 404 has two causes: the setting is off, or the sign-in of gh is not an admin of the repository. See docs/operations/release-process.md"
  exit 1
fi
if [[ "$immutable" != "true" ]]; then
  echo "[release] immutable releases is off, so the files and the tag of a published release could change, and the gate stops. An admin turns it on in the settings of the repository on GitHub: General, Releases, Enable release immutability. See docs/operations/release-process.md"
  exit 1
fi
echo "[release] immutable releases is on"

# Asked here and not at the Tier VM leg, which runs last, so a missing
# file does not cost the legs before it.
if [[ ${#previous[@]} -eq 0 ]]; then
  step "the installer of the last release"
  installer="Vapor-macos-arm64.pkg"
  if ! last="$("$ROOT_DIR/scripts/rollback.sh" --last "$installer")"; then
    echo "[release] cannot read whether a published release holds an installer, so the gate stops. The line above says why."
    exit 1
  fi
  if [[ -n "$last" ]]; then
    echo "[release] the gate has no installer of the last release, so it stops. The update tests of Tier VM install this build over that installer, and $last is published with one. Download it, and give it to the gate:"
    # Not in dist/: the Tier VM leg builds the installer of this version
    # there, under the same name.
    echo "  gh release download $last --pattern $installer --dir .context/previous --clobber"
    echo "  ./scripts/release.sh --previous .context/previous/$installer"
    exit 1
  fi
  echo "[release] no published release holds an installer yet"
fi

# The sign-in of the test account ends after 7 days. The gate asks
# Google first, so a sign-in that is missing or over stops the gate
# here and not after every other leg has run.
step "Google Drive leg: the sign-in of the test account"
if ! "$ROOT_DIR/scripts/e2e.sh" --drive-check; then
  echo "[release] the Google Drive leg cannot run, so the gate stops. The line above says why. A sign-in that is missing or over (it ends after 7 days) is renewed with ./scripts/e2e.sh --drive-sign-in; the OAuth client goes into .env. See docs/development/e2e-verification.md"
  exit 1
fi

# check, not apply: a gate that reformats would pass on a tree that is
# not the release commit, which is the tree that merges.
step "format (check)"
"$ROOT_DIR/scripts/format.sh" check
step "lint"
"$ROOT_DIR/scripts/lint.sh"
step "test (Tier 1)"
"$ROOT_DIR/scripts/test.sh"

providers="$("$ROOT_DIR/scripts/e2e.sh" --providers)"

for provider in $providers; do
  step "e2e --provider $provider"
  "$ROOT_DIR/scripts/e2e.sh" --provider "$provider"
done

# The installed app with the account of the leg above: the setup, sync in
# both directions, a sign-out, and a sign-in that Google refuses.
step "vm --drive (the app against Google Drive, in a guest)"
"$ROOT_DIR/scripts/vm.sh" --drive

# The e2e legs skip these by name: no Mac of a contributor attaches a
# disk image for a test. A skip in the guest fails the gate.
step "e2e in a guest (each scenario that attaches a disk image)"
"$ROOT_DIR/scripts/vm.sh" --e2e

# The same cell each release, so a change in what it costs or finds is
# the change of the release: two-way, steady load, every fault that
# Google Drive takes, the throttle inputs on a walk (the throttle-walk
# fault moves them), seed 7. A violation or a busy account fails it.
# The network-cut fault judges SLO-4: the rate of failed attempts of
# the daemon after its route to Google Drive comes back. A leg that this
# host cannot run fails the gate (--no-skip), here and in perf.
step "soak --provider gdrive (30 minutes)"
"$ROOT_DIR/scripts/soak.sh" --provider gdrive --duration 30m --seed 7 \
  --mode two-way --load steady --throttle walk --no-skip \
  --faults crash,crash-mid-transfer,freeze,pause-resume,throttle-walk,config-reload,network-cut

# What a user waits for with a cloud folder in Google Drive, gated by
# the budgets that rounds on the maintainer's Mac measured. A figure
# over its budget names the rate-limited answers of its run.
step "perf --provider gdrive (the Google Drive cases)"
"$ROOT_DIR/scripts/perf.sh" --provider gdrive --budgets maintainer-mac-gdrive --no-skip

step "vm (Tier VM)"
"$ROOT_DIR/scripts/vm.sh" ${previous[@]+"${previous[@]}"}

echo
echo "[release] every gate passed for providers: $(echo $providers | tr '\n' ' '), the app against Google Drive in a guest, the e2e scenarios with a disk image in a guest, the Google Drive soak cell, the Google Drive latency cases, and Tier VM"
if [[ ${#previous[@]} -eq 0 ]]; then
  echo "[release] Tier VM skipped its scenarios of an update: no published release holds an installer yet"
fi
