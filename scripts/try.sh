#!/usr/bin/env bash
# Runs tests or scenarios of a branch on Linux and Windows machines of GitHub,
# and prints only what is red. The branch needs no pull request, only a push.
#
#   ./scripts/try.sh --changed --scenarios S137
#   ./scripts/try.sh --tests "waits:: the_end_of_the_pool" --on windows
#   ./scripts/try.sh --tests all --crates vapor-providers
#   ./scripts/try.sh --scenarios S137,S208 --rounds 5 [<branch>]
#   ./scripts/try.sh --all
#   ./scripts/try.sh --all --merge <commit>,<commit>
#
#   --changed            clippy, and every test of the crates and scripts that
#                        the branch changes, on both systems. A crate that uses
#                        a changed one compiles, and the pull request tests it
#   --all                clippy, every test of every crate, and the script tests,
#                        on both systems, and every scenario on Linux: for a tree
#                        that no pull request tests, such as one of two branches
#                        together. It is not all that a pull request runs
#                        (docs/ci/overview.md)
#   --merge <commits>    with --all, and with no branch: the tree that `main` has
#                        after the merge of these pull requests, in this order. A
#                        commit has all 40 digits, and it is the head of an open
#                        pull request from a branch of this repository, into `main`
#                        or into one before it. The machine merges them, so no such
#                        tree goes to GitHub. The report has the id of the tree, and
#                        what is left for a Mac
#   --tests <names>      parts of the names of tests, or `all`
#   --crates <names>     the crates of these tests (vapor-daemon), or `all`
#   --scenarios <ids>    scenarios of Tier E2E, or `all`. They run on Linux only
#   --on <system>        linux, windows, or both (both with --changed and --all,
#                        and else linux)
#   --rounds <1 to 20>   how many times (1)
#   <branch>             a branch on GitHub (the one of this checkout)
#
# A list has a comma or a space between its names. The status is 0 when all is
# green, 1 when something is red or did not run, and 2 for a wrong call.
#
# The logs are public. So no run has a secret or the account of Google Drive,
# and a private word in the names stops the script (scripts/words.sh).
#
# try.yml runs `try.sh merge` and `try.sh job`, which read the TRY_* variables.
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
  [[ "$changed" == true || -n "${tests_list[*]-}${scenarios_list[*]-}" ]] ||
    stop "say what to run: --all, --changed, --tests, --scenarios"
  [[ -z "${tests_list[*]-}" || -n "${crates_list[*]-}" ]] || stop "--crates names no crate"
  crates="${crates_list[*]-}"
  for name in "${tests_list[*]-}" "${crates_list[*]-}" "${scenarios_list[*]-}"; do
    [[ ! " $name " =~ " "(all|ALL)" " || "$name" =~ ^(all|ALL)$ ]] || stop "\`all\` stands alone"
  done
  for name in ${scenarios_list[@]+"${scenarios_list[@]}"}; do
    [[ "$name" =~ ^([SR][0-9]+|ALL)$ ]] || stop "a scenario has an id such as S137"
  done
}

# The commits of `merge`, in `merges`. All digits, so that each one names one
# state of the code, also after a push. It asks for the whole text, because
# `read` drops what comes after the first line.
read_merges() {
  local id
  merges=()
  [[ -n "$merge" ]] || return 0
  [[ "$merge" =~ ^[0-9a-f]{40}([,\ ]+[0-9a-f]{40})*$ ]] ||
    stop "--merge takes commits with all 40 digits, with a comma or a space between them"
  read -r -a merges <<<"${merge//,/ }"
  for id in "${merges[@]}"; do
    [[ "$(printf '%s\n' "${merges[@]}" | grep -cx "$id")" == 1 ]] || stop "a commit is there two times: $id"
  done
}

# -- On the machine of GitHub ---------------------------------------------

# Puts the pull requests of TRY_MERGE onto `main`, each one as the one commit
# that GitHub makes of it at the merge. The checkout is `main`.
merge_them() {
  local merge="${TRY_MERGE:-}" merges=() refs id number said status
  read_merges
  [[ -n "${merges[*]-}" ]] || stop "--merge names no commit"
  refs="$(git ls-remote origin)"
  grep -qx "$(git rev-parse HEAD)"$'\trefs/heads/main' <<<"$refs" || stop "\`main\` moved: start it again" 1
  for id in "${merges[@]}"; do
    # A fork has no branch here, but its commit is the head of a pull request.
    grep -q "^$id"$'\trefs/heads/' <<<"$refs" || stop "no branch of this repository ends at $id" 1
    # An open pull request has a merge of its own, and GitHub removes it at the end.
    # One with a conflict from its start has none.
    number="$(sed -n "s#^$id"$'\t''refs/pull/\([0-9]*\)/head$#\1#p' <<<"$refs" | while read -r number; do
      ! grep -q $'\t'"refs/pull/$number/merge$" <<<"$refs" || echo "$number"
    done)"
    [[ -n "$number" ]] || stop "no open pull request has the head $id, or it had a conflict from its start" 1
  done
  git fetch --quiet --filter=blob:none origin "${merges[@]}"
  export GIT_AUTHOR_NAME=try GIT_AUTHOR_EMAIL=try@localhost GIT_COMMITTER_NAME=try GIT_COMMITTER_EMAIL=try@localhost
  for id in "${merges[@]}"; do
    status=0
    said="$(git merge-tree --write-tree --name-only --no-messages HEAD "$id")" || status=$?
    case "$status" in
      0) ;;
      1) stop "$id has a conflict with \`main\` or with the ones before it: $(tail -n +2 <<<"$said" | tr '\n' ' ')" 1 ;;
      *) stop "git cannot merge $id" 1 ;;
    esac
    git checkout --quiet --detach "$(git commit-tree "$said" -p HEAD -m "try: $id")"
    echo "[try] with $id: tree $said"
  done
}

# What the commits after `$1` change and only a Mac compiles: the app with what it
# bundles, the scripts for Swift, the files for macOS, and in the others the lines
# under a condition for macOS.
left_for_a_mac() {
  local status file
  # shellcheck source=scripts/parts.sh
  source "$ROOT_DIR/scripts/parts.sh" || return
  # A failure must not look like an empty list, and `set -e` is off in here.
  git -c core.quotePath=false diff --name-status --no-renames "$1" HEAD | while IFS=$'\t' read -r status file; do
    # For CI, a file of the app that comes or goes is one of every system.
    case "$(vapor_class_of M "$file"):$file" in
      macos:* | apps:* | *macos*.rs | *:scripts/swift/* | *:scripts/cards.sh | *:Cargo.lock) echo "$file" ;;
    esac
  done || return
  python3 -I -X utf8 -c "$UNDER_A_CONDITION" "$1"
}

# `rustfmt` ends each item at the depth of its start, so the depth says how far a
# condition goes: over a function, an `impl`, or a whole module.
UNDER_A_CONDITION='
import re, subprocess, sys

def git(*command):
    done = subprocess.run(["git", "-c", "core.quotePath=false", *command], stdout=subprocess.PIPE, check=True)
    return done.stdout.decode("utf-8", "replace")

def is_for_a_mac(line):
    # Next to Linux, only a Mac is left of the systems that compile such code.
    if re.search(r"not\((any\()?target_os = \"linux\"", line):
        return True
    return "target_os = \"macos\"" in line.replace("not(target_os = \"macos\")", "") and "\"linux\"" not in line

def depth(line):
    return len(line) - len(line.lstrip())

def lines_for_a_mac(path, lines):
    if not path.endswith((".rs", ".toml")):
        return set(range(len(lines))) if any("__APPLE__" in line for line in lines) else set()
    found = set()
    for at, line in enumerate(lines):
        if not is_for_a_mac(line):
            continue
        first, start = at, line.lstrip()
        if path.endswith(".toml"):
            last = next((n for n in range(at + 1, len(lines)) if lines[n].startswith("[")), len(lines)) - 1
            found.update(range(at, last + 1))
            continue
        if start.startswith("#!["):
            return set(range(len(lines)))
        if not start.startswith("#"):
            # The later lines of a long attribute, or a condition in the code of a function.
            above = range(at - 1, -1, -1)
            first = next((n for n in above[:8] if lines[n].lstrip().startswith("#[") and not lines[n].rstrip().endswith("]")), None)
            if first is None:
                first = next((n for n in above if depth(lines[n]) < depth(line) and re.search(r"\bfn \w", lines[n])), at)
        last = first
        for last in range(first, len(lines)):
            text = lines[last].strip()
            if last < at or not text or depth(lines[last]) != depth(lines[first]) or text.startswith(("#", "//", ")]")):
                continue
            if text[0] == "}" and not text.startswith("} else") or text[0] != "}" and text[-1] in ";},":
                break
        found.update(range(first, last + 1))
    return found

base = sys.argv[1]
changed, path = {}, ""
for row in git("diff", "--unified=0", "--no-renames", "--no-color", "--no-ext-diff", "--src-prefix=a/", "--dst-prefix=b/",
               base, "HEAD", "--", "*.rs", "*Cargo.toml", "*.c", "*.h", "*.m").splitlines():
    if row.startswith("diff --git "):
        path = row.rsplit(" b/", 1)[1]
    elif hunk := re.match(r"@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", row):
        for side, start, count in ((base, hunk[1], hunk[2]), ("HEAD", hunk[3], hunk[4])):
            lines = range(int(start) - 1, int(start) - 1 + int(count if count is not None else 1))
            changed.setdefault((path, side), set()).update(lines)
for (path, side), lines in changed.items():
    if lines and lines & lines_for_a_mac(path, git("show", f"{side}:{path}").splitlines()):
        print(path)
'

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
  scenarios="${TRY_SCENARIOS:-}" rounds="${TRY_ROUNDS:-1}" changed="${TRY_CHANGED:-false}"
  local merge="${TRY_MERGE:-}" merges=() base tree="" for_a_mac=""
  check_what_runs
  read_merges
  logs="$(mktemp -d)"
  : >"$logs/ended"
  if [[ -n "${merges[*]-}" ]]; then
    base="$(git rev-parse "HEAD~${#merges[@]}")"
    tree="\`main\` at ${base:0:9}"
    for ((round = 0; round < ${#merges[@]}; round++)); do
      tree+=$'\n'"with ${merges[round]:0:9}: tree $(git rev-parse "HEAD~$((${#merges[@]} - round - 1))^{tree}")"
    done
    for_a_mac="$(left_for_a_mac "$base" | sort -u)" || stop "it is not known what is left for a Mac" 1
  fi
  local round name known names=() which=() everything=false
  # `run <crate>` runs nothing and is green for a crate that is not there.
  # The files of a Windows checkout have other line ends.
  known="$(grep -hm1 '^name = ' core/*/Cargo.toml tools/*/Cargo.toml | tr -d '\r')"
  [[ "${crates_list[*]-}" != all ]] || crates_list=()
  for name in ${crates_list[@]+"${crates_list[@]}"}; do
    grep -qxF "name = \"$name\"" <<<"$known" || stop "no crate has the name $name"
  done
  [[ "${tests_list[*]-}" == all ]] || names=(-- ${tests_list[@]+"${tests_list[@]}"})
  local run_tests=(./scripts/rust/test.sh run ${crates_list[@]+"${crates_list[@]}"} ${names[@]+"${names[@]}"})
  # So the time of a round is the time of the tests.
  if [[ "$changed" == true ]]; then
    tests_list=(all)
    run_tests=(./scripts/test.sh --branch)
    part 0 clippy ./scripts/rust/lint.sh clippy
    part 0 compile ./scripts/test.sh --branch --no-run
  elif [[ -n "${tests_list[*]-}" ]]; then
    [[ "${tests_list[*]} $crates" != "all all" ]] || everything=true
    [[ "$everything" == false ]] || part 0 clippy ./scripts/rust/lint.sh clippy
    # One system is enough for the checks that read texts.
    if [[ -n "$tree" && "$(uname -s)" == Linux ]]; then
      part 0 texts ./scripts/lint.sh docs
      part 0 format ./scripts/rust/format.sh check
    fi
    part 0 compile ./scripts/rust/test.sh build
  fi
  [[ "${scenarios_list[*]-}" == ALL ]] || which=(--only "$(IFS=,; echo "${scenarios_list[*]-}")")
  for ((round = 1; round <= rounds; round++)); do
    # A program that does not compile has nothing to run.
    ! grep -qE $'^0\tcompile\t[^0]' "$logs/ended" || break
    if [[ -n "${tests_list[*]-}" ]]; then
      part "$round" tests "${run_tests[@]}"
    fi
    # Apart from the tests of the crates, so a red one of those hides none here.
    [[ "$everything" == false ]] || part "$round" scripts ./scripts/test.sh --scripts
    if [[ -n "${scenarios_list[*]-}" ]]; then
      part "$round" scenarios ./scripts/e2e.sh --jobs 32 ${which[@]+"${which[@]}"}
    fi
  done
  # From standard input: Git for Windows changes what looks like a path in the
  # arguments of a program, and here only the first one is a path.
  python3 -I -X utf8 - "$logs" "$rounds" "$REPORT_BEGINS" "$REPORT_ENDS" \
    "${tests_list[*]-}" "${scenarios_list[*]-}" "$changed" "$everything" "$tree" "$for_a_mac" <<<"$REPORT"
}

REPORT='
import collections, pathlib, re, sys
logs, rounds, begins, ends, tests, scenarios, changed, everything, tree, for_a_mac = sys.argv[1:]
logs, tests, scenarios = pathlib.Path(logs), tests.split(), scenarios.split()
changed, everything = changed == "true", everything == "true"
MOST = 60
red, told, seconds, ran = collections.Counter(), set(), collections.defaultdict(list), {}
skipped = 0
out = [begins] + tree.splitlines()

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
    # Each test of a script ends with the time that it took, the red ones too.
    scripts = re.split(r"^\[test\] (scripts/tests/\S+) took .*$", text, flags=re.M)
    scripts = dict(zip(scripts[1::2], scripts[0::2]))
    ran[kind] = len(results) + len(scripts)
    for name in " ".join(re.findall(r"^\[test\] FAILED: (.*)$", text, re.M)).split():
        yield name, scripts.get(name, "").strip().splitlines()[-MOST:]
    if kind == "scripts":
        if not results and not scripts and status == "0":
            yield "the script tests", ["no script test ran"]
        return
    # 101 is a program with a red test. Any other end is a crash, and it can
    # stand next to a red test of another program.
    crashes = re.findall(r"process didn.t exit successfully: .*(?<!: 101\))$", text, re.M)
    if crashes and "FAILED" in dict(results).values():
        yield "a program of tests", crashes
    if status != "0" and not scripts and re.search(r"^\[test\] this checks .*the script tests of", text, re.M):
        out.append("the script tests did not run, because the tests before them are red")
    ignored = re.findall(r"^test (\S+) \.\.\. (ignored.*)$", text, re.M)
    for name in tests:
        if not ran["tests"] and not changed if name == "all" else not any(name in one for one, _ in results):
            why = [f"{one}: {reason}" for one, reason in ignored if name in one]
            yield name, why or ["no test ran" if name == "all" else "no test of these crates with this name ran"]

def of_scenarios(text):
    global skipped
    skipped = len(re.findall(r"^\[e2e\] SKIP ", text, re.M))
    ran["scenarios"] = len(re.findall(r"^\[e2e\] (?:PASS|KNOWN-GAP|FAIL|FIXED\?) ", text, re.M))
    names = scenarios
    if names == ["ALL"]:
        # What this machine cannot run is no fault here.
        names = re.findall(r"^\[e2e\] (?:FAIL|FIXED\?) (\w+): ", text, re.M)
        if not ran["scenarios"] and status == "0":
            yield "the scenarios", text.splitlines()[-MOST:] or ["no scenario ran"]
    for name in names:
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
    if round_ == "0":
        out.append(f"{kind}: {took} s")
    else:
        seconds[kind].append(int(took))
    found = list({"tests": of_tests, "scripts": of_tests, "scenarios": of_scenarios}.get(kind, lambda _: [])(text))
    # A script test can print such a line of its own, so it counts only when it
    # gave a name.
    if status != "0" and not (found and re.search(r" \.\.\. FAILED$|^\[(e2e|test)\] (FAIL|FIXED\?|FAILED:) ", text, re.M)):
        # A crash or the limit of time: the end of the log has it. Of the
        # compiler the first error counts, because the later ones can follow it.
        lines = text.splitlines()
        first = next((at for at, line in enumerate(lines) if line.startswith("error")), None)
        if round_ != "0" or first is None:
            first = -MOST
        # `timeout` ended it: 124, or 137 when it had to kill.
        late = ["the machine had no more time: all rounds together get 50 minutes"] if status in ("124", "137") else []
        found.append(({"compile": "the compiler", "clippy": "clippy", "scripts": "the script tests"}.get(kind, f"the {kind}"), late + lines[first:]))
    if round_ == "1" and kind == "tests":
        # What `--changed` chose, because a crate that only uses a changed one
        # compiles and does not run.
        out.extend(re.findall(r"^\[test\] this checks .*", text, re.M))
    if found:
        if round_ != "0":
            out.append(f"round {round_}, {kind}: red")
    for name, lines in found:
        tell(name, lines)

for kind, took in seconds.items():
    if took:
        ran_there = f"{ran[kind]} ran" + (f" and {skipped} did not run on this system" if kind == "scenarios" and skipped else "")
        out.append(f"{kind}: {len(took)} of {rounds} rounds, {ran_there} in the last one, {min(took)} to {max(took)} s each")
for kind, asked in (("tests", tests), ("scripts", everything), ("scenarios", scenarios)):
    if asked and len(seconds[kind]) < int(rounds):
        out.append(f"RED: only {len(seconds[kind])} of {rounds} rounds of the {kind} ran")
        red[f"the rounds of the {kind}"] = int(rounds) - len(seconds[kind])
for name, count in red.most_common():
    out.append(f"red: {name}" if name in ("clippy", "the compiler") else f"red {count} of {rounds}: {name}")
if tree:
    out.append("no Mac compiled or ran any of this. Also not run here: the Swift tests, the release build, the check of the")
    out.append("  dependencies, and the contract of the service"
               + ("" if scenarios else ". Every scenario, the texts, and the format run on Linux only"))
if for_a_mac:
    files = for_a_mac.splitlines()
    out += [f"A MAC HAS TO TEST THIS TOO: {len(files)} changed files have code that only a Mac compiles"] + ["  " + file for file in files]
out.append("RED" if red else "GREEN" if sum(ran.values()) else "NOTHING RAN")
print("\n".join(out + [ends]))
sys.exit(1 if red else 0)
'

# -- On the machine of the contributor --------------------------------------

start() {
  tests="" crates="vapor-daemon" scenarios="" rounds=1 changed=false
  local all=false on="" systems system list="" named=false branch="" commit mark run="" try_again look answer="" log said status
  local merge="" merges=() id number heads=""
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --all) all=true; shift ;;
      --changed) changed=true; shift ;;
      --tests | --crates | --scenarios | --rounds | --on | --merge)
        [[ $# -gt 1 ]] || stop "$1 needs a value"
        case "$1" in --tests | --crates) named=true ;; esac
        [[ "$1" != --merge || -n "$2" ]] || stop "--merge names no commit"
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
  if [[ "$all" == true ]]; then
    [[ "$changed $named$scenarios" == "false false" ]] || stop "--all runs everything, so name nothing next to it"
    tests=all crates=all
    [[ "$on" == windows ]] || scenarios=all
  fi
  check_what_runs
  read_merges
  if [[ -n "$merge" ]]; then
    [[ "$all:$branch" == true: ]] || stop "--merge goes with --all, and with no branch"
    branch=main
  fi
  [[ "$changed" == false || "$named" == false ]] || stop "--changed finds the tests by itself"
  case "${on:-$changed $all}" in
    linux | "false false") systems=(ubuntu-latest) ;;
    windows) systems=(windows-latest) ;;
    both | *true*) systems=(ubuntu-latest windows-latest) ;;
    *) stop "--on is linux, windows, or both" ;;
  esac
  [[ "$on" != windows || -z "${scenarios_list[*]-}" ]] || stop "the scenarios run on Linux only"
  [[ "$on" != both || "$changed" == true || -n "${tests_list[*]-}" ]] || stop "the scenarios run on Linux only"
  for system in "${systems[@]}"; do list+="${list:+,}\"$system\""; done
  cd "$ROOT_DIR"
  [[ -n "$branch" ]] || branch="$(git symbolic-ref --quiet --short HEAD)" ||
    stop "this checkout is on no branch: name the one on GitHub"
  git check-ref-format "refs/heads/$branch" || stop "that is no name of a branch"
  printf '%s\n' "$tests" "$crates" "$scenarios" "$branch" | ./scripts/words.sh file - ||
    stop "nothing was started" 1

  commit="$(git ls-remote origin "refs/heads/$branch" | cut -f1)"
  [[ "$commit" =~ ^[0-9a-f]{40}$ ]] || stop "GitHub has no branch $branch: push it first" 1
  echo "[try] $branch as it is on GitHub, ${commit:0:9}"
  for id in ${merges[@]+"${merges[@]}"}; do
    said="$(gh api "repos/{owner}/{repo}/commits/$id/pulls" --jq ".[] | select(.state == \"open\" and
      .head.sha == \"$id\" and .head.repo.full_name == .base.repo.full_name) | \"\(.number) \(.base.ref) \(.head.ref)\"")" || said=""
    said="${said%$'\r'}"
    [[ "$said" =~ ^([0-9]+)\ ([^[:space:]]+)\ ([^[:space:]]+)$ ]] ||
      stop "$id is not the head of one open pull request from a branch of this repository" 1
    number="${BASH_REMATCH[1]}"
    # One of a stack goes into the branch of the one before it, until that is merged.
    [[ " main$heads " == *" ${BASH_REMATCH[2]} "* ]] ||
      stop "#$number goes into ${BASH_REMATCH[2]}: put the pull request of that branch before it" 1
    heads+=" ${BASH_REMATCH[3]}"
    echo "[try] with #$number at ${id:0:9}"
  done
  if [[ -n "$merge" ]]; then
    :
  elif [[ "$(git rev-parse HEAD)" != "$commit" ]]; then
    echo "[try] this checkout is at another commit"
  elif [[ -n "$(git status --porcelain)" ]]; then
    echo "[try] this checkout has changes that are not on GitHub"
  fi

  mark="$(date +%s)-$RANDOM"
  gh workflow run try.yml --ref main -f commit="$commit" -f tests="$tests" -f crates="$crates" \
    -f scenarios="$scenarios" -f rounds="$rounds" -f changed="$changed" -f systems="[$list]" \
    -f merge="$(IFS=,; echo "${merges[*]-}")" -f mark="$mark" >/dev/null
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
  # The log of a machine can come some seconds after the end of the run.
  for try_again in 1 2; do
    log="$(gh run view "$run" --log)" || log=""
    status=0
    said="$(python3 -I -c "$FILTER" "$REPORT_BEGINS" "$REPORT_ENDS" "${systems[@]}" <<<"$log")" || status=$?
    [[ "$status" == 3 && "$try_again" == 1 ]] || break
    sleep 20
  done
  echo "$said"
  case "$status" in
    0) ;;
    4) stop "no test ran on any system" 1 ;;
    *) stop "the run ended as ${answer#completed } with no report: gh run view $run --log" 1 ;;
  esac
  [[ "$answer" == "completed success" ]] || exit 1
}

# `gh` puts the job, the step, and the time before each line. A machine with no
# report still has what the script and the workflow said.
# The whole log of a red part comes before the report, and a test of this script
# can print a report there. So the last one counts.
FILTER='
import collections, re, sys
begins, ends, *systems = sys.argv[1:]
said, missing, last = collections.defaultdict(list), False, []
for line in sys.stdin:
    job, _, text = (line.rstrip("\r\n").split("\t", 2) + ["", ""])[:3]
    said[job].append(re.sub(r"^\ufeff?\S+Z ", "", text))
for system in systems:
    lines = said[f"try ({system})"]
    if len(systems) > 1:
        print(f"-- {system}")
    start = max((at for at, line in enumerate(lines) if line == begins), default=None)
    if start is not None and ends in lines[start:]:
        lines = lines[start + 1 : lines.index(ends, start)]
        last += lines[-1:]
    else:
        lines = [line for line in lines if line.startswith("[try] ")] + [f"[try] no report of {system}"]
        missing = True
    print("\n".join(lines))
sys.exit(3 if missing else 4 if set(last) == {"NOTHING RAN"} else 0)
'

case "${1:-}" in
  job) job ;;
  merge) merge_them ;;
  *) start "$@" ;;
esac
