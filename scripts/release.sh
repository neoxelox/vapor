#!/usr/bin/env bash
# The release gate: everything a release must pass, run by hand on the
# maintainer's machine on the release commit that ./scripts/version.sh
# made, before its branch is pushed, so the tree that it tests is the
# tree that merges. The immutable releases setting of the repository
# and the last release with an installer (both read with the
# maintainer's gh). Then the legs that need a good link: the latency
# cases against Google Drive, the e2e suite there, the app against it in
# a macOS guest, one soak cell of 30 minutes, and 15 minutes of what a
# person does with files. Then the legs that need none: format, lint,
# the Tier 1 suite, the e2e suite with a cloud folder on the disk, the
# e2e scenarios that no contributor's Mac runs in a macOS guest, and the
# Tier VM suite, which installs the release's installer in a macOS guest. The
# gate can stop between the two parts and go on at another place
# (--resume). The Google Drive legs need the
# dedicated test account: its sign-in (VAPOR_E2E_GDRIVE_TOKEN) and the
# OAuth client (VAPOR_GDRIVE_CLIENT_ID, VAPOR_GDRIVE_CLIENT_SECRET),
# exported or in .env. They never run in CI and never against a personal
# account. The three legs in a guest need Tart and the guest image
# (./scripts/vm.sh --setup).
# A missing leg fails the gate: a release is not good to go until every
# provider and the installed app have run.
#
# Usage: ./scripts/release.sh [--resume] [--previous <installer>]
#
# `--resume` goes on where a gate stopped. The gate writes down each leg
# that passed, with the tree that it tested, the versions of the tools,
# and the time, in .vapor/release/passed. With --resume a leg does not run
# again when it passed on exactly this tree, with the same tools, in the
# last 12 hours. A checkout with a change in it starts at the beginning,
# and so does a gate without --resume. The checks before the first leg
# always run. The last line names each leg that did not run.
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
resume=0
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
    --resume)
      resume=1
      shift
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

# A record is one line: when the leg passed, the tree, the tools, the
# command of the leg, and the time in words.
RECORDS="$ROOT_DIR/.vapor/release/passed"
KEPT_SECONDS=$((12 * 60 * 60))
not_run=()
# The command of each leg so far. A red leg ends the gate.
so_far=()

# The tree that is checked out. Nothing when a file differs from it, when
# git does not know a file, or when git gives no answer: then no record is
# about what is here.
tree_now() {
  [[ -z "$(git -C "$ROOT_DIR" status --porcelain --untracked-files=normal 2>/dev/null || echo "no answer")" ]] || return 0
  git -C "$ROOT_DIR" rev-parse --verify --quiet "HEAD^{tree}" 2>/dev/null || true
}

tools_now() {
  local tool
  for tool in "rustc --version" "cargo --version" "swift --version" "tart --version" sw_vers; do
    # Two words where there are two.
    # shellcheck disable=SC2086
    (cd "$ROOT_DIR" && $tool 2>/dev/null) || echo "no $tool"
  done | tr -s '\n\t' '  '
}

# Sets `passed_at` to the time in words at which the leg $1 passed on this
# tree, or to nothing.
look_for_a_record() {
  passed_at=""
  [[ -n "$tree" && -f "$RECORDS" ]] || return 0
  # A file can change while the gate runs.
  [[ "$(tree_now)" == "$tree" ]] || return 0
  # A time that comes later than now says nothing.
  passed_at="$(awk -F '\t' -v now="$(date +%s)" -v kept="$KEPT_SECONDS" \
    -v tree="$tree" -v tools="$tools" -v leg="$1" '
    $2 == tree && $3 == tools && $4 == leg && $1 <= now && now - $1 <= kept { at = $5 }
    END { print at }' "$RECORDS")"
}

# Sets `oldest_at` to the time in words of the oldest pass so far, or to
# nothing when --resume would run one of these legs again. A leg cannot
# know that at its own end: a pass gets too old while the gate runs, and a
# tool can get another version.
look_for_every_record() {
  local tools what
  oldest_at=""
  tools="$(tools_now)"
  for what in "${so_far[@]}"; do
    look_for_a_record "$what"
    if [[ -z "$passed_at" ]]; then
      oldest_at=""
      return 0
    fi
    [[ -n "$oldest_at" && "$oldest_at" < "$passed_at" ]] || oldest_at="$passed_at"
  done
}

# leg <name> <command> [<argument>...]: runs one leg, or says that it
# passed already.
leg() {
  local name="$1" what="${of_the_leg:-}" before
  shift
  what="$*$what"
  so_far+=("$what")
  look_for_a_record "$what"
  if [[ -n "$passed_at" ]]; then
    echo
    echo "[release] $name: passed on this tree at $passed_at, so it does not run again"
    not_run+=("$name ($passed_at)")
    return 0
  fi
  step "$name"
  # The leg can be red now, and the clock can go back after that.
  if [[ -f "$RECORDS" ]]; then
    awk -F '\t' -v leg="$what" '$4 != leg' "$RECORDS" >"$RECORDS.new"
    mv "$RECORDS.new" "$RECORDS"
  fi
  before="$(tree_now)"
  "$@"
  if [[ -z "$tree" ]]; then
    return 0
  elif [[ "$before" != "$tree" || "$(tree_now)" != "$tree" ]]; then
    echo "[release] $name: a file of the checkout changed since the start of the gate, so --resume will run this leg again"
  else
    mkdir -p "$(dirname "$RECORDS")"
    printf '%s\t%s\t%s\t%s\t%s\n' "$(date +%s)" "$tree" "$tools" "$what" \
      "$(date '+%Y-%m-%d %H:%M')" >>"$RECORDS"
  fi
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
    [[ "$resume" -eq 0 ]] || again=" --resume"
    echo "  ./scripts/release.sh${again:-} --previous .context/previous/$installer"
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

tree="$(tree_now)"
tools="$(tools_now)"
if [[ "$resume" -eq 0 ]]; then
  # A leg that passed once and is red in this run must not count later.
  rm -f "$RECORDS"
fi
if [[ -z "$tree" ]]; then
  step "the checkout has a change in it, so every leg runs, and --resume will not know what passed"
fi

# What a user waits for with a cloud folder in Google Drive, gated by
# the budgets that rounds on the maintainer's Mac measured. A figure
# over its budget names the rate-limited answers of its run. This is the
# one leg that needs a fast link, so it runs first. The leg measures the
# link before its cases, and a slow one ends it with that reason. The
# legs after it need a link that is steady: a scenario sends 24 MiB
# within its limit, and a stall of some seconds can make one red.
leg "perf --provider gdrive (the Google Drive cases)" \
  "$ROOT_DIR/scripts/perf.sh" --provider gdrive --budgets maintainer-mac-gdrive --no-skip

# The provider that needs no link. Each other one that the harness knows
# runs here, and this one runs below.
ON_THE_DISK="filesystem"
providers="$("$ROOT_DIR/scripts/e2e.sh" --providers)"
for provider in $providers; do
  if [[ "$provider" != "$ON_THE_DISK" ]]; then
    leg "e2e --provider $provider" "$ROOT_DIR/scripts/e2e.sh" --provider "$provider"
  fi
done

# The installed app with the account of the leg above: the setup, sync in
# both directions, a sign-out, and a sign-in that Google refuses.
leg "vm --drive (the app against Google Drive, in a guest)" "$ROOT_DIR/scripts/vm.sh" --drive

# The same cell each release, so a change in what it costs or finds is
# the change of the release: two-way, steady load, every fault that
# Google Drive takes, the throttle inputs on a walk (the throttle-walk
# fault moves them), seed 7. A violation or a busy account fails it.
# The network-cut fault judges SLO-4: the rate of failed attempts of
# the daemon after its route to Google Drive comes back. A leg that this
# host cannot run fails the gate (--no-skip), here and in perf.
leg "soak --provider gdrive (30 minutes)" \
  "$ROOT_DIR/scripts/soak.sh" --provider gdrive --duration 30m --seed 7 \
  --mode two-way --load steady --throttle walk --no-skip \
  --faults crash,crash-mid-transfer,freeze,pause-resume,throttle-walk,config-reload,network-cut

# What people do with files on two devices, in short stories. Both sides
# have to be right after each one, with no scan. The same stories each
# release. A fault that has a task is named and does not fail the gate.
leg "soak --load person --provider gdrive (15 minutes)" \
  "$ROOT_DIR/scripts/soak.sh" --load person --people 2 --provider gdrive \
  --duration 15m --seed 7 --no-skip

look_for_every_record
if [[ -n "$oldest_at" ]]; then
  step "from here on no leg needs a good link. The gate can stop now (Ctrl-C) and go on at another place with --resume, on this tree and within 12 hours of $oldest_at"
else
  step "from here on no leg needs a good link, but do not stop the gate here: --resume would run a leg before this line again"
fi

# check, not apply: a gate that reformats would pass on a tree that is
# not the release commit, which is the tree that merges.
leg "format (check)" "$ROOT_DIR/scripts/format.sh" check
leg "lint" "$ROOT_DIR/scripts/lint.sh"
leg "test (Tier 1)" "$ROOT_DIR/scripts/test.sh"

for provider in $providers; do
  if [[ "$provider" == "$ON_THE_DISK" ]]; then
    leg "e2e --provider $provider" "$ROOT_DIR/scripts/e2e.sh" --provider "$provider"
  fi
done

# The e2e legs skip these by name: no Mac of a contributor attaches a
# disk image or installs a real job for a test. A skip in the guest fails
# the gate.
leg "e2e in a guest (each scenario that no contributor's Mac runs)" "$ROOT_DIR/scripts/vm.sh" --e2e

# Another installer under the same path is another test.
if [[ ${#previous[@]} -gt 0 ]]; then
  of_the_leg=" $(git hash-object --no-filters -- "${previous[1]}")"
fi
leg "vm (Tier VM)" "$ROOT_DIR/scripts/vm.sh" ${previous[@]+"${previous[@]}"}

echo
echo "[release] every gate passed for providers: $(echo $providers | tr '\n' ' '), the Google Drive latency cases, the app against Google Drive in a guest, the e2e scenarios with a disk image in a guest, the Google Drive soak cell, the stories of a person on Google Drive, and Tier VM"
if [[ ${#previous[@]} -eq 0 ]]; then
  echo "[release] Tier VM skipped its scenarios of an update: no published release holds an installer yet"
fi
if [[ ${#not_run[@]} -gt 0 ]]; then
  echo "[release] not run in this call, because each one passed on this tree before:$(printf ' %s;' "${not_run[@]}")"
fi
