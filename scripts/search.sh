#!/usr/bin/env bash
# The random search for lost files that each release runs, and its verdict.
#
#   search.sh plan                     the size of the search and the release to
#                                      compare with, as <name>=<value> lines
#                                      for a workflow
#   search.sh words <found> <list>     writes the red programs of the search
#                                      into a list that perf.sh --search runs.
#                                      stdout: the machines for them, as a line
#                                      for a workflow
#   search.sh verdict <found> [<file>] judges the search. The table goes to
#                                      stdout, and to <file> too. Status 1:
#                                      a new fault, or no verdict. For one
#                                      version a new loss is only named
#
# <found> holds one folder for each machine: `search-<n>` with the seeds,
# `search-here-<n>` with the red programs again on this tree, and
# `search-last-<n>` with the same programs on the last release.
#
# A red program alone says little. About 8 of 100 000 are red with no new
# fault: a person removed the text in a way that the test cannot tell from
# a loss, or the fault is known and in every release so far. So each red
# program runs again in many orders, here and on the last release. A fault
# that came since then is red here and not there.
#
# VAPOR_SEARCH_PROGRAMS holds the red programs of other searches. With it, `words`
# and `verdict` compare these, on VAPOR_SEARCH_LIST_MACHINES machines for both sides.
set -euo pipefail

# The first seed comes from the id of the run, so no two runs search the same
# programs. A repeat of the job `plan` keeps the id, so the next two tries have seeds of
# their own too. A machine begins a million seeds after the one before it. A
# search by hand has a seed of 12 digits at most, which is below all of these.
SEEDS_OF_A_TRY=20000000
SEEDS_OF_A_RUN=$((3 * SEEDS_OF_A_TRY))
MACHINES=18
MINUTES=25
AGAIN_MACHINES=9
AGAIN_ORDERS=2000

case "${1:-}" in
  plan)
    [[ $# -eq 1 ]] || { echo "usage: $0 plan" >&2; exit 2; }
    [[ "${GITHUB_RUN_ID:-}" =~ ^[1-9][0-9]{5,10}$ ]] ||
      { echo "[search] GITHUB_RUN_ID is no id of a run: ${GITHUB_RUN_ID:-}" >&2; exit 2; }
    # The last release that a person can have. A tag alone is none: when its
    # run was red, nobody got it, and a fault that it brought is still new.
    published="$("${VAPOR_SCOPE_GH:-gh}" api "repos/$GITHUB_REPOSITORY/releases?per_page=100" \
      --jq '.[] | select(.draft == false) | .tag_name')" ||
      { echo "[search] GitHub did not list the releases" >&2; exit 1; }
    published="${published//$'\r'/}"
    # HEAD^, because the commit of a release has its own tag when the tag
    # starts the workflow.
    last=""
    for tag in $(git tag --merged HEAD^ --sort=-creatordate --list 'v*'); do
      if grep -qxF "$tag" <<<"$published"; then
        last="$tag"
        break
      fi
    done
    [[ -n "$last" ]] || { echo "[search] no published release before this commit" >&2; exit 1; }
    echo "last=$last"
    echo "seed=$((GITHUB_RUN_ID * SEEDS_OF_A_RUN + (${GITHUB_RUN_ATTEMPT:-1} - 1) % 3 * SEEDS_OF_A_TRY))"
    echo "minutes=$MINUTES"
    echo "machines=[$(seq -s, 0 $((MACHINES - 1)))]"
    echo "orders=$AGAIN_ORDERS"
    exit
    ;;
  words) [[ $# -eq 3 && -d "$2" ]] || { echo "usage: $0 words <found> <list>" >&2; exit 2; } ;;
  verdict) [[ ($# -eq 2 || $# -eq 3) && -d "$2" ]] || { echo "usage: $0 verdict <found> [<file>]" >&2; exit 2; } ;;
  *) echo "usage: $0 plan | words <found> <list> | verdict <found> [<file>]" >&2; exit 2 ;;
esac

[[ -z "${VAPOR_SEARCH_PROGRAMS:-}" ]] || AGAIN_MACHINES=$((VAPOR_SEARCH_LIST_MACHINES / 2))
version="$(cat "$(dirname "${BASH_SOURCE[0]}")/../VERSION")"
VAPOR_SEARCH_VERSION="$version" \
  VAPOR_SEARCH_MACHINES="$MACHINES" VAPOR_SEARCH_AGAIN="$AGAIN_MACHINES" VAPOR_SEARCH_ORDERS="$AGAIN_ORDERS" \
  python3 -I - "$@" <<'PY'
import collections
import math
import os
import pathlib
import re
import sys

command, found = sys.argv[1], pathlib.Path(sys.argv[2])
out = pathlib.Path(sys.argv[3]) if len(sys.argv) > 3 else None

# Of 5.7 million programs in nine counts, 463 were red. A test that learns to
# tell an act of a person from a loss makes this smaller: count again then.
RED_IN_100_000 = 8.1
# Fewer programs than this see too little. A slow runner alone stays above it.
FEWEST_PROGRAMS = 200_000
# The chance that a program with the same faults on both sides looks new. With
# about 30 programs, one search of 70 stops a release for nothing.
BY_CHANCE = 0.0005
# A program that is red more often here than this chance says is one to read. All
# programs together are one more case: each can be red a little more often.
TO_READ = 0.01
TOGETHER = 0.001
# For this version alone a NEW loss does not make the job red. Somebody reads it before the
# tag, and that stands in for a green search (owner, 2026-12-31).
READ_IN_PLACE_OF_GREEN = "1.0.0-alpha.3"
# These never come from a program that is only hard to judge.
NEVER = {"PANIC", "NO END", "UNKNOWN"}
# A move took the object of an equal file. It is known, and no text is lost.
KNOWN = {"SWAPPED", "TRASHED"}

# The last number is how many runs were red.
SEARCHED = re.compile(r"^## (\d+) seeds from .*, (\d+) red$", re.M)
AGAIN = re.compile(r"^## (\d+) runs of (\d+) programs, .*, (\d+) red$", re.M)
ROW = re.compile(r"^\| `(\S+)` \| (\d+) \| ([A-Z][A-Z ]*[A-Z])\b(.*?) \|$", re.M)


def program(words):
    """The words with no order: the second one is the order of the requests."""
    parts = words.split(":")
    return ":".join(parts[:1] + parts[2:])


def next_order(words):
    """The words with the order that the test takes next. The one that the search found is
    red here for certain, so with it in the list this side would begin with a red run."""
    first, order, *rest = words.split(":")
    return ":".join([first, str(int(order) + 7_919), *rest])


def read(name, head, machines):
    """The numbers of each machine that ended, and the rows of all of them. Each red run
    has a row, so a table with fewer red runs than its first line says is cut."""
    heads, rows = {}, []
    for machine in range(machines):
        summary = found / f"{name}-{machine}" / "summary.md"
        text = summary.read_text(encoding="utf-8") if summary.is_file() else ""
        its_rows = [(m[1], int(m[2]), m[3], m[4]) for m in ROW.finditer(text)]
        if first := head.search(text):
            *numbers, red_runs = (int(number) for number in first.groups())
            if sum(times for _, times, kind, _ in its_rows if kind not in KNOWN) >= red_runs:
                heads[machine] = numbers
        rows += its_rows
    return heads, rows


def missing(heads, machines):
    return ", ".join(str(machine) for machine in range(machines) if machine not in heads)


def ways(of, some):
    return math.lgamma(of + 1) - math.lgamma(some + 1) - math.lgamma(of - some + 1)


def new_by_chance(here, of_here, last, of_last):
    """How often `here` or more of all the red runs fall on this side by chance."""
    red = here + last
    return math.fsum(
        math.exp(ways(of_here, k) + ways(of_last, red - k) - ways(of_here + of_last, red))
        for k in range(here, min(red, of_here) + 1)
        if red - k <= of_last
    )


def together(programs):
    """How many red runs all programs would have here with the rate of both sides, and how
    often so many more fall on this side by chance. Each program is compared with itself
    only: one that ran less often on one side does not move the sum."""
    more = spread = 0.0
    for here, of_here, last, of_last in programs:
        red, of = here + last, of_here + of_last
        more += here - red * of_here / of
        spread += red * (of - red) * of_here * of_last / (of * of * (of - 1))
    usual = sum(here for here, *_ in programs) - more
    return usual, 0.5 * math.erfc((more - 0.5) / math.sqrt(2 * spread)) if spread else 1.0


machines, most_again, orders = (int(os.environ[f"VAPOR_SEARCH_{name}"]) for name in ("MACHINES", "AGAIN", "ORDERS"))
searched, rows = read("search", SEARCHED, machines)
ran = sum(programs for (programs,) in searched.values())
listed = os.environ.get("VAPOR_SEARCH_PROGRAMS", "").split()
red = {program(words): (words, {}) for words in listed}
# A comparison by hand is no gate, so it needs no exception.
is_read = os.environ["VAPOR_SEARCH_VERSION"] == READ_IN_PLACE_OF_GREEN and not listed
for words, _, kind, rest in rows:
    if kind not in KNOWN:
        red.setdefault(program(words), (words, {}))[1].setdefault(kind, rest)

# A machine with no program of the list has nothing to run.
again = max(1, min(most_again, len(red)))
if command == "words" and listed and len(red) > 8 * again:
    # 2 000 orders of one program take three minutes in the middle, and up to six.
    sys.exit(f"[search] {len(red)} programs are too many: {2 * again} machines take {8 * again}, and 18 take 72")
if command == "words":
    lines = ["# The red programs of the search of this release."]
    out.write_text("\n".join(lines + [next_order(words) for words, _ in red.values()]) + "\n", encoding="utf-8")
    print(f"[search] {len(red)} red programs of {ran}", file=sys.stderr)
    print(f"machines=[{','.join(map(str, range(again)))}]")
    sys.exit()

faults = []
if len(searched) != machines:
    faults.append(f"these machines did not end their search: {missing(searched, machines)}")
if ran < FEWEST_PROGRAMS:
    faults.append(f"only {ran} programs ran, and {FEWEST_PROGRAMS} are the fewest")
usual = ran * RED_IN_100_000 / 100_000
low, high = usual - 4 * math.sqrt(usual), usual + 4 * math.sqrt(usual)
if not red:
    faults.append(f"no program was red, and about {usual:.0f} are usual: the test sees nothing")
elif len(red) < low:
    faults.append(
        f"only {len(red)} programs were red, and about {usual:.0f} are usual: the test sees less than it did"
    )
if len(red) > high:
    faults.append(f"{len(red)} programs were red, and about {usual:.0f} are usual")

# A list comes from no search that could see too little.
if listed:
    faults = []

# How often each red program was red again, and in how many orders it ran.
counts = {}
for side in ("here", "last"):
    heads, side_rows = read(f"search-{side}", AGAIN, again)
    if red and len(heads) != again:
        faults.append(f"these machines did not end the red programs again ({side}): {missing(heads, again)}")
    of_each = {}
    for machine, (times, programs) in heads.items():
        # Each machine takes every so many lines of the list.
        its_own = list(red)[machine::again]
        if programs != len(its_own) or times < 0.9 * orders * len(its_own):
            faults.append(
                f"machine {machine} ran {programs} programs {times} times, and not {len(its_own)} programs "
                f"{orders * len(its_own)} times ({side})"
            )
        # One order of each after the other, until the time is over.
        for place, name in enumerate(its_own):
            of_each[name] = times // max(programs, 1) + (place < times % max(programs, 1))
    count = collections.Counter()
    for words, times, kind, _ in side_rows:
        count[program(words), kind] += times
    counts[side] = count, of_each

table, old, to_stand_in = [], [], []
for name, (words, kinds) in red.items():
    (here, orders_here), (last, orders_last) = counts["here"], counts["last"]
    of_here, of_last = orders_here.get(name, 0), orders_last.get(name, 0)
    again_red = [*here, *last] if listed else here
    seen = set(kinds) | {k for p, k in again_red if p == name and k not in KNOWN}
    for kind in sorted(seen or {"not red again"}):
        on_this, on_last = here[name, kind], last[name, kind]
        # At the end of the time one thread can stop before the thread after it, and
        # another program than the one that is counted so has the last run.
        runs_here, runs_last = max(of_here, on_this), max(of_last, on_last)
        ran_again = of_here and of_last
        chance = new_by_chance(on_this, runs_here, on_last, runs_last) if ran_again else 1.0
        if kind in NEVER and (on_this or kind in kinds):
            verdict = "FAULT"
        elif not ran_again:
            # The machine that had to run it did not end, and that is a reason for red.
            verdict = "not judged"
        elif chance < BY_CHANCE:
            verdict = "NEW"
        elif on_last and chance >= TO_READ:
            verdict = "in the last release too"
        else:
            verdict = "read it"
        if verdict == "in the last release too":
            old.append((on_this, runs_here, on_last, runs_last))
        if verdict in ("FAULT", "NEW"):
            reasons = to_stand_in if is_read and verdict == "NEW" and kind == "LOST" else faults
            reasons.append(f"{kind} in `{words}`: {on_this} of {runs_here} here, {on_last} of {runs_last} on the last release")
        table.append((("FAULT", "NEW", "read it", "not judged", "in the last release too").index(verdict),
                      f"| {verdict} | {kind}{kinds.get(kind, '')} | {on_this} of {runs_here} | {on_last} of {runs_last} | `{words}` |"))

of_it = f"{len(red)} programs of a list" if listed else f"{ran} programs, {len(red)} of them red (about {usual:.0f} are usual)"
lines = ["## The random search", ""]
if is_read:
    lines += [
        f"**For {READ_IN_PLACE_OF_GREEN} alone, a NEW loss does not make this job red. Somebody reads it before the "
        "tag (owner, 2026-12-31).**",
        "",
    ]
lines += [f"{of_it}."]
if to_stand_in:
    lines += ["", "**To read before the tag:**", *[f"- {reason}" for reason in to_stand_in]]
to_read = []
if of_it := sum(place == 2 for place, _ in table):
    to_read.append(f'{of_it} of these programs: "read it"')
usual_here, chance = together(old)
if chance < TOGETHER:
    to_read.append(
        f'the programs "in the last release too": together {sum(here for here, *_ in old)} red runs here, '
        f"and {usual_here:.0f} are usual"
    )
to_read = f"Before the publish, somebody reads {' and '.join(to_read)}." if to_read else ""
if faults:
    lines += ["", "**Red:**", *[f"- {fault}" for fault in faults], *([f"- {to_read}"] if to_read else [])]
elif to_stand_in:
    lines += ["", f"**This is no green search: {len(to_stand_in)} NEW to read before the tag.** {to_read}".rstrip()]
elif to_read:
    lines += ["", f"**No proof of a new fault. {to_read}**"]
else:
    lines += ["", "**No new fault.**"]
if table:
    lines += ["", "| Verdict | What is wrong | Red here | Red on the last release | The words of the run |", "|---|---|---|---|---|"]
    lines += [row for _, row in sorted(table)]
print("\n".join(lines))
if out:
    out.write_text("\n".join(lines) + "\n", encoding="utf-8")
sys.exit(1 if faults else 0)
PY
