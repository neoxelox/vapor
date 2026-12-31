#!/usr/bin/env bash
set -euo pipefail

# scripts/search.sh decides whether a release has a new fault that only the
# random search shows. Each reason for a red verdict has a case where that
# reason alone is there, and each thing that is no reason has one too.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# A commit runs this test, and git tells its hook which repository it is
# in. With those variables the git commands here would act on that one.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true)
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT
mkdir "$fixture/logs"

# What the machines of a search leave behind: 18 with 19 000 programs each,
# and 28 red programs, which is the usual share. Nine machines a side ran each
# one 2 000 times more, and it was red 100 times on both sides.
#
#   found <folder> [<python that changes `seeds`, `here`, or `last`>]
#
# `seeds` is a list of [programs, {words: what is wrong}] for each machine.
# `here` and `last` are lists of [runs, {words: (times, what is wrong)}]. `again` is
# how many machines share the red programs.
found() {
  python3 -I - "$1" "${2:-}" <<'PY'
import pathlib
import sys

folder = pathlib.Path(sys.argv[1])
LOST = 'LOST "own s00004": 1 made, 0 removed or replaced, 0 left'
words = [f"{70 + n}:{70 + n}:0:false:0,1,{n}" for n in range(28)]
seeds = [[19_000, {}] for _ in range(18)]
for n, one in enumerate(words):
    # The list of the red programs has the order of the machines that found them.
    seeds[n * 18 // len(words)][1][one] = LOST
again = 9
here, last = ([[2_000 * len(words[n::again]), {}] for n in range(again)] for _ in "ab")
for n, one in enumerate(words):
    seed, _, rest = one.split(":", 2)
    for side in (here, last):
        side[n % 9][1][f"{seed}:{int(seed) + 7919}:{rest}"] = (100, LOST)
exec(sys.argv[2])
for name, side in (("search", seeds), ("search-here", here), ("search-last", last)):
    for n, machine in enumerate(side):
        (folder / f"{name}-{n}").mkdir(parents=True)
        if machine is None:
            continue
        ran, red = machine
        its_own = len(words[n::again])
        head = f"{ran} seeds from {n}" if side is seeds else f"{ran} runs of {its_own} programs, {ran // its_own} orders of each,"
        # A run with only a known fault is no red one.
        what = [(1, what) if side is seeds else what for what in red.values()]
        runs = sum(times for times, what in what if not what.startswith(("SWAPPED", "TRASHED")))
        lines = [f"## {head} in 1500.5s, {runs} red", "", "| The words of the run | Runs | What is wrong |", "|---|---|---|"]
        for one, what in red.items():
            times, what = (1, what) if side is seeds else what
            lines.append(f"| `{one}` | {times} | {what} |")
        (folder / f"{name}-{n}" / "summary.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
}

# verdict <folder> <green | red> <text that the verdict has>
# In a tree of the version `VERSION_HERE`. The cases run side by side, so each has its own.
VERSION_HERE=1.0.0-alpha.4
verdict() {
  local status=0
  mkdir -p "$1.tree/scripts"
  cp "$ROOT_DIR/scripts/search.sh" "$1.tree/scripts/"
  echo "$VERSION_HERE" >"$1.tree/VERSION"
  "$1.tree/scripts/search.sh" verdict "$1" "$1/verdict.md" >"$1/shown" || status=$?
  cat "$1/shown"
  [[ "$status" == "$([[ "$2" == green ]] && echo 0 || echo 1)" ]] || fail "status $status, and $2 is right"
  grep -qF "$3" "$1/shown" || fail "the verdict does not say: $3"
  cmp "$1/shown" "$1/verdict.md" || fail "the file is not what the script shows"
}

case_the_usual_red_programs_are_green() {
  found "$fixture/usual"
  verdict "$fixture/usual" green "342000 programs, 28 of them red (about 28 are usual)."
  [[ "$(grep -c '^| in the last release too |' "$fixture/usual/shown")" == 28 ]] || fail "not every program is in the table"
}

# 30 of 2 000 orders, and none on the last release.
case_a_new_fault_is_red() {
  found "$fixture/new" 'one = next(iter(last[0][1])); del last[0][1][one]; here[0][1][one] = (30, LOST)'
  # The backticks are a part of the text.
  # shellcheck disable=SC2016
  verdict "$fixture/new" red 'LOST in `70:70:0:false:0,1,0`: 30 of 2000 here, 0 of 2000 on the last release'
}

# For one version somebody reads a new loss in place of a green search.
case_for_one_version_a_new_loss_is_read_and_stops_nothing() {
  local lost='one, two = list(last[0][1])[:2]; del last[0][1][one]; here[0][1][one] = (30, LOST)'
  VERSION_HERE=1.0.0-alpha.3
  found "$fixture/read" "$lost"
  verdict "$fixture/read" green "This is no green search: 1 NEW to read before the tag."
  [[ "$(sed -n 3p "$fixture/read/shown")" == "**For 1.0.0-alpha.3 alone, a NEW loss does not make this job red."*"(owner, 2026-12-31).**" ]] ||
    fail "the first line does not say it: $(sed -n 3p "$fixture/read/shown")"
  # The backticks are a part of the text.
  # shellcheck disable=SC2016
  grep -qxF -- '- LOST in `70:70:0:false:0,1,0`: 30 of 2000 here, 0 of 2000 on the last release' "$fixture/read/shown" || fail "it does not name the loss"
  [[ "$(grep -m1 '^| [^V-]' "$fixture/read/shown")" == "| NEW | LOST"* ]] || fail "the loss is not the first one in the table"
  # Each other reason stays one, also next to such a loss.
  found "$fixture/endless" "$lost; here[0][1][two] = (40, 'RESTLESS at rest')"
  verdict "$fixture/endless" red "RESTLESS in"
  found "$fixture/differs" "$lost; here[0][1][two] = (40, 'DIFFERENT at the end')"
  verdict "$fixture/differs" red "DIFFERENT in"
  found "$fixture/panics" "$lost; seeds[0][1][two] = 'PANIC in a thread'"
  verdict "$fixture/panics" red "PANIC in"
  found "$fixture/noend" "$lost; seeds[0][1][two] = 'NO END in two minutes'"
  verdict "$fixture/noend" red "NO END in"
  found "$fixture/half" "$lost; seeds[3] = None"
  verdict "$fixture/half" red "these machines did not end their search: 3"
  found "$fixture/side" "$lost; last[2] = None"
  verdict "$fixture/side" red "these machines did not end the red programs again (last): 2"
  found "$fixture/none" "seeds = [[19_000, {}] for _ in seeds]; here = []; last = []"
  verdict "$fixture/none" red "the test sees nothing"
  # And no other version has it, however near its name is.
  for VERSION_HERE in 1.0.0-alpha.2 1.0.0-alpha.4 1.0.0-alpha.30 1.0.0-alpha.3.1 1.0.0 ""; do
    found "$fixture/of$VERSION_HERE" "$lost"
    verdict "$fixture/of$VERSION_HERE" red "| NEW | LOST"
    if grep -q "owner" "$fixture/of$VERSION_HERE/shown"; then fail "[$VERSION_HERE] has the exception"; fi
  done
}

# The last release has the fault, less often.
case_a_fault_that_came_much_more_often_is_red() {
  found "$fixture/more" 'one = next(iter(last[0][1])); last[0][1][one] = (50, LOST)'
  verdict "$fixture/more" red "| NEW | LOST"
}

# Another try has other seeds and does not name these programs again.
case_a_red_verdict_names_what_is_to_read_too() {
  found "$fixture/both" 'one, two = list(last[0][1])[:2]; del last[0][1][one]; del last[0][1][two]; here[0][1][one] = (30, LOST); here[0][1][two] = (4, LOST)'
  verdict "$fixture/both" red "somebody reads 1 of these programs"
}

case_a_rare_program_is_named_and_stops_nothing() {
  found "$fixture/rare" 'one = next(iter(last[0][1])); del last[0][1][one]; here[0][1][one] = (4, LOST)'
  verdict "$fixture/rare" green "| read it | LOST"
  grep -qF "somebody reads 1 of these programs" "$fixture/rare/shown" || fail "no word to a person"
  if grep -qF "No new fault." "$fixture/rare/shown"; then fail "it says that there is nothing to read"; fi
}

# One red run on the last release does not make a program old that is red much more
# often here, and it is no proof either.
case_a_program_that_is_red_more_often_here_is_one_to_read() {
  found "$fixture/often" 'one = next(iter(last[0][1])); last[0][1][one] = (1, LOST); here[0][1][one] = (12, LOST)'
  verdict "$fixture/often" green "| read it | LOST"
}

# Each program alone is a little more often red here, and all of them together are no
# chance.
case_many_programs_that_are_a_little_more_often_red_are_to_read() {
  found "$fixture/together" 'for side, times in ((here, 7), (last, 1)):
    for machine in side:
        machine[1] = {one: (times, LOST) for one in machine[1]}'
  verdict "$fixture/together" green 'together 196 red runs here, and 112 are usual'
  # 56 here and 28 there come by chance in about one search of 600.
  found "$fixture/chance" 'for side, times in ((here, 2), (last, 1)):
    for machine in side:
        machine[1] = {one: (times, LOST) for one in machine[1]}'
  verdict "$fixture/chance" green "**No new fault.**"
}

# Four programs are red in each order on both sides, and the last release had less time
# for them. The rate of each program is the same, and the sum of the runs is not.
case_a_program_that_ran_less_often_there_moves_no_sum() {
  found "$fixture/time" 'for side, orders in ((here, 2_000), (last, 1_800)):
    side[0] = [4 * orders, {one: (orders, LOST) for one in side[0][1]}]
    for machine in side[1:]:
        machine[1] = {one: (21 if side is here else 20, LOST) for one in machine[1]}'
  verdict "$fixture/time" green "**No new fault.**"
}

# The time was over in the middle of the last order: three of the four programs ran in
# it, and the last one did not.
case_an_order_that_not_every_program_had_is_no_fault() {
  found "$fixture/middle" 'for side in (here, last):
    one = next(iter(side[0][1])); side[0][0] = 7_999; side[0][1][one] = (2_000, LOST)'
  verdict "$fixture/middle" green "| 2000 of 2000 | 2000 of 2000 |"
  [[ "$(grep -c 'of 1999 |' "$fixture/middle/shown")" == 1 ]] || fail "not one program with an order less"
  # Two threads ended in another sequence, so another program had the last run there.
  found "$fixture/threads" 'words_of = list(here[0][1])
here[0][0] = last[0][0] = 7_997
here[0][1][words_of[1]] = (1_999, LOST); last[0][1][words_of[1]] = (2_000, LOST)'
  verdict "$fixture/threads" green "| 1999 of 1999 | 2000 of 2000 |"
}

# The first line is whole, and rows are missing.
case_a_cut_table_is_red() {
  # The rows of the known fault are still there, and they are no red runs.
  found "$fixture/cut" 'here[0][1]["70:9:0:false:0,1,0"] = (900, "SWAPPED: a has id-1, the object of b")'
  sed -i.old '/LOST/d' "$fixture/cut/search-here-0/summary.md"
  verdict "$fixture/cut" red "these machines did not end the red programs again (here): 0"
  found "$fixture/cutfirst" ''
  sed -i.old '/^| `7/d' "$fixture/cutfirst/search-3/summary.md"
  verdict "$fixture/cutfirst" red "these machines did not end their search: 3"
}

# What a machine found before it stopped says nothing about how often.
case_a_program_that_did_not_run_again_is_not_judged() {
  found "$fixture/stopped" ''
  sed -i.old 's/^## .*/## The search did not end/' "$fixture/stopped/search-here-0/summary.md"
  verdict "$fixture/stopped" red "| not judged | LOST"
  if grep -qE "together|in the last release too .* of 0 " "$fixture/stopped/shown"; then fail "it judges what did not run"; fi
}

# The order that the search found is red here for certain. It is no proof, so no
# side runs it again.
case_the_order_of_the_search_is_not_in_the_list() {
  found "$fixture/order" ''
  "$ROOT_DIR/scripts/search.sh" words "$fixture/order" "$fixture/order/list" >/dev/null
  if grep -q '^70:70:' "$fixture/order/list"; then fail "the list has the order of the search"; fi
  # The test takes the orders of a program in steps of this size.
  grep -q 'self.seed += count \* 7_919;' "$ROOT_DIR/core/daemon/src/runtime_drive_model_tests.rs" ||
    fail "the test counts the orders of a program in another way"
  grep -qx '70:7989:0:false:0,1,0' "$fixture/order/list" || fail "the list does not begin with the next order"
}

case_another_fault_of_the_same_program_counts() {
  found "$fixture/other" 'here[0][1]["70:7989:0:false:0,1,0"] = (100, LOST); here[1][1]["70:15908:0:false:0,1,0"] = (20, "RESTLESS at rest")'
  verdict "$fixture/other" red "RESTLESS in"
}

case_a_panic_is_red_also_when_it_is_old() {
  found "$fixture/panic" 'seeds[0][1][words[0]] = "PANIC in a thread"'
  verdict "$fixture/panic" red "PANIC in"
}

case_two_equal_files_are_no_fault() {
  found "$fixture/equal" 'seeds[0][1]["9:9:0:false:1"] = "SWAPPED: a has id-1, the object of b"; here[0][1]["70:7989:0:false:0,1,0"] = (100, LOST); here[0][1]["70:9:0:false:0,1,0"] = (400, "SWAPPED: a has id-1, the object of b")'
  verdict "$fixture/equal" green "28 of them red"
}

case_a_machine_that_did_not_end_is_red() {
  found "$fixture/ended" 'seeds[3] = None'
  verdict "$fixture/ended" red "these machines did not end their search: 3"
}

case_too_few_programs_are_red() {
  found "$fixture/few" 'seeds = [[10_000, red] for _, red in seeds]'
  verdict "$fixture/few" red "only 180000 programs ran"
}

# A test that sees nothing any more must not make a release green.
case_no_red_program_at_all_is_red() {
  found "$fixture/blind" 'seeds = [[19_000, {}] for _ in seeds]; here = []; last = []'
  verdict "$fixture/blind" red "no program was red, and about 28 are usual: the test sees nothing"
}

# So few are not usual, and the test still sees something.
case_a_test_that_sees_less_is_red() {
  found "$fixture/less" 'seeds = [[19_000, dict(list(red.items())[:n < 3])] for n, (_, red) in enumerate(seeds)]'
  verdict "$fixture/less" red "only 3 programs were red, and about 28 are usual: the test sees less than it did"
}

# With fewer red programs than machines, each program has a machine and no machine is
# missing.
case_few_red_programs_need_few_machines() {
  found "$fixture/small" 'words = words[:8]; again = 8
seeds = [[11_200, {words[n]: LOST} if n < 8 else {}] for n in range(18)]
here, last = ([[2_000, {words[n].replace(":", ":9", 1): (100, LOST)}] for n in range(8)] for _ in "ab")'
  verdict "$fixture/small" green "201600 programs, 8 of them red (about 16 are usual)."
  "$ROOT_DIR/scripts/search.sh" words "$fixture/small" "$fixture/small/list" >"$fixture/small/said"
  grep -qx 'machines=\[0,1,2,3,4,5,6,7\]' "$fixture/small/said" || fail "not eight machines: $(cat "$fixture/small/said")"
}

case_too_many_red_programs_are_red() {
  found "$fixture/many" 'seeds[0][1].update({f"{n}:{n}:0:false:1": LOST for n in range(900, 930)})'
  verdict "$fixture/many" red "58 programs were red, and about 28 are usual"
}

case_a_side_that_did_not_run_is_red() {
  found "$fixture/last" 'last = [None] * 9'
  verdict "$fixture/last" red "these machines did not end the red programs again (last): 0, 1, 2, 3, 4, 5, 6, 7, 8"
  found "$fixture/here" 'here[2] = None'
  verdict "$fixture/here" red "these machines did not end the red programs again (here): 2"
}

# A list with half of the orders tells half as much.
case_too_few_orders_are_red() {
  found "$fixture/orders" 'last = [[ran // 2, red] for ran, red in last]'
  verdict "$fixture/orders" red "(last)"
  found "$fixture/slow" 'here[4][0] = 1_000'
  verdict "$fixture/slow" red "machine 4 ran 3 programs 1000 times, and not 3 programs 6000 times (here)"
  # All programs in place of its part: each one ran in a few orders only.
  found "$fixture/shared" ''
  sed -i.old 's/^## 8000 runs of 4 programs/## 8000 runs of 28 programs/' "$fixture/shared/search-here-0/summary.md"
  verdict "$fixture/shared" red "machine 0 ran 28 programs 8000 times, and not 4 programs 8000 times (here)"
}

# A machine that searched with seeds in place of the list says nothing about the list.
case_a_machine_that_ran_seeds_and_no_list_is_red() {
  found "$fixture/seeds" ''
  sed -i.old 's/^## [0-9]* runs of .*/## 6000 seeds from 1 in 1500.5s, 0 red/' "$fixture/seeds/search-last-1/summary.md"
  verdict "$fixture/seeds" red "these machines did not end the red programs again (last): 1"
}

case_the_list_has_each_red_program_one_time() {
  found "$fixture/words" 'seeds[5][1]["70:7989:0:false:0,1,0"] = LOST; seeds[5][1]["9:9:0:false:1"] = "TRASHED: a"'
  "$ROOT_DIR/scripts/search.sh" words "$fixture/words" "$fixture/words/list" >"$fixture/words/said"
  [[ "$(cat "$fixture/words/said")" == "machines=[0,1,2,3,4,5,6,7,8]" ]] || fail "the machines: $(cat "$fixture/words/said")"
  [[ "$(grep -vc '^#' "$fixture/words/list")" == 28 ]] || fail "not 28 programs: $(cat "$fixture/words/list")"
  grep -qx '70:7989:0:false:0,1,0' "$fixture/words/list" || fail "the words are not whole"
}

# The first program is new, the second one is old, and the third one was not red again. No
# search ran, so nothing is said about how much it saw.
case_a_list_is_compared_with_no_search() {
  export VAPOR_SEARCH_PROGRAMS="70:70:0:false:0,1,0 71:71:0:false:0,1,1 72:72:0:false:0,1,2" VAPOR_SEARCH_LIST_MACHINES=5
  found "$fixture/listed" 'words = words[:3]; again = 2; seeds = []
here, last = ([[4_000, {}], [2_000, {"71:7990:0:false:0,1,1": (100, LOST)}]] for _ in "ab")
here[0][1]["70:7989:0:false:0,1,0"] = (30, LOST)
last[1][1]["71:15909:0:false:0,1,1"] = (5, "PANIC in a thread")'
  # A comparison by hand is no gate, and has no exception.
  VERSION_HERE=1.0.0-alpha.3
  verdict "$fixture/listed" red "3 programs of a list."
  [[ "$(grep '^- ' "$fixture/listed/shown")" == "- LOST in "*": 30 of 2000 here, 0 of 2000 on the last release"* ]] || fail "another reason too"
  grep -qF "| in the last release too | LOST" "$fixture/listed/shown" || fail "the old one is not in the table"
  # Vapor lost that fault since then.
  grep -qF "| in the last release too | PANIC | 0 of 2000 | 5 of 2000 |" "$fixture/listed/shown" ||
    fail "a panic of the last release alone is not in the table"
  grep -qF "| read it | not red again | 0 of 2000 | 0 of 2000 |" "$fixture/listed/shown" || fail "the third one is not in the table"
  "$ROOT_DIR/scripts/search.sh" words "$fixture/listed" "$fixture/listed/list" >"$fixture/listed/said"
  grep -qx 'machines=\[0,1\]' "$fixture/listed/said" || fail "not two machines a side: $(cat "$fixture/listed/said")"
  grep -qx '72:7991:0:false:0,1,2' "$fixture/listed/list" || fail "a program is missing: $(cat "$fixture/listed/list")"
  VAPOR_SEARCH_PROGRAMS="$(for words in $(seq 100 116); do echo "$words:$words:0:false:0"; done)"
  if "$ROOT_DIR/scripts/search.sh" words "$fixture/listed" "$fixture/listed/list" 2>"$fixture/listed/said"; then fail "17 programs on 4 machines"; fi
  grep -qF "17 programs are too many: 4 machines take 16, and 18 take 72" "$fixture/listed/said" || fail "it does not say how many: $(cat "$fixture/listed/said")"
}

# At the tag, the commit of the release has the tag of the release itself. A
# tag with no release, or with a draft, is no release that somebody has.
case_the_plan_compares_with_the_last_published_release() {
  local repo="$fixture/repo" words
  # A job that GitHub repeats has another number here.
  export GITHUB_RUN_ATTEMPT=1
  export GITHUB_REPOSITORY=example/vapor GITHUB_RUN_ID=52000000001 VAPOR_SCOPE_GH="$fixture/gh" RELEASES="$fixture/releases"
  cat >"$fixture/gh" <<'GH'
#!/usr/bin/env bash
[[ "$1 $2 $3" == "api repos/example/vapor/releases?per_page=100 --jq" ]] || exit 1
exec jq -r "$4" "$RELEASES"
GH
  chmod +x "$fixture/gh"
  git init --quiet "$repo"
  mkdir "$repo/scripts"
  cp "$ROOT_DIR/scripts/search.sh" "$repo/scripts/"
  git -C "$repo" add scripts
  for words in 1 2 3 4; do
    GIT_COMMITTER_DATE="2026-12-0$words 12:00:00 +0000" git -C "$repo" -c user.name=test -c user.email=test@example.com \
      commit --quiet --allow-empty -m "$words"
    [[ "$words" == 4 ]] || git -C "$repo" tag "v1.0.0-alpha.$words"
  done
  cd "$repo"
  echo '[{"tag_name": "v1.0.0-alpha.2", "draft": false}, {"tag_name": "v1.0.0-alpha.1", "draft": false}]' >"$RELEASES"
  [[ "$(scripts/search.sh plan)" == "last=v1.0.0-alpha.2
seed=3120000000060000000
"* ]] || fail "the tag with no release: $(scripts/search.sh plan)"
  # A repeat keeps the id of the run, and the seeds are others.
  [[ "$(GITHUB_RUN_ATTEMPT=2 scripts/search.sh plan)" == *"seed=3120000000080000000"* ]] || fail "the second try has the old seeds"
  echo '[{"tag_name": "v1.0.0-alpha.3", "draft": true}, {"tag_name": "v1.0.0-alpha.1", "draft": false}]' >"$RELEASES"
  [[ "$(scripts/search.sh plan)" == "last=v1.0.0-alpha.1"* ]] || fail "the draft: $(scripts/search.sh plan)"
  echo '[{"tag_name": "v1.0.0-alpha.4", "draft": false}, {"tag_name": "v1.0.0-alpha.3", "draft": false}]' >"$RELEASES"
  git tag v1.0.0-alpha.4
  [[ "$(scripts/search.sh plan)" == "last=v1.0.0-alpha.3"* ]] || fail "the tag of a release compares with itself"
  echo '[]' >"$RELEASES"
  if scripts/search.sh plan; then fail "a plan with no release before it"; fi
  if RELEASES="$fixture/no-such-file" scripts/search.sh plan; then fail "a plan with no answer of GitHub"; fi
  if GITHUB_RUN_ID="" scripts/search.sh plan; then fail "a plan with no id of a run"; fi
}

# What the script reads is what the jobs write, and the job that judges runs
# also when one before it was red.
# The variables are the text of the workflow, not of this script.
# shellcheck disable=SC2016
case_the_workflow_does_what_the_script_expects() {
  local line workflow="$ROOT_DIR/.github/workflows/search.yml"
  for line in \
    './scripts/search.sh plan | tee -a "$GITHUB_OUTPUT"' './scripts/search.sh words found red-programs.txt | tee -a "$GITHUB_OUTPUT"' \
    'name: search-${{ matrix.machine }}' 'name: search-${{ matrix.side }}-${{ matrix.machine }}' 'side: [here, last]' \
    "ref: \${{ matrix.side == 'last' && needs.plan.outputs.last || github.sha }}" \
    'machine: ${{ fromJSON(needs.words.outputs.machines) }}' 'machine: ${{ fromJSON(needs.plan.outputs.machines) }}' \
    'VAPOR_DRIVE_MODEL_ORDERS: ${{ needs.plan.outputs.orders }}' 'needs: again' \
    "if: \${{ !cancelled() && (inputs.minutes == '' || inputs.programs != '') }}" "if: \${{ !cancelled() && needs.words.result == 'success' }}" \
    'VAPOR_SEARCH_PROGRAMS: ${{ inputs.programs }}' './scripts/search.sh verdict found verdict.md || status=$?' \
    'rustflags: ""' "group: search-\${{ inputs.minutes != '' && 'by-hand' || github.run_id }}"; do
    [[ "$(grep -cxE " *(- )?$(sed 's/[][\.*^$(){}?+|/]/\\&/g' <<<"$line")" "$workflow")" -eq 1 ]] ||
      fail "search.yml does not say one time: $line"
  done
  # A machine that did not end is red, in the search and with the list, and so is the verdict.
  [[ "$(grep -cE '^ +exit "\$status"$' "$workflow")" -eq 3 ]] || fail "a job of search.yml hides its status"
}

run_cases search "$fixture/logs" \
  case_the_usual_red_programs_are_green \
  case_a_new_fault_is_red \
  case_for_one_version_a_new_loss_is_read_and_stops_nothing \
  case_a_fault_that_came_much_more_often_is_red \
  case_a_red_verdict_names_what_is_to_read_too \
  case_a_rare_program_is_named_and_stops_nothing \
  case_a_program_that_is_red_more_often_here_is_one_to_read \
  case_many_programs_that_are_a_little_more_often_red_are_to_read \
  case_a_program_that_ran_less_often_there_moves_no_sum \
  case_an_order_that_not_every_program_had_is_no_fault \
  case_a_cut_table_is_red \
  case_a_program_that_did_not_run_again_is_not_judged \
  case_the_order_of_the_search_is_not_in_the_list \
  case_another_fault_of_the_same_program_counts \
  case_a_panic_is_red_also_when_it_is_old \
  case_two_equal_files_are_no_fault \
  case_a_machine_that_did_not_end_is_red \
  case_too_few_programs_are_red \
  case_no_red_program_at_all_is_red \
  case_a_test_that_sees_less_is_red \
  case_few_red_programs_need_few_machines \
  case_too_many_red_programs_are_red \
  case_a_side_that_did_not_run_is_red \
  case_too_few_orders_are_red \
  case_a_machine_that_ran_seeds_and_no_list_is_red \
  case_the_list_has_each_red_program_one_time \
  case_a_list_is_compared_with_no_search \
  case_the_plan_compares_with_the_last_published_release \
  case_the_workflow_does_what_the_script_expects

echo "[search] ok"
