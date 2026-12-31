#!/usr/bin/env bash
# Says whether GitHub ran every test of a release on the tree of a commit.
#
#   usage: proof.sh <commit>    prints the id of the run that did it
#          proof.sh --jobs      prints the jobs that such a run needs
#
# release.yml asks this at the tag. On a yes it builds the package with no
# second test, so a wrong yes ships code that nobody tested, and a wrong no
# costs an hour. Whatever is not known is a no. It ends with status 1
# then, and the reason is on stderr.
#
# The proof is GitHub's own entry of a run of prove.yml. A person can start
# a run, repeat it, or delete it, and nobody can change what it says. The
# workflows are files of the tree. So a run on the same tree used exactly
# the workflows of the release, whatever its branch is.
#
# A person asks it too, before the push of a tag. In a workflow it needs
# GH_TOKEN and `actions: read`. VAPOR_SCOPE_GH names another `gh`, for the
# test of this script.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/ran.sh
source "$ROOT_DIR/scripts/ran.sh"

# The runner images and the latest Rust and Xcode change. A day is enough
# from the test of a release to its tag.
LONGEST_SECONDS=$((24 * 60 * 60))

# One line for each job of a run of prove.yml:
#   <name in the entry of the run>|<what vapor_work_of calls it>|<system>
jobs_of_a_proof() {
  local label system n
  for label in macos-latest:macos ubuntu-latest:linux windows-latest:windows; do
    system="${label#*:}"
    label="${label%:*}"
    echo "lint / lint ($label)|lint|$system"
    if [[ "$system" == linux ]]; then
      echo "test / test ($label)|test|$system"
      continue
    fi
    echo "test / daemon ($label)|daemon|$system"
    echo "test / others ($label)|others|$system"
    echo "test / test ($label)|total|$system"
  done
  echo "perf / perf (macos-latest)|perf|macos"
  echo "perf / fuzz|fuzz|linux"
  # The machines that soak.yml plans for a release.
  echo "soak / soak (macos-latest, long)|soak|macos"
  echo "soak / soak (macos-latest, short-1)|soak|macos"
  echo "soak / soak (ubuntu-latest, long)|soak|linux"
  for ((n = 1; n <= 8; n++)); do
    echo "soak / soak (ubuntu-latest, short-$n)|soak|linux"
  done
  echo "search / verdict|search|linux"
}

say() { echo "[proof] $1" >&2; }

no() {
  say "not proved: $1"
  exit 1
}

# red_jobs <run>[/attempts/<n>] <conclusion>...: the names of its jobs that ended so.
# Fails when GitHub does not list every job.
red_jobs() {
  local answer request="repos/$GITHUB_REPOSITORY/actions/runs/$1/jobs?per_page=100"
  shift
  # The variables are those of jq.
  # shellcheck disable=SC2016
  answer="$(VAPOR_ENDS=" $* " "$gh" api "$request" --jq '.total_count as $all | select($all > 0 and $all <= 100)
    | "all:" + ([.jobs[] | select(.conclusion as $end | env.VAPOR_ENDS | contains(" \($end) ")) | .name] | join(", "))')" || return 1
  [[ "$answer" == all:* ]] || return 1
  answer="${answer%$'\r'}"
  echo "${answer#all:}"
}

[[ $# -eq 1 && -n "$1" ]] || { echo "usage: $0 <commit> | --jobs" >&2; exit 2; }
if [[ "$1" == --jobs ]]; then
  jobs_of_a_proof
  exit 0
fi

gh="${VAPOR_SCOPE_GH:-gh}"
if [[ -z "${GITHUB_REPOSITORY:-}" ]]; then
  # Outside a workflow. gh puts the repository of the checkout in for these
  # two words.
  GITHUB_REPOSITORY="{owner}/{repo}"
  cd "$ROOT_DIR"
fi
tree="$(git -C "$ROOT_DIR" rev-parse --verify --quiet "$1^{tree}")" || no "$1 is no commit here"

# One line about the page, then one for each run on this tree, and for each
# run whose tree GitHub does not know any more. The page has the runs that
# somebody started last. GitHub writes the end of a run into `updated_at`.
lines="$(VAPOR_TREE="$tree" "$gh" api \
  "repos/$GITHUB_REPOSITORY/actions/workflows/prove.yml/runs?event=workflow_dispatch&per_page=100" \
  --jq '"\(.total_count)|\([.workflow_runs[].created_at | fromdateiso8601] | min // 0)",
    (.workflow_runs[] | select((.head_commit.tree_id // env.VAPOR_TREE) == env.VAPOR_TREE)
      | [.id, .status, .conclusion, .run_attempt,
        (.created_at, .updated_at | (. // "") | try fromdateiso8601 catch ""), .head_commit.tree_id,
        "\(.event) \(.path) \(.repository.id != null and .repository.id == .head_repository.id)"]
      | map(if . == null then "" else tostring end) | join("|"))')" ||
  no "GitHub did not list the runs of prove.yml"
# gh on Windows can end a line with a carriage return.
lines="${lines//$'\r'/}"

number='^(0|[1-9][0-9]*)$'
now="$(date +%s)"
IFS='|' read -r total oldest <<<"$lines"
[[ "$total" =~ $number && "$oldest" =~ $number ]] || no "GitHub did not say how many runs there are"
# GitHub lets a person repeat a run for 30 days. So an older run that is not
# on the page cannot be red again.
((total <= 100 || now - oldest > 31 * 24 * 60 * 60)) || no "one page does not hold every run of the last month"

# The green run that ended last counts, when each run that was not green
# ended before it, and none goes on: a red run that somebody repeats does not
# say that it was red. A failed one has to end before the green one began,
# because a repeat of one job gives a run a new end. A run on an unknown tree
# is no proof, and it can be a red one of this tree. The other ones get a line
# each, for the person who approves the package.
run="" ended=0 began="" attempts="" entry="" greens="" red="" red_ended=0 failed="" failed_ended=0
while IFS='|' read -r id status conclusion attempt created end of_tree what; do
  # The answer with no run has one empty line here.
  [[ -n "$id$status$what" ]] || continue
  [[ "$id" =~ $number && "$created" =~ $number && "$end" =~ $number ]] || no "GitHub did not describe the run [$id]"
  [[ "$status" == completed ]] || no "run $id on this tree is not over"
  [[ "$attempt" == 1 ]] || say "run $id on this tree is attempt ${attempt:-unknown}: an earlier attempt was not enough"
  if [[ "$conclusion" != success ]]; then
    say "run $id on this tree ended with: ${conclusion:-no result}"
    if ((end >= red_ended)); then
      red="$id" red_ended="$end"
    fi
    # GitHub calls a run cancelled also when a job of it had failed before.
    jobs=unknown
    [[ "$conclusion" != cancelled ]] || jobs="$(red_jobs "$id" failure timed_out)" ||
      no "GitHub did not list the jobs of run $id"
    if [[ -n "$jobs" ]] && ((end >= failed_ended)); then
      failed="$id" failed_ended="$end"
    fi
  elif [[ "$of_tree" == "$tree" ]]; then
    greens="$greens $id"
    if ((end >= ended)); then
      run="$id" ended="$end" began="$created" attempts="$attempt" entry="$what"
    fi
  fi
done <<<"$(tail -n +2 <<<"$lines")"

[[ -n "$run" ]] || no "no run of prove.yml on the tree ${tree:0:12} is over and green"
((red_ended < ended)) || no "run $red is not green, and it did not end before run $run"
((failed_ended < began)) || no "run $failed failed, and it did not end before run $run began"
[[ "$entry" == "workflow_dispatch .github/workflows/prove.yml true" ]] ||
  no "run $run is not a run by hand of prove.yml in this repository: $entry"
# A repeat of the failed jobs keeps the good jobs of the first attempt. So
# the age counts from the first one, which `created_at` keeps.
age=$((now - began))
((age >= 0 && age <= LONGEST_SECONDS)) || no "run $run was started $((age / 3600)) hours ago, and the limit is $((LONGEST_SECONDS / 3600))"

checked=0
while IFS='|' read -r job workflow system <&3; do
  work="$(vapor_work_of "$workflow" "$system")" || no "nothing says what the work of the job \"$job\" is"
  steps=()
  while IFS= read -r step; do steps+=("$step"); done <<<"$work"
  vapor_job_did "$run" "$job" "${steps[@]}" || no "run $run did not do the work of the job \"$job\""
  checked=$((checked + 1))
done 3<<<"$(jobs_of_a_proof)"

# What was red before a repeat. Each search has other programs, and a green one can
# name some to read too. So somebody reads what each of them named.
[[ "$attempts" =~ $number ]] || no "GitHub did not say which attempt run $run is"
for ((n = 1; n < attempts; n++)); do
  before="$(red_jobs "$run/attempts/$n" failure timed_out cancelled)" ||
    no "GitHub did not list the jobs of attempt $n of run $run"
  say "attempt $n of run $run was not green in: ${before:-no job}. Read what its job \"search / verdict\" names"
done
for id in $greens; do
  [[ "$id" == "$run" ]] || say "run $id on this tree is green too. Read what its job \"search / verdict\" names"
done
say "before the approval of the package, somebody reads what the job \"search / verdict\" of run $run names"

say "proved: run $run did the work of $checked jobs on the tree ${tree:0:12}, and somebody started it $((age / 60)) minutes ago"
echo "$run"
