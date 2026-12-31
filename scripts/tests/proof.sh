#!/usr/bin/env bash
set -euo pipefail

# scripts/proof.sh decides whether a release ships with no second test, so
# each point that it checks has a case where that point alone is wrong.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

# A commit runs this test, and git tells its hook which repository it is
# in. With those variables the git commands here would act on that one.
# shellcheck disable=SC2046
unset $(git rev-parse --local-env-vars 2>/dev/null || true) \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY \
  GIT_COMMON_DIR GIT_NAMESPACE GIT_PREFIX GIT_CONFIG_PARAMETERS \
  GIT_CONFIG_COUNT
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null

fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT

# A checkout with one commit, and the two scripts that ship.
checkout="$fixture/checkout"
mkdir -p "$checkout/scripts" "$fixture/logs"
cp "$ROOT_DIR/scripts/proof.sh" "$ROOT_DIR/scripts/ran.sh" "$checkout/scripts/"
git init --quiet "$checkout"
git -C "$checkout" add scripts
git -C "$checkout" -c user.name=test -c user.email=test@example.com commit --quiet -m "one"
TREE="$(git -C "$checkout" rev-parse 'HEAD^{tree}')"
export TREE

# A `gh` that knows four requests: the runs of prove.yml, the jobs of run 700,
# those of its first attempt, and those of run 701, in pages of 30. It gives the
# file of the case to the filter that the script sends, as the real one does. A
# name that is no file is a request that fails. With NO_ANSWER each request
# fails so many times first, as GitHub does when it needs too long. COUNT_ON_2
# is another number of jobs on the second page.
fake_gh="$fixture/gh"
cat >"$fake_gh" <<'GH'
#!/usr/bin/env bash
request="$2"
of_the_checkout='repos/{owner}/{repo}/'
if [[ "$request" == "$of_the_checkout"* && "$PWD" -ef "$CHECKOUT" ]]; then
  request="repos/example/vapor/${request#"$of_the_checkout"}"
fi
page="${request##*&page=}" pages=.
if [[ "$request" == */jobs\?per_page=30\&page=* ]]; then
  request="${request%&page=*}" pages=".jobs |= .[(($page - 1) * 30):($page * 30)]"
  [[ "$page" != 2 || -z "${COUNT_ON_2:-}" ]] || pages="$pages | .total_count = $COUNT_ON_2"
fi
echo "$2" >>"${ASKED:-/dev/null}"
if [[ -n "${NO_ANSWER:-}" && "$(grep -cxF -- "$2" "$ASKED")" -le "$NO_ANSWER" ]]; then
  echo '{"message": "Server Error"}'
  echo "gh: Server Error (HTTP 502)" >&2
  exit 1
fi
case "$request $3" in
  "repos/example/vapor/actions/workflows/prove.yml/runs?event=workflow_dispatch&per_page=100 --jq") answer="$RUNS" ;;
  "repos/example/vapor/actions/runs/700/jobs?per_page=30 --jq") answer="$JOBS" ;;
  "repos/example/vapor/actions/runs/700/attempts/1/jobs?per_page=30 --jq") answer="$FIRST" ;;
  "repos/example/vapor/actions/runs/701/jobs?per_page=30 --jq") answer="$OTHER" ;;
  *)
    echo "not a read that proof.sh makes: $*" >&2
    exit 1
    ;;
esac
set -o pipefail
jq "$pages" "$answer" | jq -r "$4"
GH
chmod +x "$fake_gh"

# The jobs of a run of prove.yml as the workflows have them now, each green
# and with each step done. A job, a cell, a system, or a step that gets
# another name there is another one here too.
jobs_of_the_workflows() {
  python3 -I - "$ROOT_DIR/.github/workflows" <<'PY'
import json, os, pathlib, re, subprocess, sys, tempfile, textwrap, time

folder = pathlib.Path(sys.argv[1])
read = lambda name: (folder / name).read_text(encoding="utf-8")


def blocks(text):
    parts = re.split(r"^  ([\w-]+):\n", text[text.index("\njobs:\n") + 7 :], flags=re.M)
    return dict(zip(parts[1::2], parts[2::2]))


def machines_of_the_soak(text):
    """The plan of soak.yml, run as GitHub runs it for a release."""
    start = text.index("        run: |\n", text.index("id: plan")) + len("        run: |\n")
    script = textwrap.dedent(text[start : text.index("\n  soak:\n", start)])
    with tempfile.TemporaryDirectory() as here:
        output = pathlib.Path(here, "output")
        given = {"DURATION": "45m", "SHORT": "15m", "SHORT_MACHINES": "", "SEED": "0", "SYSTEMS": "all", "CELL": "all"}
        given |= {"GITHUB_RUN_ID": "1", "GITHUB_RUN_ATTEMPT": "1", "GITHUB_OUTPUT": str(output)}
        subprocess.run(["bash", "-c", script], env=os.environ | given, check=True, stdout=subprocess.DEVNULL)
        return json.loads(output.read_text().removeprefix("machines="))


def steps(block, system, cell):
    """The steps of a job, each with what it ends with on `system`, in the part
    `cell` of a matrix."""
    out = []
    for part in re.split(r"^      - name: ", block, flags=re.M)[1:]:
        # `perf` picks the name of its step. The first one is the gate.
        name = re.sub(r"^\$\{\{.*?&& '([^']+)'.*$", r"\1", part.splitlines()[0])
        when = re.search(r"^        if: (.+)$", part, re.M)
        when = when[1] if when else ""
        other = re.search(r"matrix\.os == '([^']+)'", when)
        other_part = re.search(r"matrix\.part == '([^']+)'", when)
        left_out = (
            (other and other[1] != system)
            or (other_part and other_part[1] != cell)
            or ("matrix.scope == 'full'" in when and not system.startswith("macos"))
            or ("mode == 'passed'" in when and "mode == 'full'" not in when)
        )
        out.append({"name": name, "conclusion": "skipped" if left_out else "success"})
    return out


def name_of(text):
    """The name of a job in a release. That is no draft, so no Mac waits."""
    other = re.fullmatch(r"\$\{\{ needs\.scope\.outputs.* == 'later' && '[^']*' \|\| (.+) \}\}", text)
    if not other:
        return text
    made = re.fullmatch(r"format\('([^']*)\{0\}([^']*)', matrix\.os\)", other[1])
    return f"{made[1]}${{{{ matrix.os }}}}{made[2]}" if made else other[1].strip("'")


began = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 3500))
jobs = []
for call, block in blocks(read("prove.yml")).items():
    workflow = re.search(r"^    uses: \./\.github/workflows/([\w-]+)\.yml$", block, re.M)[1]
    for job, body in blocks(read(f"{workflow}.yml")).items():
        # This one judges what all the other jobs of the search did.
        if workflow == "search" and job != "verdict":
            continue
        name = name_of(re.search(r"^    name: (.+)$", body, re.M)[1])
        legs = [{"os": system} for system in re.findall(r"^          - os: (\S+)$", body, re.M)] or [{}]
        parts = re.search(r"^        part: \[(.+)\]$", body, re.M)
        if parts:
            legs = [{"part": part, "os": "windows-latest"} for part in parts[1].split(", ")]
        if "matrix.machine" in name:
            legs = machines_of_the_soak(read(f"{workflow}.yml"))
        for leg in legs:
            shown = re.sub(r"\$\{\{ matrix\.(?:machine\.)?(\w+) \}\}", lambda found: leg[found[1]], name)
            jobs.append(
                {
                    "id": 9000 + len(jobs),
                    "name": f"{call} / {shown}",
                    "status": "completed",
                    "conclusion": "success",
                    "runner_group_name": "GitHub Actions",
                    "started_at": began,
                    "steps": steps(body, leg.get("os", "ubuntu-latest"), leg.get("part")),
                }
            )
print(json.dumps({"total_count": len(jobs), "jobs": jobs}))
PY
}
GOOD_JOBS="$fixture/jobs.json"
jobs_of_the_workflows >"$GOOD_JOBS"

# One run where everything holds: it started an hour ago and ended half an
# hour ago.
GOOD_RUNS="$fixture/runs.json"
jq -n '{total_count: 1, workflow_runs: [{id: 700, status: "completed", conclusion: "success", run_attempt: 1,
  created_at: (now - 3600 | floor | todate), run_started_at: (now - 3600 | floor | todate),
  updated_at: (now - 1800 | floor | todate), event: "workflow_dispatch",
  path: ".github/workflows/prove.yml", repository: {id: 1}, head_repository: {id: 1},
  head_commit: {tree_id: env.TREE}}]}' >"$GOOD_RUNS"

# proof <change of the runs> <change of the jobs> [<name>=<value>...]: the
# answer of the script about HEAD. A change is a filter of jq.
proof() {
  local dir
  dir="$(mktemp -d "$fixture/answer.XXXXXX")"
  # In a condition errexit is off, and an empty file would be a no too.
  jq "$1" "$GOOD_RUNS" >"$dir/runs.json" || fail "the change [$1] is no filter"
  jq "$2" "$GOOD_JOBS" >"$dir/jobs.json" || fail "the change [$2] is no filter"
  shift 2
  env GITHUB_REPOSITORY=example/vapor VAPOR_SCOPE_GH="$fake_gh" RUNS="$dir/runs.json" JOBS="$dir/jobs.json" "$@" \
    bash "$checkout/scripts/proof.sh" HEAD
}

# refuses <a part of the reason> <what proof takes>...
refuses() {
  local why="$1" out status=0
  shift
  out="$(proof "$@" 2>&1)" || status=$?
  [[ "$status" == 1 && "$out" == *"[proof] not proved: "* && "$out" == *"$why"* ]] ||
    fail "[$1] [$2]: want a no with \"$why\", got status $status and: $out"
}

# counts <what proof takes>...: the answer is the id of the good run alone.
counts() {
  local out
  out="$(proof "$@" 2>/dev/null)" || fail "[$1] [$2]: want run 700, got a no"
  [[ "$out" == 700 ]] || fail "[$1] [$2]: want run 700, got: $out"
}

a_run_that_did_everything_counts() {
  local out
  counts . .
  # A person asks from another folder, with no name of the repository.
  out="$(cd "$fixture" && proof . . GITHUB_REPOSITORY= CHECKOUT="$checkout" 2>/dev/null)"
  [[ "$out" == 700 ]] || fail "asked by a person, got: $out"
  counts '.workflow_runs[0].created_at = (now - 86000 | floor | todate)' .
}

each_point_of_the_run_is_checked() {
  local run='.workflow_runs[0]'
  refuses "did not list the runs" . . RUNS="$fixture/no-such-file"
  refuses "is over" '.workflow_runs = []' .
  refuses "is over" "$run.head_commit.tree_id = \"${TREE:1}0\"" .
  refuses "is over and green" "$run.head_commit = null" .
  refuses "is not over" "$run.status = \"in_progress\"" .
  refuses "is not over" "$run.status = null" .
  refuses "did not describe" "$run.id = null" .
  refuses "is over and green" "$run.conclusion = \"failure\"" .
  refuses "is over and green" "$run.conclusion = \"cancelled\"" .
  refuses "is over and green" "$run.conclusion = null" .
  refuses "hours ago" "$run.created_at = (now - 90000 | floor | todate)" .
  refuses "hours ago" "$run.created_at = (now + 3600 | floor | todate)" .
  refuses "did not list the runs" "$run.created_at = null" .
  refuses "did not list the runs" "$run.created_at = \"yesterday\"" .
  refuses "did not describe" "$run.updated_at = null" .
  refuses "did not describe" "$run.updated_at = \"today\"" .
  refuses "how many runs" '.total_count = null' .
  # Only the last hundred runs are on the page.
  refuses "one page" '.total_count = 101' .
  counts '.total_count = 101 | .workflow_runs += [.workflow_runs[0] * {id: 600, head_commit: {tree_id: "other"},
    created_at: (now - 40 * 86400 | floor | todate)}]' .
  refuses "did not describe" "$run.id = \"seven\"" .
  refuses "not a run by hand" "$run.event = \"pull_request\"" .
  refuses "not a run by hand" "$run.path = \".github/workflows/soak.yml\"" .
  # From a fork, and with no word about where it comes from.
  refuses "not a run by hand" "$run.head_repository.id = 2" .
  refuses "not a run by hand" "$run.repository = null | $run.head_repository = null" .
}

# A repeat of the failed jobs keeps the good ones of the first attempt, and
# GitHub gives the run a new start.
a_repeat_does_not_make_a_run_younger() {
  local repeated='.workflow_runs[0].run_attempt = 2 | .workflow_runs[0].run_started_at = (now - 3600 | floor | todate)' out
  refuses "hours ago" "$repeated | .workflow_runs[0].created_at = (now - 5 * 86400 | floor | todate)" .
  # A search can be green after a repeat, and what it named before is still to read.
  jq '(.jobs[] | select(.name == "search / verdict")).conclusion = "failure"
    | (.jobs[] | select(.name == "perf / fuzz")).conclusion = "skipped"' "$GOOD_JOBS" >"$fixture/first.json"
  out="$(proof "$repeated" . FIRST="$fixture/first.json" 2>&1)"
  [[ "$out" == *"attempt 1 of run 700 was not green in: search / verdict. Read what its job"* && "$out" == *$'\n'700 ]] ||
    fail "what was red before the repeat is not named: $out"
  refuses "did not list the jobs of attempt 1" "$repeated" . FIRST="$fixture/no-such-file"
  jq '.total_count = 101' "$GOOD_JOBS" >"$fixture/more.json"
  refuses "did not list the jobs of attempt 1" "$repeated" . FIRST="$fixture/more.json"
  refuses "which attempt" '.workflow_runs[0].run_attempt = null' .
}

# with_another <what is other in run 701>: a second run on the same tree.
with_another() {
  printf '.workflow_runs += [.workflow_runs[0] * {id: 701} * %s]' "$1"
}

the_run_that_ended_last_decides() {
  local out red
  # The green one started an hour ago and ended half an hour ago. The red
  # one started before it and ended after it.
  red='{conclusion: "failure", created_at: (now - 7200 | floor | todate), run_started_at: (now - 7200 | floor | todate)}'
  refuses "run 701 is not green" "$(with_another "$red + {updated_at: (now - 600 | floor | todate)}")" .
  # They ended in the same second, or nobody knows when the red one ended.
  refuses "run 701 is not green" "$(with_another "$red + {updated_at: .workflow_runs[0].updated_at}")" .
  refuses "did not describe the run [701]" "$(with_another "$red + {updated_at: null}")" .
  # The red one ended while the green one ran, and a repeat of one job of the green one
  # gave that a later end.
  refuses "run 701 failed" "$(with_another "$red + {updated_at: (now - 2400 | floor | todate)}")" .
  # The red one ended first. It does not stop the green one, and it gets its
  # line. The place in the list says nothing.
  for red in "$(with_another "$red + {updated_at: (now - 5400 | floor | todate)}")" \
    "$(with_another "$red + {updated_at: (now - 5400 | floor | todate)}") | .workflow_runs |= reverse"; do
    out="$(proof "$red" . 2>&1)"
    [[ "$out" == *"run 701 on this tree ended with: failure"* && "$out" == *$'\n'700 ]] ||
      fail "the red run before the green one is not named: $out"
  done
  # Two green ones: the one that ended last counts, and the search of the other one had
  # other programs.
  out="$(proof "$(with_another '{created_at: (now - 7200 | floor | todate), updated_at: (now - 5400 | floor | todate)}')" . 2>&1)"
  [[ "$out" == *"run 701 on this tree is green too. Read what its job"* && "$out" != *"run 700 on this tree is green too"* &&
    "$out" == *"somebody reads what the job \"search / verdict\" of run 700 names"* && "$out" == *$'\n'700 ]] ||
    fail "the search of the other green run is not named: $out"
  # It waited behind the green one, and somebody took it back.
  red="$(with_another '{conclusion: "cancelled", created_at: (now - 3500 | floor | todate),
    run_started_at: (now - 3500 | floor | todate), updated_at: (now - 3400 | floor | todate)}')"
  jq '.jobs[].conclusion = "cancelled"' "$GOOD_JOBS" >"$fixture/taken-back.json"
  counts "$red" . OTHER="$fixture/taken-back.json"
  # One of its jobs had failed before that.
  jq '.jobs[3].conclusion = "failure"' "$fixture/taken-back.json" >"$fixture/failed-before.json"
  refuses "run 701 failed" "$red" . OTHER="$fixture/failed-before.json"
  refuses "did not list the jobs of run 701" "$red" . OTHER="$fixture/no-such-file"
  # A list with no job does not say that none had failed.
  echo '{"total_count": 0, "jobs": []}' >"$fixture/no-job.json"
  refuses "did not list the jobs of run 701" "$red" . OTHER="$fixture/no-job.json"
  # The one that had failed is the first of the second page. That page gives the last
  # job of the first one again, or says that there is no more.
  jq '.jobs as $all | .jobs = [range(40) | $all[0] + {id: ., name: "another \(.)"}] | .total_count = 40
    | .jobs[30].conclusion = "failure"' "$fixture/taken-back.json" >"$fixture/two-pages.json"
  refuses "run 701 failed" "$red" . OTHER="$fixture/two-pages.json"
  jq '.jobs[30] = .jobs[29]' "$fixture/two-pages.json" >"$fixture/again.json"
  refuses "did not list the jobs of run 701" "$red" . OTHER="$fixture/again.json"
  jq '.jobs |= .[:30]' "$fixture/two-pages.json" >"$fixture/no-more.json"
  refuses "did not list the jobs of run 701" "$red" . OTHER="$fixture/no-more.json" COUNT_ON_2=30
  # It was red, and somebody repeats it now. GitHub does not say any more
  # that it was red.
  refuses "run 701 on this tree is not over" "$(with_another '{status: "in_progress", conclusion: null, run_attempt: 2,
    updated_at: (now | floor | todate)}')" .
  # GitHub does not know its tree any more. It can be this one, so a red one
  # after the green one decides, and an older one stops no release.
  local unknown='| .workflow_runs[1].head_commit = null'
  refuses "run 701 is not green" "$(with_another '{conclusion: "failure", updated_at: (now | floor | todate)}') $unknown" .
  refuses "run 701 on this tree is not over" "$(with_another '{status: "queued", conclusion: null}') $unknown" .
  counts "$(with_another '{conclusion: "failure", created_at: (now - 40 * 86400 | floor | todate),
    updated_at: (now - 40 * 86400 | floor | todate)}') $unknown" .
  counts "$(with_another '{updated_at: (now | floor | todate)}') $unknown" .
  # It tested another tree: it decides nothing.
  counts "$(with_another '{conclusion: "failure", updated_at: (now | floor | todate), head_commit: {tree_id: "other"}}')" .
}

# Each job, one after the other, is the one that did nothing.
each_job_has_to_do_its_work() {
  local line job
  while IFS= read -r line; do
    job="${line%%|*}"
    refuses "the job \"$job\"" . "(.jobs[] | select(.name == \"$job\") | .steps[].conclusion) = \"skipped\""
  done <<<"$(bash "$checkout/scripts/proof.sh" --jobs)"
}

a_job_that_is_not_right_is_a_no() {
  local job="test / daemon (macos-latest)" change
  for change in '.conclusion = "skipped"' '.conclusion = "failure"' '.status = "in_progress" | .conclusion = null' \
    '.started_at = null' '.runner_group_name = "Default"' '.runner_group_name = null' '.name = "another"' \
    '(.steps[] | select(.name == "Run tests") | .conclusion) = "skipped"'; do
    refuses "the job \"$job\"" . ".jobs |= map(if .name == \"$job\" then $change else . end)"
  done
  refuses "is not one green job" . '.jobs += (.jobs | map(.id += 1000)) | .total_count *= 2'
  # The name of a step is no job, whatever stands in it.
  refuses "the job \"$job\"" . "(.jobs[] | select(.name == \"$job\")) as \$real | .jobs |= map(select(.name != \"$job\"))
    | .total_count -= 1 | .jobs[0].steps += [\$real | {conclusion: \"success\", name: ([\"x\", \"name:\" + .name,
      \"job:completed:success:GitHub Actions\", \"began:\(now | floor)\", (.steps[] | \"step:success:\" + .name)] | join(\"\\n\"))}]"
  refuses "not every job of it is in the answer" . '.total_count = 101'
  refuses "did not list the jobs" . . JOBS="$fixture/no-such-file"
}

# GitHub gives up on a question that takes it more than 10 seconds.
an_answer_that_does_not_come_is_asked_again() {
  local asked="$fixture/asked" twice
  local more='.jobs = [range(30) | {id: ., name: "another \(.)", status: "completed", conclusion: "success", steps: []}] + .jobs
    | .total_count += 30'
  : >"$asked"
  # The jobs are one list for all of them, and here its first page has none that
  # the script asks about.
  counts . "$more" ASKED="$asked"
  twice="$(sort "$asked" | uniq -d)"
  [[ -z "$twice" ]] || fail "asked more than one time: $twice"
  grep -qF "runs/700/jobs?per_page=30&page=2" "$asked" || fail "the jobs were one page: $(cat "$asked")"
  : >"$asked"
  counts '.workflow_runs[0].run_attempt = 2' . ASKED="$asked" NO_ANSWER=2 FIRST="$GOOD_JOBS"
  : >"$asked"
  refuses "did not list the runs" . . ASKED="$asked" NO_ANSWER=3
  [[ "$(wc -l <"$asked")" -eq 3 ]] || fail "asked $(wc -l <"$asked") times"
  # A page that is not there is no end of the list.
  refuses "not every job of it is in the answer" . '.total_count += 1'
  refuses "not every job of it is in the answer" . "$more | .jobs |= .[:30]"
}

# The list stays for the next question, and only for the same run.
each_run_has_its_own_list() {
  local red="$fixture/red.json" said
  jq '(.jobs[] | select(.name == "perf / fuzz")).conclusion = "failure"' "$GOOD_JOBS" >"$red"
  # The variables are for this shell alone.
  # shellcheck source=scripts/ran.sh disable=SC2030,SC2031
  said="$(
    export GITHUB_REPOSITORY=example/vapor VAPOR_SCOPE_GH="$fake_gh" JOBS="$GOOD_JOBS" OTHER="$red"
    source "$checkout/scripts/ran.sh"
    for run in 700 701 700; do
      if vapor_job_did "$run" "perf / fuzz" "Run the fuzz targets" 2>/dev/null; then echo "$run did"; else echo "$run did not"; fi
    done
  )"
  [[ "$said" == $'700 did\n701 did not\n700 did' ]] || fail "the lists of two runs are mixed: $said"
}

# A list with no job would prove everything.
an_empty_list_is_a_no() {
  local copy="$fixture/empty-list"
  cp -R "$checkout" "$copy"
  sed 's/^jobs_of_a_proof() {$/jobs_of_a_proof() { return 0/' "$checkout/scripts/proof.sh" >"$copy/scripts/proof.sh"
  local out status=0
  out="$(env GITHUB_REPOSITORY=example/vapor VAPOR_SCOPE_GH="$fake_gh" RUNS="$GOOD_RUNS" JOBS="$GOOD_JOBS" \
    bash "$copy/scripts/proof.sh" HEAD 2>&1)" || status=$?
  [[ "$status" == 1 && "$out" == *"nothing says what the work"* ]] || fail "an empty list proved the tree: $status, $out"
}

wrong_arguments_are_no_proof() {
  local status=0 out
  out="$(env GITHUB_REPOSITORY=example/vapor VAPOR_SCOPE_GH="$fake_gh" RUNS="$GOOD_RUNS" JOBS="$GOOD_JOBS" \
    bash "$checkout/scripts/proof.sh" no-such-commit 2>&1)" || status=$?
  [[ "$status" == 1 && "$out" == *"no commit here"* ]] || fail "a commit that is not there: $status, $out"
  status=0
  bash "$checkout/scripts/proof.sh" >/dev/null 2>&1 || status=$?
  [[ "$status" == 2 ]] || fail "no argument: want status 2, got $status"
}

# The list of the jobs against the workflows, so that a new job, cell, or
# system cannot be left out with no word. A job asks for the work of its own
# system. What prove.yml gives to each workflow is what a release gives.
the_list_is_the_one_of_the_workflows() {
  local listed name workflow system work in_the_file
  listed="$(bash "$checkout/scripts/proof.sh" --jobs)"
  [[ "$(cut -d'|' -f1 <<<"$listed" | sort)" == "$(jq -r '.jobs[].name | select(test("/ (scope|plan)$") | not)' "$GOOD_JOBS" | sort)" ]] ||
    fail "scripts/proof.sh and the workflows do not have the same jobs: $listed"
  while IFS='|' read -r name workflow system; do
    case "$name|$workflow|$system" in
      "lint / lint (macos-"*"|lint|macos" | "lint / lint (ubuntu-"*"|lint|linux" | "lint / lint (windows-"*"|lint|windows") ;;
      "test / test (ubuntu-"*"|test|linux") ;;
      "test / daemon (macos-"*"|daemon|macos" | "test / others (macos-"*"|others|macos" | "test / test (macos-"*"|total|macos") ;;
      "test / daemon (windows-"*"|daemon|windows" | "test / others (windows-"*"|others|windows" | "test / test (windows-"*"|total|windows") ;;
      "perf / perf (macos-"*"|perf|macos" | "perf / fuzz|fuzz|linux") ;;
      "soak / soak (macos-"*"|soak|macos" | "soak / soak (ubuntu-"*"|soak|linux") ;;
      "search / verdict|search|linux") ;;
      *) fail "$name is not a job of $workflow on $system" ;;
    esac
  done <<<"$listed"
  # The test of scope.sh looks at the work of the other workflows.
  # shellcheck source=scripts/ran.sh
  source "$ROOT_DIR/scripts/ran.sh"
  for name in perf:perf soak:soak; do
    workflow="${name%:*}"
    work="$(for system in perf:macos fuzz:linux soak:macos soak:linux; do
      [[ "$workflow:$system" == perf:soak* || "$workflow:$system" == soak:[pf]* ]] || vapor_work_of "${system%:*}" "${system#*:}"
    done | sort -u)"
    in_the_file="$(awk '/^      - name: / { name = $0; sub(/^      - name: /, "", name) }
      !/^ *#/ && /\.\/scripts\/[a-z0-9_\/-]*\.sh/ { print name }' "$ROOT_DIR/.github/workflows/$workflow.yml" |
      sed -E "s/^\\$\{\{.*&& '([^']+)' \|\|.*$/\1/" | grep -Fxv "Install the fuzz toolchain" | sort -u)"
    [[ -n "$work" && "$work" == "$in_the_file" ]] || fail "the work of $workflow is not the one in its workflow: [$work] and [$in_the_file]"
  done
  python3 -I - "$ROOT_DIR/.github/workflows" <<'PY'
import pathlib, re, sys

folder = pathlib.Path(sys.argv[1])
read = lambda name: (folder / name).read_text(encoding="utf-8")
prove = read("prove.yml")
assert "\non:\n  workflow_call:\n  workflow_dispatch:\n\npermissions:\n  contents: read\n" in prove, "prove.yml has an input, or another start"
assert "\n  actions: read\n" in prove[: prove.index("\njobs:\n")]
calls = re.findall(r"^  ([\w-]+):\n    uses: \./\.github/workflows/([\w-]+)\.yml\n(?:    with:\n((?:      .+\n)+))?", prove, re.M)
assert [name for name, _, _ in calls] == re.findall(r"^  ([\w-]+):$", prove[prove.index("\njobs:\n") :], re.M), "a job of prove.yml has another form"
want = {
    "lint": ["fresh: true"],
    "test": ["fresh: true"],
    "perf": ["fresh: true"],
    "soak": ["fresh: true"],
    "search": [],
}
assert {name: [line.strip() for line in values.splitlines()] for name, _, values in calls} == want, "prove.yml gives another value to a workflow"
for workflow in {workflow for _, workflow, _ in calls}:
    text = read(f"{workflow}.yml")
    if workflow == "search":
        assert "\non:\n  workflow_call:\n  workflow_dispatch:\n" in text, "a caller can make the search smaller"
        assert "actions/cache" not in text, "search.yml has a cache"
        continue
    called = text[text.index("  workflow_call:\n") :]
    assert called.startswith("  workflow_call:\n    inputs:\n      fresh:\n"), f"{workflow}.yml does not take `fresh`"
    asked = re.findall(r"        if: .*!inputs\.fresh.*\n        uses: actions/cache@", text)
    assert text.count("uses: actions/cache") == len(asked) > 0, f"a cache of {workflow}.yml does not ask for `fresh`"
PY
}

# `package` must never take a test that was left out for a green one,
# unless the answer was the word `true`.
the_condition_of_the_package() {
  python3 -I - "$ROOT_DIR/.github/workflows/release.yml" <<'PY'
import pathlib, re, sys

text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
job = lambda name: re.search(rf"^  {name}:\n((?:    .*\n|\n)+)", text, re.M)[1]
one_line = lambda s: " ".join(s.split())
assert "    needs: [preflight, prove]\n" in job("package")
condition = re.search(r"    if: >-\n((?:      .*\n)+)", job("package"))[1]
want = """${{ !cancelled() && needs.preflight.result == 'success'
  && needs.prove.result == (needs.preflight.outputs.proved == 'true' && 'skipped' || 'success') }}"""
assert one_line(condition) == one_line(want), f"the condition of package is another one: {condition}"
assert job("prove") == """    needs: preflight
    if: ${{ needs.preflight.outputs.proved != 'true' }}
    # A called workflow gets no more than its caller gives.
    permissions:
      contents: read
      actions: read
    uses: ./.github/workflows/prove.yml

""", "the job prove is another one"
assert "    needs: [preflight, package]\n" in job("publish")
assert "    if: ${{ !cancelled() && needs.preflight.result == 'success' && needs.package.result == 'success' }}\n" in job("publish")
for line in (
    "      proved: ${{ steps.proof.outputs.proved }}\n    permissions:\n      contents: read\n",
    "      actions: read\n",
    "        id: proof\n        env:\n          GH_TOKEN: ${{ github.token }}\n",
):
    assert line in job("preflight"), f"preflight has no such lines: {line}"
PY
}

# The step of `preflight` that asks, as it stands in release.yml, with each
# answer that the script can give. Only a yes that counts leaves the tests
# out.
the_step_that_asks() {
  local here="$fixture/step" answer counts want out
  mkdir -p "$here/scripts" "$here/tmp"
  awk '/^      - name: Look for a run that tested this tree$/ { found = 1 }
    found && /^        run: \|$/ { script = 1; next }
    script && !/^          / && NF { exit }
    script { sub(/^          /, ""); print }' "$ROOT_DIR/.github/workflows/release.yml" >"$here/step.sh"
  grep -q "proof.sh" "$here/step.sh" || fail "release.yml has no such step"
  while IFS='|' read -r counts answer want; do
    printf '#!/usr/bin/env bash\n[[ "$*" == the-commit ]] || exit 1\necho "the reason" >&2\n%s\n' "$answer" >"$here/scripts/proof.sh"
    chmod +x "$here/scripts/proof.sh"
    : >"$here/output"
    : >"$here/summary"
    (cd "$here" && env COUNTS="$counts" GITHUB_SHA=the-commit RUNNER_TEMP="$here/tmp" GITHUB_OUTPUT="$here/output" \
      GITHUB_STEP_SUMMARY="$here/summary" GITHUB_SERVER_URL=https://example.com GITHUB_REPOSITORY=example/vapor \
      bash step.sh >/dev/null)
    out="$(<"$here/output")"
    [[ "$out" == "proved=$want" ]] || fail "COUNTS=$counts and the answer \"$answer\": want proved=$want, got: $out"
    grep -q "the reason" "$here/summary" || fail "the summary does not hold the reason for \"$answer\""
  done <<'ANSWERS'
true|echo 700|true
false|echo 700|false
|echo 700|false
true|exit 1|false
true|echo 700; exit 1|false
true|exit 0|false
true|echo not a number|false
true|echo 700; echo 701|false
ANSWERS
}

run_cases proof-test "$fixture/logs" \
  a_run_that_did_everything_counts \
  each_point_of_the_run_is_checked \
  a_repeat_does_not_make_a_run_younger \
  the_run_that_ended_last_decides \
  each_job_has_to_do_its_work \
  a_job_that_is_not_right_is_a_no \
  an_answer_that_does_not_come_is_asked_again \
  each_run_has_its_own_list \
  an_empty_list_is_a_no \
  wrong_arguments_are_no_proof \
  the_list_is_the_one_of_the_workflows \
  the_step_that_asks \
  the_condition_of_the_package

echo "[proof-test] OK"
