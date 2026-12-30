#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# A commit runs this test, and git tells its hook which repository it is
# in. With those variables the git commands of a case would act on that
# repository. The names are the ones of version.sh.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true) \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_COMMON_DIR GIT_NAMESPACE GIT_PREFIX GIT_CONFIG_PARAMETERS \
  GIT_CONFIG_COUNT
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

TEST_ROOT="$(mktemp -d)"
trap 'rm -rf "$TEST_ROOT"' EXIT

# A `gh` that knows two requests, the read of the setting and the read
# of the releases, and gives the answers of the case. It refuses each
# other request, so a gate that changes something fails every case.
mkdir -p "$TEST_ROOT/gh"
cat >"$TEST_ROOT/gh/gh" <<'GH'
#!/usr/bin/env bash
case "$*" in
  "api repos/{owner}/{repo}/immutable-releases --jq .enabled")
    echo "$FAKE_ANSWER"
    [[ -z "$FAKE_ERROR" ]] || { echo "$FAKE_ERROR" >&2; exit 1; }
    ;;
  "api --paginate --slurp repos/{owner}/{repo}/releases?per_page=100")
    [[ -n "$FAKE_RELEASES" ]] || { echo "gh: HTTP 503" >&2; exit 1; }
    echo "$FAKE_RELEASES"
    ;;
  *)
    echo "not a read of the gate: $*" >&2
    exit 1
    ;;
esac
GH
chmod +x "$TEST_ROOT/gh/gh"

# What the gate needs before its first leg, and no `gh`.
mkdir -p "$TEST_ROOT/no-gh"
for tool in bash dirname; do
  ln -s "$(command -v "$tool")" "$TEST_ROOT/no-gh/$tool"
done

# The releases of a repository with one published release, which holds
# an installer.
ONE_INSTALLER='[[{"tag_name": "v0.2.0", "draft": false, "published_at": "2026-01-01T00:00:00Z", "assets": [{"name": "Vapor-macos-arm64.pkg"}]}]]'

# make_tree <case>: a tree with the gate that ships, where each leg only
# writes its name down. The leg whose line is in RED_LEG fails, and the
# one in AT_LEG runs the command in THEN.
make_tree() {
  local tree="$TEST_ROOT/$1" leg
  mkdir -p "$tree/scripts" "$tree/tools/vm" "$tree/core/daemon/tests/published/0.2.0"
  echo '[{"version": "0.2.0", "sha256": ""}]' >"$tree/tools/vm/published.json"
  echo '{}' >"$tree/core/daemon/tests/published/0.2.0/folders.json"
  echo "${VERSION_OF_THE_TREE:-0.4.0}" >"$tree/VERSION"
  [[ -z "${NOT_RECORDED:-}" ]] || rm -r "$tree/core/daemon/tests/published/0.2.0"
  cp "$ROOT_DIR/scripts/release.sh" "$ROOT_DIR/scripts/rollback.sh" "$tree/scripts/"
  # The legs of this tree do nothing, so the gate is no heavy job here.
  echo 'vapor_heavy_script() { :; }' >"$tree/scripts/heavy.sh"
  for leg in e2e format lint test soak perf vm; do
    cat >"$tree/scripts/$leg.sh" <<LEG
#!/usr/bin/env bash
echo "$leg \$*" >>"$tree/legs"
[[ "\$*" != "--providers" ]] || printf '%s\n' \${PROVIDERS:-filesystem gdrive}
[[ "$leg \$*" != "\${AT_LEG:-none}" ]] || eval "\$THEN"
[[ "$leg" != "\${CHANGES_A_FILE:-none}" ]] || echo changed >>"$tree/file"
[[ "$leg" != "\${TAKES_IT_BACK:-none}" ]] || git -C "$tree" checkout --quiet -- .
[[ "$leg \$*" != "\${RED_LEG:-none}" ]]
LEG
    chmod +x "$tree/scripts/$leg.sh"
  done
}

# gate <case> <PATH> [<setting>] [<error of its read>] [<releases>] [<option of the gate>]...
# Runs the gate in the tree of the case, and makes that tree first when
# it is not there. With no releases GitHub does not answer that read. Sets
# `said`, `status`, and `legs`.
gate() {
  local tree="$TEST_ROOT/$1"
  [[ -d "$tree" ]] || make_tree "$1"
  : >"$tree/legs"
  said="$(PATH="$2" FAKE_ANSWER="${3:-}" FAKE_ERROR="${4:-}" FAKE_RELEASES="${5:-}" \
    "$BASH" "$tree/scripts/release.sh" "${@:6}" 2>&1)" && status=0 || status=$?
  legs="$(<"$tree/legs")"
}

refuses() {
  [[ "$status" == 1 ]] || fail "exit $status, expected 1: $said"
  [[ "$said" == *"$1"* ]] || fail "expected '$1' in: $said"
  [[ -z "$legs" ]] || fail "a leg ran after the refusal: $legs"
}

passes() {
  [[ "$status" == 0 ]] || fail "exit $status, expected 0: $said"
  local expected
  expected="$(printf '%s\n' "vm --setup --installers" "e2e --drive-check" "${WITH_A_LINK[@]}" "${WITHOUT_ONE[@]}")"
  [[ "$(grep -v -- --providers <<<"$legs")" == "$expected" ]] ||
    fail "expected the legs with a link first, then the others: $legs"
}

no_release_with_an_installer_passes() {
  gate first "$TEST_ROOT/gh:$PATH" true "" '[[]]'
  passes
}

the_last_release_is_one_that_an_update_starts_from() {
  gate listed "$TEST_ROOT/gh:$PATH" true "" "$ONE_INSTALLER"
  passes
}

# 0.2.0 is in the list of the tree, and 0.2.0-rc.1 and 0.2.01 are not it.
a_release_that_no_test_updates_from_stops_the_gate() {
  local version
  for version in 0.3.0 0.2.0-rc.1 0.2.01; do
    gate unlisted "$TEST_ROOT/gh:$PATH" true "" "${ONE_INSTALLER/v0.2.0/v$version}"
    refuses "v$version is published, and tools/vm/published.json does not name it"
    refuses "./scripts/vm.sh --only V173"
  done
}

a_release_with_no_recorded_state_stops_the_gate() {
  NOT_RECORDED=1 gate unrecorded "$TEST_ROOT/gh:$PATH" true "" "$ONE_INSTALLER"
  refuses "core/daemon/tests/published/ has no state of it"
}

# Its install would update no daemon, so each scenario of an update is a skip.
a_version_that_is_published_stops_the_gate() {
  VERSION_OF_THE_TREE=0.2.0 gate published "$TEST_ROOT/gh:$PATH" true "" "$ONE_INSTALLER"
  refuses "the version 0.2.0 is published already"
}

an_installer_that_does_not_come_stops_the_gate() {
  RED_LEG="vm --setup --installers" gate offline "$TEST_ROOT/gh:$PATH" true "" "$ONE_INSTALLER"
  [[ "$status" == 1 && "$legs" == "vm --setup --installers" ]] || fail "exit $status, legs: $legs"
}

unreadable_releases_stop_the_gate() {
  gate unreadable "$TEST_ROOT/gh:$PATH" true
  refuses "gh: HTTP 503"
  refuses "cannot read whether a published release holds an installer"
}

the_setting_off_stops_the_gate() {
  gate off "$TEST_ROOT/gh:$PATH" false
  refuses "immutable releases is off"
}

# The answer of GitHub to a sign-in that is no admin, and, by its
# documents, also for a setting that is off. `gh` prints the body too.
a_404_stops_the_gate() {
  gate not-found "$TEST_ROOT/gh:$PATH" '{"message":"Not Found","status":"404"}' "gh: Not Found (HTTP 404)"
  refuses "gh: Not Found (HTTP 404)"
  refuses "the setting is off, or the sign-in of gh is not an admin"
}

no_sign_in_stops_the_gate() {
  gate no-sign-in "$TEST_ROOT/gh:$PATH" "" "To get started with GitHub CLI, please run:  gh auth login"
  refuses "gh auth login"
  refuses "cannot read the immutable releases setting"
}

no_gh_stops_the_gate() {
  gate no-command "$TEST_ROOT/no-gh"
  refuses "gh: command not found"
  refuses "cannot read the immutable releases setting"
}

TOOLS=(rustc cargo swift tart sw_vers)

# make_checkout <case>: the tree of the case as a commit of a repository.
# The gate finds the tools of the test there, each with the version in a
# file of its name.
make_checkout() {
  local tree="$TEST_ROOT/$1" tool
  make_tree "$1"
  mkdir -p "$TEST_ROOT/tools-$1"
  for tool in "${TOOLS[@]}"; do
    echo 1 >"$TEST_ROOT/tools-$1/$tool.version"
    printf '#!/usr/bin/env bash\necho "%s $(<"%s")"\n' "$tool" "$TEST_ROOT/tools-$1/$tool.version" \
      >"$TEST_ROOT/tools-$1/$tool"
    chmod +x "$TEST_ROOT/tools-$1/$tool"
  done
  echo first >"$tree/file"
  printf '%s\n' .vapor/ /legs >"$tree/.gitignore"
  git -C "$tree" init --quiet
  commit_all "$1"
}

commit_all() {
  git -C "$TEST_ROOT/$1" add -A
  git -C "$TEST_ROOT/$1" -c user.name=test -c user.email=test@example.com \
    -c commit.gpgsign=false commit --quiet -m change
}

# again <case> [<option of the gate>]...: the gate in that checkout, with
# a repository that has no installer yet.
again() {
  gate "$1" "$TEST_ROOT/tools-$1:$TEST_ROOT/gh:$PATH" true "" '[[]]' "${@:2}"
}

# The legs in their order: first those that need a good link.
PERF="perf --provider gdrive --budgets maintainer-mac-gdrive --no-skip"
SOAK="soak --provider gdrive --duration 30m --seed 7 --mode two-way --load steady --throttle walk --no-skip"
SOAK+=" --faults crash,crash-mid-transfer,freeze,pause-resume,throttle-walk,config-reload,network-cut"
PERSON="soak --load person --people 2 --provider gdrive --duration 15m --seed 7 --no-skip"
WITH_A_LINK=("$PERF" "e2e --provider gdrive" "vm --drive" "$SOAK" "$PERSON")
WITHOUT_ONE=("format check" "lint " "test " "e2e --provider filesystem" "vm --e2e" "vm ")
CAN_STOP="The gate can stop now"

# stopped <case> [<leg>]: a checkout whose gate stopped at that leg, or at
# the soak cell.
stopped() {
  local leg="${2:-$SOAK}"
  make_checkout "$1"
  RED_LEG="$leg" again "$1"
  [[ "$status" == 1 ]] || fail "the gate went on after a red leg: $said"
  [[ "$legs" == *"$leg" ]] || fail "a leg ran after the red one: $legs"
}

# ran <leg>..., each with its options: these legs ran and no other one.
# The checks before the first leg are not in the list, and always run.
ran() {
  local expected
  expected="$(printf '%s\n' "vm --setup --installers" "e2e --drive-check" "$@")"
  [[ "$status" == 0 ]] || fail "exit $status, expected 0: $said"
  [[ "$(grep -v -- --providers "$TEST_ROOT/$checkout/legs")" == "$expected" ]] ||
    fail "expected the legs $expected, got $legs"
}

every_leg_ran() {
  ran "${WITH_A_LINK[@]}" "${WITHOUT_ONE[@]}"
  [[ "$said" != *"not run in this call"* ]] || fail "a leg did not run: $said"
}

resume_goes_on_at_the_red_leg() {
  local checkout=goes-on
  stopped "$checkout"
  again "$checkout" --resume
  ran "$SOAK" "$PERSON" "${WITHOUT_ONE[@]}"
  [[ "$said" == *"[release] e2e --provider gdrive: passed on this tree at 2"*", so it does not run again"* ]] ||
    fail "the leg has no line: $said"
  [[ "$said" == *"not run in this call, because each one passed on this tree before: perf --provider gdrive (the Google Drive cases) (2"*"; e2e --provider gdrive (2"*"; vm --drive (the app against Google Drive, in a guest) (2"* ]] ||
    fail "the last line does not name the legs: $said"
  # The end of a gate is a pass like any other.
  again "$checkout" --resume
  ran
}

# The Mac leaves the good link when the gate says so. What is left runs at
# another place, and nothing that needs the link.
the_gate_says_when_the_link_can_go() {
  local checkout=leaves
  stopped "$checkout" "format check"
  [[ "$legs" == *"$PERSON"$'\n'"format check" ]] || fail "a leg with a link is missing: $legs"
  [[ "$said" == *"soak --load person"*"$CAN_STOP"*"[release] format (check)"* ]] ||
    fail "the gate does not say it between the two parts: $said"
  again "$checkout" --resume
  ran "${WITHOUT_ONE[@]}"
}

# The time that counts is the one of the oldest pass, also when an earlier
# call has it.
the_gate_names_the_time_of_the_oldest_pass() {
  local checkout=oldest records
  stopped "$checkout"
  records="$TEST_ROOT/$checkout/.vapor/release/passed"
  awk -F '\t' -v OFS='\t' '{ $5 = "2026-01-02 03:04"; print }' "$records" >"$records.new"
  mv "$records.new" "$records"
  again "$checkout" --resume
  ran "$SOAK" "$PERSON" "${WITHOUT_ONE[@]}"
  [[ "$said" == *"$CAN_STOP"*"within 12 hours of 2026-01-02 03:04"* ]] || fail "not the time of the oldest pass: $said"
}

cannot_stop() {
  [[ "$status" == 0 ]] || fail "exit $status, expected 0: $said"
  [[ "$said" != *"$CAN_STOP"* ]] || fail "the gate says that it can stop: $said"
  [[ "$said" == *"soak --load person"*"do not stop the gate here"*"[release] format (check)"* ]] ||
    fail "the gate does not say that it cannot stop: $said"
}

# With a change in the checkout --resume knows nothing. A change that is
# gone again took the record of the legs that ran with it.
a_changed_checkout_cannot_stop() {
  local checkout=cannot-stop
  make_checkout "$checkout"
  echo second >"$TEST_ROOT/$checkout/file"
  again "$checkout"
  every_leg_ran
  cannot_stop
  git -C "$TEST_ROOT/$checkout" checkout --quiet -- .
  AT_LEG="$PERSON" THEN="echo changed >>'$TEST_ROOT/$checkout/file'" again "$checkout"
  cannot_stop
  git -C "$TEST_ROOT/$checkout" checkout --quiet -- .
  CHANGES_A_FILE=vm TAKES_IT_BACK=soak again "$checkout"
  cannot_stop
}

# 13 hours pass while the soak cell runs.
passes_that_get_old_cannot_stop() {
  local checkout=get-old
  stopped "$checkout"
  export TEST_ROOT
  export -f move_the_records
  AT_LEG="$SOAK" THEN="move_the_records $checkout $((13 * 60 * 60))" again "$checkout" --resume
  cannot_stop
  again "$checkout" --resume
  ran "${WITH_A_LINK[@]:0:3}"
}

another_version_of_a_tool_cannot_stop() {
  local checkout=new-tool
  make_checkout "$checkout"
  AT_LEG="$SOAK" THEN="echo 2 >'$TEST_ROOT/tools-$checkout/swift.version'" again "$checkout"
  cannot_stop
  again "$checkout" --resume
  every_leg_ran
}

# Nobody has to add a new provider to the gate. It needs the link until
# somebody says that it does not.
a_new_provider_runs_with_the_link() {
  local checkout=new-provider
  make_checkout "$checkout"
  PROVIDERS="filesystem gdrive another" again "$checkout"
  ran "${WITH_A_LINK[@]:0:2}" "e2e --provider another" "${WITH_A_LINK[@]:2}" "${WITHOUT_ONE[@]}"
}

# A link that is too slow makes the first leg red. No other leg costs its
# time then, and the leg runs again when the link is good.
a_red_first_leg_stops_the_gate_at_once() {
  local checkout=slow-link
  make_checkout "$checkout"
  RED_LEG="$PERF" again "$checkout"
  [[ "$status" == 1 ]] || fail "the gate went on after a red leg: $said"
  [[ "$legs" == "vm --setup --installers"$'\n'"e2e --drive-check"$'\n'"$PERF" ]] || fail "another leg ran: $legs"
  again "$checkout" --resume
  every_leg_ran
}

no_option_means_every_leg() {
  local checkout=no-option
  stopped "$checkout"
  again "$checkout"
  every_leg_ran
}

# The leg passed one time, and is red in a later gate.
a_pass_of_an_earlier_gate_hides_no_red_leg() {
  local checkout=red-later
  make_checkout "$checkout"
  again "$checkout"
  RED_LEG="lint " again "$checkout"
  [[ "$status" == 1 ]] || fail "the gate went on after a red leg: $said"
  again "$checkout" --resume
  ran "${WITHOUT_ONE[@]:1}"
}

another_tree_starts_at_the_beginning() {
  local checkout=another-tree
  stopped "$checkout"
  echo second >"$TEST_ROOT/$checkout/file"
  commit_all "$checkout"
  again "$checkout" --resume
  every_leg_ran
}

a_change_in_the_checkout_starts_at_the_beginning() {
  local checkout=dirty change
  stopped "$checkout"
  for change in file a-new-file; do
    echo second >"$TEST_ROOT/$checkout/$change"
    again "$checkout" --resume
    every_leg_ran
    [[ "$said" == *"the checkout has a change in it, so every leg runs"* ]] ||
      fail "the gate does not say why: $said"
    git -C "$TEST_ROOT/$checkout" checkout --quiet -- .
    git -C "$TEST_ROOT/$checkout" clean --quiet -fd
  done
}

# What passed with a change in the checkout says nothing about the tree.
a_leg_that_changes_a_file_gets_no_record() {
  local checkout=changes
  make_checkout "$checkout"
  CHANGES_A_FILE=test RED_LEG="vm --e2e" again "$checkout"
  git -C "$TEST_ROOT/$checkout" checkout --quiet -- .
  again "$checkout" --resume
  ran "${WITHOUT_ONE[@]:2}"
}

# Tier 1 starts with the change of the leg before it, and the change is
# gone when it ends.
a_leg_that_starts_with_a_change_gets_no_record() {
  local checkout=starts-with
  make_checkout "$checkout"
  CHANGES_A_FILE=lint TAKES_IT_BACK=test RED_LEG="vm --e2e" again "$checkout"
  [[ "$said" == *"[release] test (Tier 1): a file of the checkout changed"* ]] ||
    fail "the leg has no line: $said"
  again "$checkout" --resume
  ran "lint " "test " "vm --e2e" "vm "
}

other_tools_start_at_the_beginning() {
  local checkout=tools
  local tool
  stopped "$checkout"
  for tool in "${TOOLS[@]}"; do
    echo 2 >"$TEST_ROOT/tools-$checkout/$tool.version"
    again "$checkout" --resume
    every_leg_ran
  done
}

# The leg is red in a later call, and then the clock goes back.
a_red_leg_takes_its_old_pass_away() {
  local checkout=red-again
  stopped "$checkout" "vm "
  move_the_records "$checkout" $((13 * 60 * 60))
  RED_LEG="lint " again "$checkout" --resume
  move_the_records "$checkout" $((-2 * 60 * 60))
  again "$checkout" --resume
  [[ "$legs" == *$'\n'"lint "$'\n'* && "$legs" != *"vm --e2e"* ]] ||
    fail "expected lint and not the leg of the disk images: $legs"
}

# moves the records <seconds> back.
move_the_records() {
  local records="$TEST_ROOT/$1/.vapor/release/passed"
  awk -F '\t' -v OFS='\t' -v by="$2" '{ $1 -= by; print }' "$records" >"$records.new"
  mv "$records.new" "$records"
}

a_pass_counts_for_twelve_hours() {
  local checkout=old
  stopped "$checkout"
  move_the_records "$checkout" $((12 * 60 * 60 - 600))
  again "$checkout" --resume
  ran "$SOAK" "$PERSON" "${WITHOUT_ONE[@]}"
  move_the_records "$checkout" 1200
  again "$checkout" --resume
  # The legs of the second gate are young enough.
  ran "${WITH_A_LINK[@]:0:3}"
  # A clock that went back.
  move_the_records "$checkout" $((-24 * 60 * 60))
  again "$checkout" --resume
  every_leg_ran
}

run_cases release-test "$TEST_ROOT" \
  no_release_with_an_installer_passes \
  the_last_release_is_one_that_an_update_starts_from \
  a_release_with_no_recorded_state_stops_the_gate \
  a_version_that_is_published_stops_the_gate \
  a_release_that_no_test_updates_from_stops_the_gate \
  an_installer_that_does_not_come_stops_the_gate \
  unreadable_releases_stop_the_gate \
  the_setting_off_stops_the_gate \
  a_404_stops_the_gate \
  no_sign_in_stops_the_gate \
  no_gh_stops_the_gate \
  resume_goes_on_at_the_red_leg \
  the_gate_says_when_the_link_can_go \
  the_gate_names_the_time_of_the_oldest_pass \
  a_changed_checkout_cannot_stop \
  passes_that_get_old_cannot_stop \
  another_version_of_a_tool_cannot_stop \
  a_new_provider_runs_with_the_link \
  a_red_first_leg_stops_the_gate_at_once \
  no_option_means_every_leg \
  a_pass_of_an_earlier_gate_hides_no_red_leg \
  another_tree_starts_at_the_beginning \
  a_change_in_the_checkout_starts_at_the_beginning \
  a_leg_that_changes_a_file_gets_no_record \
  a_leg_that_starts_with_a_change_gets_no_record \
  a_red_leg_takes_its_old_pass_away \
  other_tools_start_at_the_beginning \
  a_pass_counts_for_twelve_hours

echo "[release-test] OK"
