#!/usr/bin/env bash
# Runs a few tests or scenarios of a branch on a Linux machine of GitHub, and
# prints only what is red. The branch needs no pull request, only a push.
#
#   ./scripts/try.sh --tests "waits:: the_end_of_the_pool"
#   ./scripts/try.sh --tests all --crates vapor-providers
#   ./scripts/try.sh --scenarios S137,S208 --rounds 5 [<branch>]
#
#   --tests <names>      parts of the names of tests, or `all`
#   --crates <names>     the crates of these tests (vapor-daemon)
#   --scenarios <ids>    scenarios of Tier E2E
#   --rounds <1 to 20>   how many times (1)
#   <branch>             a branch on GitHub (the one of this checkout)
#
# A list has a comma or a space between its names. The status is 0 when all is
# green, 1 when something is red or did not run, and 2 for a wrong call.
#
# The logs are public. So no run has a secret or the account of Google Drive,
# and a private word in the names stops the script (scripts/words.sh).
#
# try.yml runs `try.sh job`, which reads the TRY_* variables.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPORT_BEGINS="[try] report"
REPORT_ENDS="[try] end of the report"

stop() {
  echo "[try] $1" >&2
  exit "${2:-2}"
}

# These four reach a shell on both machines. No name begins with a dash, which
# would make it an option.
check_what_runs() {
  local name allowed='^[A-Za-z0-9_:, -]*$'
  for name in "$tests" "$crates" "$scenarios"; do
    [[ "$name" =~ $allowed ]] || stop "a name has letters, digits, and _ - : only"
    [[ ! " ${name//,/ }" == *" -"* ]] || stop "a name does not begin with a dash"
  done
  [[ "$rounds" =~ ^([1-9]|1[0-9]|20)$ ]] || stop "--rounds is a number from 1 to 20"
  read -r -a tests_list <<<"${tests//,/ }"
  read -r -a crates_list <<<"${crates//,/ }"
  read -r -a scenarios_list <<<"$(tr 'a-z,' 'A-Z ' <<<"$scenarios")"
  [[ -n "${tests_list[*]-}${scenarios_list[*]-}" ]] || stop "name tests or scenarios: --tests, --scenarios"
  [[ -z "${tests_list[*]-}" || -n "${crates_list[*]-}" ]] || stop "--crates names no crate"
  [[ " ${tests_list[*]-} " != *" all "* || ${#tests_list[@]} -eq 1 ]] || stop "\`all\` stands alone"
  for name in ${scenarios_list[@]+"${scenarios_list[@]}"}; do
    [[ "$name" =~ ^[SR][0-9]+$ ]] || stop "a scenario has an id such as S137"
  done
}

# -- On the machine of GitHub ---------------------------------------------

# The job ends after 60 minutes, and the report has to come before that.
MOST_SECONDS=3000

# Runs a command with its output in a log, and notes how it ended. With no time
# left it runs nothing, and the report says which rounds are missing.
part() { # <round> <kind> <command>...
  local round="$1" kind="$2" began=$SECONDS status=0 limit=()
  shift 2
  ((SECONDS < MOST_SECONDS)) || return 0
  ! command -v timeout >/dev/null || limit=(timeout --kill-after=10 "$((MOST_SECONDS - SECONDS))")
  echo "[try] round $round of $rounds: $*"
  ${limit[@]+"${limit[@]}"} "$@" >"$logs/$round-$kind.log" 2>&1 || status=$?
  printf '%s\t%s\t%s\t%s\n' "$round" "$kind" "$status" "$((SECONDS - began))" >>"$logs/ended"
  if [[ "$status" != 0 ]]; then
    echo "::group::The whole log of the $kind of round $round"
    cat "$logs/$round-$kind.log"
    echo "::endgroup::"
  fi
}

job() {
  tests="${TRY_TESTS:-}" crates="${TRY_CRATES:-vapor-daemon}"
  scenarios="${TRY_SCENARIOS:-}" rounds="${TRY_ROUNDS:-1}"
  check_what_runs
  logs="$(mktemp -d)"
  : >"$logs/ended"
  local round name known names=() ids=""
  # `run <crate>` runs nothing and is green for a crate that is not there.
  known="$(grep -hm1 '^name = ' core/*/Cargo.toml tools/*/Cargo.toml)"
  for name in "${crates_list[@]}"; do
    grep -qxF "name = \"$name\"" <<<"$known" || stop "no crate has the name $name"
  done
  [[ "${tests_list[*]-}" == all ]] || names=(-- ${tests_list[@]+"${tests_list[@]}"})
  # So the time of a round is the time of the tests.
  if [[ -n "${tests_list[*]-}" ]]; then part 0 compile ./scripts/rust/test.sh build; fi
  ids="$(IFS=,; echo "${scenarios_list[*]-}")"
  for ((round = 1; round <= rounds; round++)); do
    # A program that does not compile has nothing to run.
    ! grep -qE $'^0\tcompile\t[^0]' "$logs/ended" || break
    if [[ -n "${tests_list[*]-}" ]]; then
      part "$round" tests ./scripts/rust/test.sh run "${crates_list[@]}" ${names[@]+"${names[@]}"}
    fi
    if [[ -n "$ids" ]]; then
      part "$round" scenarios ./scripts/e2e.sh --jobs 32 --only "$ids"
    fi
  done
  python3 -I -c "$REPORT" "$logs" "$rounds" "$REPORT_BEGINS" "$REPORT_ENDS" \
    "${tests_list[*]-}" "${scenarios_list[*]-}"
}

REPORT='
import collections, pathlib, re, sys
logs, rounds, begins, ends, tests, scenarios = sys.argv[1:]
logs, tests, scenarios = pathlib.Path(logs), tests.split(), scenarios.split()
MOST = 60
red, told, seconds, ran = collections.Counter(), set(), collections.defaultdict(list), {}
out = [begins]

def tell(name, lines):
    """The message of a name one time, however often it is red."""
    red[name] += 1
    if name not in told:
        told.add(name)
        out.extend([f"  RED {name}"] + ["    " + line for line in lines[:MOST]])
        if len(lines) > MOST:
            out.append(f"    ... {len(lines) - MOST} lines more in the log of the run")

RAN = re.compile(r"^test (\S+)(?: - should panic.*)? \.\.\. (ok|FAILED)$", re.M)

def of_tests(text):
    parts = re.split(r"^---- (.+?) stdout ----$", text, flags=re.M)
    said = {name: re.split(r"^failures:$", body, flags=re.M)[0].strip().splitlines()
            for name, body in zip(parts[1::2], parts[2::2])}
    results = RAN.findall(text)
    for name in dict.fromkeys([name for name, end in results if end == "FAILED"] + list(said)):
        yield name, said.get(name, [])
    ran["tests"] = len(results)
    ignored = re.findall(r"^test (\S+) \.\.\. (ignored.*)$", text, re.M)
    for name in tests:
        if not results if name == "all" else not any(name in one for one, _ in results):
            why = [f"{one}: {reason}" for one, reason in ignored if name in one]
            yield name, why or ["no test of these crates with this name ran"]

def of_scenarios(text):
    ran["scenarios"] = len(re.findall(r"^\[e2e\] (?:PASS|KNOWN-GAP|FAIL|FIXED\?) ", text, re.M))
    for name in scenarios:
        ended = re.search(rf"^\[e2e\] (PASS|KNOWN-GAP|FAIL|FIXED\?|SKIP) {name}: (.*)$", text, re.M)
        if not ended:
            yield name, ["it has no verdict"]
        elif ended[1] == "SKIP":
            yield name, [f"it did not run: {ended[2]}"]
        elif ended[1] in ("FAIL", "FIXED?"):
            # A reason can have more lines, such as the files that differ.
            more = re.findall(rf"^\[e2e\]   {name}: (.*(?:\n(?!\[e2e\]).*)*)", text, re.M)
            yield name, "\n".join(more or [ended[2]]).splitlines()

for line in (logs / "ended").read_text().splitlines():
    round_, kind, status, took = line.split("\t")
    text = (logs / f"{round_}-{kind}.log").read_text(errors="replace")
    text = re.sub(r"\x1b\[[0-9;]*m", "", text)
    if kind != "compile":
        seconds[kind].append(int(took))
    found = list({"tests": of_tests, "scenarios": of_scenarios}.get(kind, lambda _: [])(text))
    if status != "0" and not re.search(r" \.\.\. FAILED$|^\[e2e\] (FAIL|FIXED\?) ", text, re.M):
        # The compiler, a crash, or the limit of time: the end of the log has it.
        found.append((f"the {kind}" if kind != "compile" else "the compiler", text.splitlines()[-MOST:]))
    if found:
        out.append(f"round {round_}, {kind}: red")
    for name, lines in found:
        tell(name, lines)

for kind, took in seconds.items():
    if took:
        out.append(f"{kind}: {len(took)} of {rounds} rounds, {ran[kind]} ran in the last one, {min(took)} to {max(took)} s each")
for kind, asked in (("tests", tests), ("scenarios", scenarios)):
    if asked and len(seconds[kind]) < int(rounds):
        out.append(f"RED: only {len(seconds[kind])} of {rounds} rounds of the {kind} ran")
        red[f"the rounds of the {kind}"] = int(rounds) - len(seconds[kind])
for name, count in red.most_common():
    out.append(f"red {count} of {rounds}: {name}")
out.append("RED" if red else "GREEN")
print("\n".join(out + [ends]))
sys.exit(1 if red else 0)
'

# -- On the machine of the contributor --------------------------------------

start() {
  tests="" crates="vapor-daemon" scenarios="" rounds=1
  local branch="" commit mark run="" try_again look answer="" log
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --tests | --crates | --scenarios | --rounds)
        [[ $# -gt 1 ]] || stop "$1 needs a value"
        printf -v "${1#--}" '%s' "$2"
        shift 2
        ;;
      -h | --help) sed -n '2,/^set /{/^set /d;s/^# \{0,1\}//;p;}' "${BASH_SOURCE[0]}"; exit 0 ;;
      -*) stop "unknown option $1" ;;
      *)
        [[ -z "$branch" ]] || stop "one branch at a time"
        branch="$1"
        shift
        ;;
    esac
  done
  check_what_runs
  cd "$ROOT_DIR"
  [[ -n "$branch" ]] || branch="$(git symbolic-ref --quiet --short HEAD)" ||
    stop "this checkout is on no branch: name the one on GitHub"
  git check-ref-format "refs/heads/$branch" || stop "that is no name of a branch"
  printf '%s\n' "$tests" "$crates" "$scenarios" "$branch" | ./scripts/words.sh file - ||
    stop "nothing was started" 1

  commit="$(git ls-remote origin "refs/heads/$branch" | cut -f1)"
  [[ "$commit" =~ ^[0-9a-f]{40}$ ]] || stop "GitHub has no branch $branch: push it first" 1
  echo "[try] $branch as it is on GitHub, ${commit:0:9}"
  if [[ "$(git rev-parse HEAD)" != "$commit" ]]; then
    echo "[try] this checkout is at another commit"
  elif [[ -n "$(git status --porcelain)" ]]; then
    echo "[try] this checkout has changes that are not on GitHub"
  fi

  mark="$(date +%s)-$RANDOM"
  gh workflow run try.yml --ref main -f commit="$commit" -f tests="$tests" -f crates="$crates" \
    -f scenarios="$scenarios" -f rounds="$rounds" -f mark="$mark" >/dev/null
  for try_again in 1 2 3 4 5 6; do
    sleep 5
    run="$(gh run list --workflow try.yml --limit 30 --json databaseId,displayTitle \
      --jq ".[] | select(.displayTitle == \"try $mark\") | .databaseId")" || run=""
    [[ -z "$run" ]] || break
  done
  [[ -n "$run" ]] || stop "the run did not start within ${try_again} looks: gh run list --workflow try.yml" 1
  echo "[try] run $run started; it goes on when this script ends: gh run view $run"

  # One request a minute: all agents share the requests of an hour. The run
  # ends itself after 60 minutes, and it can wait for a machine before that.
  for ((look = 0; look < 90; look++)); do
    sleep 60
    answer="$(gh run view "$run" --json status,conclusion --jq '"\(.status) \(.conclusion)"')" || answer=""
    [[ "$answer" != completed* ]] || break
  done
  [[ "$answer" == completed* ]] || stop "run $run did not end within 90 minutes, or GitHub does not answer" 1
  log="$(gh run view "$run" --log)" || log=""
  if [[ -z "$log" ]]; then
    # It can come some seconds after the end of the run.
    sleep 20
    log="$(gh run view "$run" --log)" || log=""
  fi
  python3 -I -c "$FILTER" "$REPORT_BEGINS" "$REPORT_ENDS" <<<"$log" ||
    stop "the run ended as ${answer#completed } with no report: gh run view $run --log" 1
  [[ "$answer" == "completed success" ]] || exit 1
}

# `gh` puts the job, the step, and the time before each line. A run with no
# report still has what the script and the workflow said.
FILTER='
import re, sys
begins, ends = sys.argv[1:]
lines = [re.sub(r"^\ufeff?\S+Z ", "", line.rstrip("\r\n").split("\t", 2)[-1]) for line in sys.stdin]
if begins not in lines or ends not in lines:
    print("\n".join(line for line in lines if line.startswith("[try] ")))
    sys.exit(1)
print("\n".join(lines[lines.index(begins) + 1 : lines.index(ends)]))
'

if [[ "${1:-}" == job ]]; then job; else start "$@"; fi
