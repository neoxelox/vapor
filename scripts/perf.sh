#!/usr/bin/env bash
# Tier 2 performance gate (a release gate, and on demand). Three parts,
# all against the release profile:
#
#   1. the property tests at a case count that Tier 1 has no time for,
#      the whole table of what both sides did at one folder, and minutes
#      of random work of real tools against a Google Drive in memory;
#   2. one bounded soak cell, with the SLO checks asserted on its report;
#   3. the latency suite: what a user waits for (one change at a time in
#      both directions, bursts, large files, catch-ups, a restart, the
#      10 000-file fixture), each figure against the budget that runs on
#      the same class of host measured.
#
# Usage:
#   ./scripts/perf.sh                     the gate; the latency figures are
#                                         printed and gate nothing
#   ./scripts/perf.sh --budgets <class>   gate the latency figures with the
#                                         budgets of a class of host; a host
#                                         of another class gives no verdict
#                                         (exit 4) before anything runs
#   ./scripts/perf.sh --rounds 3          measure budgets: the soak cell and
#                                         the latency suite three times, no
#                                         latency figure gated
#   ./scripts/perf.sh --supervisor        add the case that installs a real
#                                         service and kills its daemon; a
#                                         GitHub-hosted runner only, refused
#                                         anywhere else before anything runs
#   ./scripts/perf.sh --only <groups>     only these groups of the latency
#                                         suite, for a second look at a case
#                                         (changes, bulk, ten-thousand,
#                                         remote-apply, adapter); parts 1
#                                         and 2 do not run
#   ./scripts/perf.sh --provider gdrive   the one-change cases with the cloud
#                                         folder in the Google Drive test
#                                         account, alone; parts 1 and 2 do
#                                         not run. It reads the OAuth client
#                                         and the sign-in of the account from
#                                         the environment or from .env, and
#                                         never runs in CI
#   ./scripts/perf.sh --replay "<words>"  run the words of a red run of the
#                                         random work on Google Drive again,
#                                         100 times in other orders, and
#                                         nothing else; exit 1 when one of
#                                         them is red (docs/development/
#                                         runbook.md, how to read a red run)
#   ./scripts/perf.sh --search            only the random work on Google Drive,
#                                         for VAPOR_PERF_DRIVE_MODEL_SECONDS.
#                                         Each red run gets a file of its own
#                                         under .vapor/search/, next to a
#                                         summary; exit 1 when one is red. The
#                                         VAPOR_DRIVE_MODEL_* variables say what
#                                         runs (docs/architecture/
#                                         testing-strategy.md). With
#                                         VAPOR_DRIVE_MODEL_LIST it runs the
#                                         programs of a file in place of seeds.
#   ./scripts/perf.sh --no-skip           a host that cannot run the soak
#                                         cell or the latency suite fails
#                                         the gate (exit 3) in place of a
#                                         skip; the release gate passes it
#
# The budgets and the runs they came from are in
# tools/soak/src/perf/budgets.json. The fuzz leg of the gate is a job of
# its own in perf.yml (scripts/fuzz.sh), so its load moves no figure.
# Document: docs/performance/acceptance-budgets-and-benchmark-harness.md
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The tool scopes each daemon to a sandbox of its own; a runtime
# environment of the invoking shell must never reach it.
export VAPOR_ENV="dev"

DURATION="${VAPOR_PERF_SOAK_DURATION:-12m}"
SEED="${VAPOR_PERF_SOAK_SEED:-11}"

# A bad invocation exits 2, never 1: exit 1 says that a part was red.
needs_value() {
  if [[ $# -lt 2 || -z "$2" ]]; then
    echo "[perf] $1 needs a value" >&2
    exit 2
  fi
}

# The loop below uses the arguments up, and the job gets them again.
arguments=("$@")
budgets=""
rounds="1"
only=""
supervisor=0
provider="filesystem"
no_skip=0
replay=""
search=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --budgets) needs_value "$@"; budgets="$2"; shift 2 ;;
    --rounds) needs_value "$@"; rounds="$2"; shift 2 ;;
    --only) needs_value "$@"; only="$2"; shift 2 ;;
    --supervisor) supervisor=1; shift ;;
    --provider) needs_value "$@"; provider="$2"; shift 2 ;;
    --no-skip) no_skip=1; shift ;;
    --replay) needs_value "$@"; replay="$2"; shift 2 ;;
    --search) search=1; shift ;;
    *) echo "[perf] unknown argument: $1" >&2; exit 2 ;;
  esac
done

case "$provider" in
  filesystem) ;;
  gdrive)
    if [[ -n "$only" || "$supervisor" -eq 1 ]]; then
      echo "[perf] --provider gdrive runs the Google Drive cases alone: it takes no --only and no --supervisor" >&2
      exit 2
    fi
    ;;
  *) echo "[perf] --provider takes filesystem or gdrive, and got: $provider" >&2; exit 2 ;;
esac

# The supervisor case registers jobs with the service manager of the
# host. Only a GitHub-hosted runner, which is thrown away after the job,
# may do that; a self-hosted runner sets GITHUB_ACTIONS too. The check
# comes before anything is built or run.
if [[ "$supervisor" -eq 1 && ( "${GITHUB_ACTIONS:-}" != "true" || "${RUNNER_ENVIRONMENT:-}" != "github-hosted" ) ]]; then
  echo "[perf] --supervisor installs a real service, which only a GitHub-hosted runner may do (GITHUB_ACTIONS=true and RUNNER_ENVIRONMENT=github-hosted); it never runs on a contributor's machine or a self-hosted runner" >&2
  exit 2
fi

if [[ ! "$rounds" =~ ^[1-9][0-9]*$ ]]; then
  echo "[perf] --rounds needs a number from 1 up, and got: $rounds" >&2
  exit 2
fi

REAL_TOOLS_SECONDS="${VAPOR_PERF_DRIVE_MODEL_SECONDS:-240}"
if [[ ! "$REAL_TOOLS_SECONDS" =~ ^[1-9][0-9]*$ ]]; then
  echo "[perf] VAPOR_PERF_DRIVE_MODEL_SECONDS needs a number of seconds from 1 up, with no unit, and got: $REAL_TOOLS_SECONDS" >&2
  exit 2
fi

# shellcheck source=scripts/heavy.sh
source "$ROOT_DIR/scripts/heavy.sh"
vapor_heavy_script "guest build" "${BASH_SOURCE[0]}" ${arguments[@]+"${arguments[@]}"}

if [[ -n "$replay" ]]; then
  VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}" VAPOR_DRIVE_MODEL_REPLAY="$replay" \
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" \
    -p vapor-daemon --lib --release a_report_runs_again -- --nocapture
  exit
fi

if [[ "$search" -eq 1 ]]; then
  found="$ROOT_DIR/.vapor/search"
  rm -rf "$found"
  mkdir -p "$found"
  runs=the_work_of_real_tools_loses_no_file_on_google_drive
  from="from the seed ${VAPOR_DRIVE_MODEL_SEED:-1}"
  if [[ -n "${VAPOR_DRIVE_MODEL_LIST:-}" ]]; then
    runs=each_run_that_was_red_runs_again
    from="the programs of $VAPOR_DRIVE_MODEL_LIST"
  fi
  echo "[perf] a search for lost files: $REAL_TOOLS_SECONDS seconds, $from"
  status=0
  VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}" VAPOR_DRIVE_MODEL_SECONDS="$REAL_TOOLS_SECONDS" \
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-daemon --lib --release \
    "$runs" -- --nocapture >"$found/search.log" 2>&1 || status=$?
  python3 - "$found" "$status" <<'PY'
import pathlib
import re
import sys

found, status = pathlib.Path(sys.argv[1]), int(sys.argv[2])
log = (found / "search.log").read_text(encoding="utf-8", errors="replace")
# A conflict copy has the name of the machine in its own, and each path the
# folder of the test.
log = re.sub(r"~conflict-(?!replaced-)[^\s\"~]*?-(\d{12,})", r"~conflict-device-\1", log)
log = re.sub(r"/(?:private/)?(?:var|tmp)/\S*?/watch(?=[/\"])", "~", log)
ran = re.findall(r"^\d+ (?:seeds from|runs of) .*", log, re.M)
# The test prints each red run two times: when it is red, and at the end.
found_runs = re.findall(r"^(RED|KNOWN) (\S+)\n(.*?)^END \2$", log, re.M | re.S)
red = {words: trace for head, words, trace in found_runs if head == "RED"}
known = {words: trace for head, words, trace in found_runs if head == "KNOWN"}
lines = ["## " + (ran[-1] if ran else "The search did not end"), ""]
lines += [*re.findall(r"^\d+ runs moved a folder .*", log, re.M), ""]
lines += [*re.findall(r"^\d+ of \d+ programs save a file .*", log, re.M), ""]
if red or known:
    lines += ["| The words of the run | Runs | What is wrong |", "|---|---|---|"]
# One row for each program, each kind of fault, and each text. The order of the requests is the
# second word, and it is no part of the program.
rows = {}
for words, trace in [*red.items(), *known.items()]:
    # The first runs of a program with one fault tell all, and the others only the fault.
    if "runs of this program with this fault tell all)" not in trace:
        head = "RED" if words in red else "KNOWN"
        name = f"{head.lower()}-" + "-".join(words.split(":")[:2]) + ".txt"
        (found / name).write_text(f"{head} {words}\n{trace}END {words}\n", encoding="utf-8")
    wrong = [
        line.strip()
        for line in trace.split("\n")
        if re.match(r"  (BACKUP|LOST|TRASHED|SWAPPED|DIFFERENT|RESTLESS|NO END|FAILED|PANIC|UNKNOWN)", line)
    ]
    parts = words.split(":")
    for line in dict.fromkeys(wrong):
        kind = (*parts[:1], *parts[2:], re.match(r'[A-Z ]+(?:"[^"]*")?', line)[0])
        row = rows.setdefault(kind, [words, set(), line[:200]])
        row[1].add(words)
lines += [f"| `{words}` | {len(of_it)} | {line} |" for words, of_it, line in rows.values()]
if known:
    lines += ["", f"{len(known)} runs have only the known fault of two equal files, and are not red."]
if not ran:
    lines += ["", "```", *log.split("\n")[-60:], "```"]
(found / "summary.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
(found / "shape.txt").write_text("\n".join(re.findall(r"^SHAPE .*", log, re.M)) + "\n", encoding="utf-8")
(found / "traded.txt").write_text("\n".join(re.findall(r"^TRADED \S+", log, re.M)) + "\n", encoding="utf-8")
(found / "search.log").unlink()
print("\n".join(lines))
sys.exit(1 if status or red or not ran else 0)
PY
  exit
fi

# The tool is built for release: one of its cases times the provider
# inside the tool's own process. It is built first, so that a gate on a
# host of another class stops before it measures anything.
cargo build --quiet --release --manifest-path "$ROOT_DIR/Cargo.toml" -p vapor-soak
PERF_BIN="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/release/vapor-soak"
if [[ "$(uname -s 2>/dev/null || echo unknown)" == MINGW* || "$(uname -s 2>/dev/null || echo unknown)" == MSYS* ]]; then
  PERF_BIN="$PERF_BIN.exe"
fi

# Budgets belong to a class of host. A runner of the same name can come
# with more CPUs and a faster disk; a gate there gives no verdict (exit
# 4), and says so before the property tests and the soak cell run.
if [[ -n "$budgets" && "$rounds" -eq 1 ]]; then
  "$PERF_BIN" --repo-root "$ROOT_DIR" perf-host "$budgets" || exit $?
fi

report="$ROOT_DIR/.vapor/e2e/soak-last-report.json"
# Reports and logs of an earlier run must never stand in for this one,
# also when this run stops before it writes its own.
rm -rf "$ROOT_DIR/.vapor/e2e/perf-last-report.json" "$ROOT_DIR/.vapor/e2e/perf-last-logs"
rm -f "$ROOT_DIR"/.vapor/e2e/perf-soak-round-*.json
slo_status=0
# The report of the soak cell of each round, for the latency suite.
soak_reports=()

if [[ -z "$only" && "$provider" == "filesystem" ]]; then
  # Tier 1 runs each property 256 times. A counterexample that shows one
  # time in thousands needs thousands of cases.
  PROPERTY_CASES="${VAPOR_PERF_PROPERTY_CASES:-4000}"
  echo "[perf] property tests: $PROPERTY_CASES cases for each property"
  # The tests get the runtime directory of every repository script.
  VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}" PROPTEST_CASES="$PROPERTY_CASES" \
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" \
    -p vapor-daemon --test properties --release

  # Each case of this property runs a daemon, so it gets a quarter of them.
  RULE_ORDERS="a_file_that_leaves_this_device_under_a_rule_stays_in_the_cloud"
  RULE_ORDER_CASES="$(((PROPERTY_CASES + 3) / 4))"
  echo "[perf] random orders around an ignore rule: $RULE_ORDER_CASES cases"
  # A filter that names no test passes with nothing run.
  if ! grep -q "fn $RULE_ORDERS(" "$ROOT_DIR/core/daemon/src/runtime_rule_order_tests.rs"; then
    echo "[perf] no test has the name $RULE_ORDERS any more" >&2
    exit 1
  fi
  VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}" PROPTEST_CASES="$RULE_ORDER_CASES" \
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" \
    -p vapor-daemon --lib --release "$RULE_ORDERS"

  # Tier 1 runs one case of each kind of these tables.
  FOLDER_TABLE="the_whole_table"
  echo "[perf] the whole tables of what happens at one folder"
  for table_file in same_folder folder_into_itself cloud_rename file_moved_over drive_model change_time put_back; do
    if ! grep -q "fn $FOLDER_TABLE" "$ROOT_DIR/core/daemon/src/runtime_${table_file}_tests.rs"; then
      echo "[perf] no test of $table_file has the name $FOLDER_TABLE any more" >&2
      exit 1
    fi
  done
  VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}" \
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" \
    -p vapor-daemon --lib --release "$FOLDER_TABLE" -- --ignored

  # Whether the stories of a person ask for the right end: each one is told
  # against one folder, which is a sync with no delay and no fault.
  STORIES="a_perfect_sync_leaves_nothing_wrong_in_any_story"
  echo "[perf] the stories of a person against a perfect sync"
  if ! grep -q "fn $STORIES(" "$ROOT_DIR/tools/soak/src/person.rs"; then
    echo "[perf] no test has the name $STORIES any more" >&2
    exit 1
  fi
  VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}" \
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" \
    -p vapor-soak --lib --release "$STORIES" -- --ignored

  # Tier 1 runs a few seeds of it. A red run prints everything that happened in
  # it, because the same seed can be green the next time.
  REAL_TOOLS="the_work_of_real_tools_loses_no_file_on_google_drive"
  echo "[perf] the work of real tools against a Google Drive in memory: $REAL_TOOLS_SECONDS seconds"
  if ! grep -q "fn $REAL_TOOLS(" "$ROOT_DIR/core/daemon/src/runtime_drive_model_tests.rs"; then
    echo "[perf] no test has the name $REAL_TOOLS any more" >&2
    exit 1
  fi
  VAPOR_DIR="${VAPOR_DIR:-$ROOT_DIR/.vapor}" \
    VAPOR_DRIVE_MODEL_STRICT=1 VAPOR_DRIVE_MODEL_AWAY=4 VAPOR_DRIVE_MODEL_PARTS=4 \
    VAPOR_DRIVE_MODEL_AGAIN=4 \
    VAPOR_DRIVE_MODEL_SECONDS="$REAL_TOOLS_SECONDS" VAPOR_DRIVE_MODEL_SEED="$RANDOM" \
    VAPOR_DRIVE_MODEL_THREADS=4 \
    cargo test --manifest-path "$ROOT_DIR/Cargo.toml" \
    -p vapor-daemon --lib --release "$REAL_TOOLS" -- --nocapture

  for ((round = 1; round <= rounds; round++)); do
    echo "[perf] soak cell $round of $rounds: two-way, steady load, crash faults, release profile, $DURATION, seed $SEED"
    # A stale report from an earlier run must never stand in for this one.
    rm -f "$report"
    # The daemon under test lives in the driver's own sandbox, so this
    # script sets no runtime directory. A host that cannot run the cell (the
    # driver's exit 3, turned into a clean exit by the wrapper) leaves no
    # report behind; the gate then reports the skip and exits clean, so a
    # platform whose daemon has not shipped yet does not block a release.
    # With --no-skip the wrapper keeps exit 3, and this script stops.
    soak_skip=()
    if [[ "$no_skip" -eq 1 ]]; then
      soak_skip=(--no-skip)
    fi
    "$ROOT_DIR/scripts/soak.sh" --duration "$DURATION" --seed "$SEED" --release \
      --mode two-way --load steady --faults crash --throttle walk \
      ${soak_skip[@]+"${soak_skip[@]}"}

    if [[ ! -f "$report" ]]; then
      echo "[perf] skipped: this host cannot run the soak cell, so there is no report to check"
      exit 0
    fi

    python3 - "$report" <<'PY' || slo_status=$?
import json
import sys

report = json.load(open(sys.argv[1], encoding="utf-8"))
slo = report["slo"]
health = report["status"]["health"]
quiet = report["quiet_health"]
failures = []
if report["violations"]:
    failures.append(f"{len(report['violations'])} oracle violation(s)")
if not slo["every_phase_converged"]:
    failures.append("a phase did not converge (SLO-5 replay)")
if not slo["crashes_recovered_without_loss"]:
    failures.append("a crash was followed by loss (SLO-5)")
if not slo["rss_p95_within_budget"]:
    failures.append(
        f"RSS p95 {health['rss_p95_bytes'] // (1024 * 1024)} MiB over the {slo['rss_budget_bytes'] // (1024 * 1024)} MiB budget (SLO-3)"
    )
if not slo["cpu_avg_within_budget"]:
    failures.append(
        f"CPU average {health['cpu_avg_percent']:.1f}% over the {slo['cpu_budget_percent']:.0f}% budget (SLO-2)"
    )
print(
    f"[perf] phases={len(report['phases'])} ops={report['status']['ops_done']} "
    f"faults={len(report['faults'])} rss_p95={health['rss_p95_bytes'] // (1024 * 1024)}MiB "
    f"cpu_avg={health['cpu_avg_percent']:.1f}% cpu_p95={health['cpu_p95_percent']:.1f}% "
    f"quiet_cpu_avg={quiet['cpu_avg_percent']:.2f}% quiet_samples={quiet['samples']} "
    f"threads_max={health['threads_max']}"
)
if failures:
    for failure in failures:
        print(f"[perf] FAIL {failure}")
    sys.exit(1)
print("[perf] the SLO checks of the soak cell passed")
PY

    kept="$ROOT_DIR/.vapor/e2e/perf-soak-round-$round.json"
    cp "$report" "$kept"
    soak_reports+=(--soak-report "$kept")
  done
fi

# The latency suite.
perf_args=(--release --rounds "$rounds")
if [[ -n "$budgets" ]]; then
  perf_args+=(--budgets "$budgets")
fi
if [[ "$supervisor" -eq 1 ]]; then
  perf_args+=(--supervisor)
fi
if [[ "$provider" == "gdrive" ]]; then
  perf_args+=(--provider gdrive)
  echo "[perf] the Google Drive cases of the latency suite: not the gate"
elif [[ -n "$only" ]]; then
  perf_args+=(--only "$only")
  echo "[perf] a part of the latency suite ($only): not the gate"
else
  perf_args+=(${soak_reports[@]+"${soak_reports[@]}"})
fi

# The tool gives each daemon a runtime directory of its own; the one of
# the invoking shell must never reach it.
unset VAPOR_DIR
if [[ "$provider" == "gdrive" ]]; then
  # As in ./scripts/soak.sh: the OAuth client reaches the tool and the
  # daemon in their environment, and the tool reads the sign-in of the
  # test account from .env itself. The tool is a client of Google Drive,
  # and the provider crate logs under the runtime directory of its
  # process: a directory of the harness, never the one of a real install.
  # shellcheck source=scripts/dotenv.sh
  source "$ROOT_DIR/scripts/dotenv.sh"
  vapor_load_build_env "$ROOT_DIR"
  export VAPOR_DIR="$ROOT_DIR/.vapor/e2e/harness"
fi
perf_status=0
"$PERF_BIN" --repo-root "$ROOT_DIR" perf "${perf_args[@]}" || perf_status=$?
# Exit 3 names a need of the host that the suite cannot do without (no
# native watcher, no Unix signals): a skip, the way the soak cell skips,
# and with --no-skip a failure.
if [[ "$perf_status" -eq 3 && "$no_skip" -eq 1 ]]; then
  echo "[perf] FAIL: this host cannot run the latency suite (reasons above), and --no-skip makes that a failure" >&2
elif [[ "$perf_status" -eq 3 ]]; then
  echo "[perf] skipped: this host cannot run the latency suite (reasons above)"
  perf_status=0
fi

if [[ "$slo_status" -ne 0 ]]; then
  exit "$slo_status"
fi
exit "$perf_status"
