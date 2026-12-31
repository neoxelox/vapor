#!/usr/bin/env bash
# `soak.sh --cells` and the plan of soak.yml, against a stand-in for the
# driver: which cells run, with which seeds, and what makes the run red.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

fixture="$(mktemp -d)"
trap 'rm -rf "$fixture"' EXIT

mkdir -p "$fixture/scripts" "$fixture/target/debug"
cp "$ROOT_DIR/scripts/soak.sh" "$fixture/scripts/soak.sh"
# The lock has its own test, and this one compiles nothing.
cat >"$fixture/scripts/heavy.sh" <<'STAND_IN'
# shellcheck shell=bash
vapor_heavy_script() { :; }
vapor_heavy() { echo "built: $*" >>"$(dirname "${BASH_SOURCE[0]}")/built"; }
STAND_IN
# Seed 13 is red, no host can run seed 14, seed 15 cannot start, seed 16 dies
# by a signal, and seed 17 is red after a line with no end.
cat >"$fixture/target/debug/vapor-soak" <<'DRIVER'
#!/usr/bin/env bash
shift 2
echo "ran: $*"
case " $* " in
  *" --seed 13 "*) exit 1 ;;
  *" --seed 14 "*) exit 3 ;;
  *" --seed 15 "*) exit 2 ;;
  *" --seed 16 "*) kill -KILL $$ ;;
  *" --seed 17 "*) printf 'the last word'; exit 1 ;;
esac
DRIVER
chmod +x "$fixture/target/debug/vapor-soak"
unset CARGO_TARGET_DIR

status=0
said=""
soak() {
  status=0
  said="$(bash "$fixture/scripts/soak.sh" "$@" 2>&1)" || status=$?
}

# Each copy has the arguments of its cell, a seed of its own, and what the
# caller asked for. No cell name and no first seed reaches the driver.
soak --cells two-way-coding-crash:2,person --seed 7 --duration 15m --release
[[ "$status" -eq 0 ]] || fail "three green cells ended with $status: $said"
for line in \
  "[two-way-coding-crash 7] ran: run --duration 15m --release --skip-build --side-by-side 3 --mode two-way --load coding --faults crash --least-cycles 1 --seed 7" \
  "[two-way-coding-crash 8] ran: run --duration 15m --release --skip-build --side-by-side 3 --mode two-way --load coding --faults crash --least-cycles 1 --seed 8" \
  "[person 9] ran: run --duration 15m --release --skip-build --side-by-side 3 --load person --people 4 --least-cycles 3 --seed 9" \
  "[soak] two-way-coding-crash 7: passed" "[soak] two-way-coding-crash 8: passed" "[soak] person 9: passed"; do
  grep -qxF "$line" <<<"$said" || fail "no line '$line' in: $said"
done
[[ "$(wc -l <<<"$said")" -eq 6 ]] || fail "more than three cells ran: $said"
# One build for all cells, before the first one, in the profile that they run.
[[ "$(tail -1 "$fixture/scripts/built")" == *" --release --manifest-path "*" -p vapor-cli -p vapor-daemon" &&
  "$(wc -l <"$fixture/scripts/built")" -eq 2 ]] || fail "the builds: $(cat "$fixture/scripts/built")"

# What each cell of the gate gives the driver. A cell with less is a weaker
# gate, so a change of one changes this list in the same commit.
while IFS='|' read -r name arguments; do
  soak --cells "$name" --seed 1
  grep -qxF "[$name 1] ran: run --skip-build --side-by-side 1 $arguments --seed 1" <<<"$said" || fail "the cell $name: $said"
done <<'CELLS'
two-way-mixed-all-faults|--mode two-way --load mixed --faults all --throttle walk --cloud-image-mb 512 --least-cycles 1
two-way-mixed-no-disk-full|--mode two-way --load mixed --throttle walk --faults crash,crash-mid-transfer,freeze,pause-resume,config-reload,cloud-root-vanish,cloud-root-permissions,throttle-walk --least-cycles 1
two-way-coding-crash|--mode two-way --load coding --faults crash --least-cycles 1
two-way-large-crash|--mode two-way --load large --faults crash-mid-transfer,freeze --least-cycles 1
pull-only-bulk|--mode pull-only --load bulk --faults pause-resume,config-reload --least-cycles 1
push-only-mixed|--mode push-only --load mixed --faults crash,cloud-root-vanish --least-cycles 1
person|--load person --people 4 --least-cycles 3
CELLS

# One red cell makes the run red, and so does one that did not run. The
# others still end.
soak --cells person:3 --seed 12
[[ "$status" -eq 1 ]] || fail "a red cell ended with $status: $said"
grep -qxF "[soak] person 12: passed" <<<"$said" || fail "the green cell has no line: $said"
grep -qxF "[soak] person 13: FAILED" <<<"$said" || fail "the red cell has no line: $said"
grep -qxF "[soak] person 14: FAILED: this host cannot run it" <<<"$said" ||
  fail "the cell that did not run has no line: $said"
for seed in 14 15 16 17; do
  soak --cells person --seed "$seed"
  [[ "$status" -eq 1 && "$said" == *"[soak] person $seed: FAILED"* ]] || fail "seed $seed ended with $status: $said"
done
grep -qxF "[person 17] the last word" <<<"$said" || fail "the end of the output is cut: $said"

# A list that names no cell, or a seed that is none, runs nothing. Two disk
# images at a time are refused too.
for wrong in "two-way-coding" "person:0" "person:x" "," "*" "person,,person" "person --seed x" "person --seed" "--seed 1" \
  "person --provider gdrive" "two-way-mixed-all-faults:2" "two-way-mixed-all-faults,two-way-mixed-all-faults"; do
  read -r -a words <<<"$wrong"
  soak --cells "${words[@]}"
  [[ "$status" -eq 2 && "$said" != *ran:* ]] || fail "--cells $wrong ended with $status: $said"
done
soak --cells=person --seed=9
[[ "$status" -eq 0 && "$said" == *"[soak] person 9: passed" ]] || fail "the form with '=': $said"

# A run with no `--cells` reaches the driver as it is.
soak --seed 7 --mode two-way --keep
[[ "$status" -eq 0 && "$said" == "ran: run --seed 7 --mode two-way --keep" ]] || fail "a plain run: $said"

# The plan of the workflow, taken out of it and run as GitHub runs it.
command -v jq >/dev/null 2>&1 || { echo "soak: no jq here, so the plan of the workflow is not checked"; exit 0; }
python3 - "$ROOT_DIR/.github/workflows/soak.yml" "$fixture/plan.sh" <<'PY'
import sys
import textwrap

text = open(sys.argv[1], encoding="utf-8").read()
start = text.index("        run: |\n", text.index("id: plan")) + len("        run: |\n")
open(sys.argv[2], "w", encoding="utf-8").write(textwrap.dedent(text[start : text.index("\n  soak:\n", start)]))
PY
run_id=52088473865
attempt=1
plan() { # <systems> <cell> <seed> <short machines> [the time of the long one]
  : >"$fixture/output"
  status=0
  said="$(GITHUB_OUTPUT="$fixture/output" GITHUB_RUN_ID="$run_id" GITHUB_RUN_ATTEMPT="$attempt" \
    DURATION="${5:-45m}" SHORT=15m \
    SYSTEMS="$1" CELL="$2" SEED="$3" SHORT_MACHINES="$4" bash "$fixture/plan.sh" 2>&1)" || status=$?
  machines="$(sed -n 's/^machines=//p' "$fixture/output")"
}
of_machines() { jq -r "$1" <<<"$machines"; }

plan all all 0 ""
[[ "$status" -eq 0 && "$(of_machines length)" == 11 ]] || fail "the plan of a release: $said"
# Each cell of the gate runs for the whole time, once on each system.
for system in "macos-latest two-way-mixed-all-faults" "ubuntu-latest two-way-mixed-no-disk-full"; do
  long="$(of_machines ".[] | select(.os == \"${system% *}\" and .name == \"long\") | .duration + \" \" + .cells")"
  [[ "$long" == "45m ${system#* },two-way-coding-crash,two-way-large-crash,pull-only-bulk,push-only-mixed,person" ]] ||
    fail "the long machine of $system: $long"
done
[[ "$(of_machines '[.[].seed] | unique | length')" == 11 ]] || fail "two machines have one seed: $machines"
[[ "$(of_machines '[.[] | select(.name != "long") | .duration] | unique | join(" ")')" == 15m ]] ||
  fail "a short machine has another time: $machines"
# soak.sh takes each list, and no two cells share a seed, in one release, in a
# repeat of it, or in two that follow each other.
seeds_of_the_plan() {
  local cells first
  while read -r cells first; do
    soak --cells "$cells" --seed "$first"
    [[ "$status" -eq 0 ]] || fail "soak.sh refuses the cells of the plan, $cells: $said"
    sed -n 's/^\[soak\] .* \([0-9]*\): passed$/\1/p' <<<"$said" >>"$fixture/seeds"
  done < <(of_machines '.[] | .cells + " " + .seed')
}
seeds_of_the_plan
[[ "$(wc -l <"$fixture/seeds")" -eq 111 ]] || fail "a release runs $(wc -l <"$fixture/seeds") cells, not 111"
for other in "52088473865 2" "52088473865 10" "52088473866 1"; do
  read -r run_id attempt <<<"$other"
  plan all all 0 ""
  seeds_of_the_plan
done
[[ "$(wc -l <"$fixture/seeds")" -eq 444 && -z "$(sort "$fixture/seeds" | uniq -d)" ]] || fail "two cells share a seed"
# A person can give the seed of any cell again, also when the ids of the runs
# are longer.
for seed in "$(sort -n "$fixture/seeds" | tail -1)" 999999999999999900; do
  plan linux push-only-mixed "$seed" ""
  [[ "$status" -eq 0 && "$(of_machines '.[].seed')" == "$seed" ]] || fail "the seed $seed of a cell is refused: $said"
done

# What a caller with no inputs gets, and what reaches soak.sh.
workflow="$ROOT_DIR/.github/workflows/soak.yml"
for line in 'default: "45m"' 'default: "15m"'; do
  [[ "$(grep -cF "$line" "$workflow")" -eq 2 ]] || fail "soak.yml does not say two times: $line"
done
# The variables are the text of the workflow, not of this script.
# shellcheck disable=SC2016
for line in \
  "DURATION: \${{ inputs.duration || '45m' }}" "DURATION: \${{ matrix.machine.duration }}" \
  "SEED: \${{ matrix.machine.seed }}" "CELLS: \${{ matrix.machine.cells }}" \
  "machine: \${{ fromJSON(needs.plan.outputs.machines) }}" \
  'run: ./scripts/soak.sh --cells "$CELLS" --seed "$SEED" --duration "$DURATION" --release --keep'; do
  [[ "$(grep -cF "$line" "$workflow")" -eq 1 ]] || fail "soak.yml does not say one time: $line"
done

plan linux push-only-mixed 42 ""
[[ "$(of_machines '.[] | [.os, .name, .duration, .cells, .seed] | join(" ")')" == \
  "ubuntu-latest push-only-mixed 45m push-only-mixed 42" ]] || fail "one cell again by its seed: $machines"
plan all push-only-mixed 42 ""
[[ "$(of_machines '[.[] | .os + " " + .seed] | join(", ")')" == "macos-latest 42, ubuntu-latest 42" ]] ||
  fail "one cell again on both systems: $machines"
plan all two-way-mixed-no-disk-full 42 ""
[[ "$(of_machines '[.[] | .os + " " + .seed] | join(", ")')" == "ubuntu-latest 42" ]] ||
  fail "the mixed cell of Linux: $machines"
plan linux all 5 2
[[ "$(of_machines '[.[].name] | join(" ")')" == "long short-1 short-2" ]] || fail "two short machines: $machines"
plan macos all 5 "" 0
[[ "$(of_machines '.[] | .name + " " + .seed')" == "short-1 5" ]] || fail "only the short machine: $machines"
plan all two-way-mixed-all-faults 5 ""
[[ "$(of_machines '[.[].os] | join(" ")')" == macos-latest ]] || fail "the cell with the disk image: $machines"
plan linux two-way-mixed-all-faults 5 ""
[[ "$status" -ne 0 ]] || fail "a plan with no machine is green: $said"
plan all all 5x ""
[[ "$status" -ne 0 ]] || fail "a seed that is no number is green: $said"
plan all all 5 50
[[ "$status" -ne 0 ]] || fail "a run with more machines than it has seeds for is green: $said"
plan all person 5 "" 0
[[ "$status" -ne 0 ]] || fail "a cell with no time is green: $said"
plan all all 5 08
[[ "$status" -ne 0 ]] || fail "08 machines are green: $said"

echo "soak: the cells and the plan of the workflow are right"
