# shellcheck shell=bash
# Sourced by scope.sh and proof.sh. What GitHub's own entry of a run says
# about the work that the run did.
#
#   vapor_parts_of_job <workflow> <macos | linux | windows>
#       The jobs that do the work of the check `<workflow> (<runner>)`, one
#       on a line: the check itself, or the jobs that it adds up.
#   vapor_work_of <job> <macos | linux | windows>
#       The steps that do the work of the job, one on a line.
#   vapor_jobs_of <run>[/attempts/<n>]
#       Every job, the newest attempt of each, so a job that ran again counts
#       by its last answer, and one that did not has the time of its own start.
#       Or the jobs of one attempt. For each job the lines `id:<id>`,
#       `name:<name>`, `job:<status>:<conclusion>:<group of the runner>`, `began:<seconds>`,
#       and one `step:<conclusion>:<name>` for each step.
#   vapor_job_did <run> <job> <step>...
#       Whether the job of that run did all of these steps, and is green. It
#       ran in the last seven days: GitHub renews its runner images about
#       once a week.
#
# The entry is the proof, because GitHub alone writes it. A file that a job
# uploads proves nothing: each job of the repository can upload one, with
# any name. The colour of a job is not enough either. A job with nothing to
# do is green after some seconds, with each step below left out.

vapor_parts_of_job() {
  case "$1:$2" in
    test:macos | test:windows) printf '%s\n' daemon others ;;
    *) printf '%s\n' "$1" ;;
  esac
}

vapor_work_of() {
  case "$1:$2" in
    lint:macos | lint:linux | lint:windows) printf '%s\n' "Run lint checks" "Run the script tests" ;;
    test:linux)
      printf '%s\n' "Compile the tests" "Run tests" "Install btrfs-progs (Linux)" "Run e2e verification" \
        "Run the service contract against systemd (Linux)"
      ;;
    # `test (windows-latest)` adds these two up.
    daemon:windows) printf '%s\n' "Compile the tests" "Run tests" ;;
    others:windows)
      printf '%s\n' "Compile the rest of the tests" "Run the rest of the tests of the daemon" \
        "Run the tests of the other crates" "Run e2e verification"
      ;;
    # `test (macos-latest)` adds these two up.
    daemon:macos)
      printf '%s\n' "Compile the tests" "Run tests" "Run the rest of the tests of the daemon" \
        "Run the tests of the other crates"
      ;;
    others:macos)
      printf '%s\n' "Run the tests of the app" "Compile the tests with real cards" \
        "Run the tests with real cards" "Run e2e verification"
      ;;
    total:macos | total:windows) printf '%s\n' "Add up the parts" ;;
    build:macos)
      printf '%s\n' "Run build" "Build the installer (macOS)" \
        "Install it and check the CLI on the PATH (macOS)"
      ;;
    build:linux | build:windows) printf '%s\n' "Run build" ;;
    # The name of the first one says that the budgets judged the figures:
    # a run that measures budgets gives that step another name.
    perf:macos) printf '%s\n' "Run performance gate" ;;
    fuzz:linux) printf '%s\n' "Run the fuzz targets" ;;
    # This job is red when a machine of the search did not end.
    search:linux) printf '%s\n' "Judge the search" ;;
    soak:macos | soak:linux) printf '%s\n' "Run the soak cells of this machine" ;;
    *) return 1 ;;
  esac
}

# gh, and the same question again when it fails. GitHub gives up on one after 10
# seconds (502), and a large answer can take it that long. More tries would take
# the whole time of the job that asks.
vapor_ask() {
  local answer try
  for try in 1 2 3; do
    if answer="$("${VAPOR_SCOPE_GH:-gh}" "$@")"; then
      # gh on Windows can end a line with a carriage return.
      printf '%s\n' "${answer//$'\r'/}"
      return 0
    fi
    echo "[ran] no answer from gh, try $try of 3" >&2
  done
  return 1
}

vapor_jobs_of() {
  local lines all="" count total="" listed=0 page
  # A page of 100 takes 10 seconds for a run of 65 jobs with a repeat.
  for ((page = 1; page <= 20; page++)); do
    # A line break in a name would begin a line of its own.
    if ! lines="$(vapor_ask api "repos/$GITHUB_REPOSITORY/actions/runs/$1/jobs?per_page=30&page=$page" \
      --jq '"total:\(.total_count)", (.jobs[] | "id:\(.id)", "name:\(.name)",
        "job:\(.status):\(.conclusion):\(.runner_group_name)",
        "began:\(.started_at | if . == null then "" else fromdateiso8601 end)",
        (.steps[]? | "step:\(.conclusion):\(.name)")) | gsub("[\\r\\n]"; " ")')"; then
      echo "[ran] the API did not list the jobs of run $1" >&2
      return 1
    fi
    count="$(sed -n 's/^total://p' <<<"$lines")"
    # A list with no job says nothing, and each page counts the same number.
    [[ "$count" =~ ^[1-9][0-9]{0,2}$ && "$count" == "${total:-$count}" ]] || { total=""; break; }
    total="$count"
    all+="$lines"$'\n'
    # A job that stands on two pages counts one time, so another one is missing.
    listed="$(sed -n 's/^id:\([0-9][0-9]*\)$/\1/p' <<<"$all" | sort -u | wc -l | tr -d ' ')"
    # A page that is not full is the last one.
    ((listed == page * 30 && listed < total)) || break
  done
  if [[ -z "$total" || "$total" != "$listed" ]]; then
    echo "[ran] run $1: not every job of it is in the answer" >&2
    return 1
  fi
  printf '%s' "$all"
}

# The jobs of the run that somebody asked about last. A caller asks about many
# jobs of one run, and the list is one large answer.
vapor_listed_run="" vapor_listed_jobs=""

# Fails, and says why, when anything of it is not known.
vapor_job_did() {
  local run="$1" job="$2" lines step began now
  shift 2
  if [[ ! "$run" =~ ^[0-9]+$ || -z "$job" || $# -eq 0 ]]; then
    echo "[ran] no run, no job, or no step that says what its work is: [$run] [$job]" >&2
    return 1
  fi
  if [[ "$vapor_listed_run" != "$run" ]]; then
    vapor_listed_run=""
    vapor_listed_jobs="$(vapor_jobs_of "$run")" || return 1
    vapor_listed_run="$run"
  fi
  lines="$(VAPOR_JOB="$job" awk '/^name:/ { mine = substr($0, 6) == ENVIRON["VAPOR_JOB"] } mine' <<<"$vapor_listed_jobs")"
  # One job of the name, green, on a runner that GitHub threw away after it.
  if [[ "$(grep '^job:' <<<"$lines")" != "job:completed:success:GitHub Actions" ]]; then
    echo "[ran] run $run: $job is not one green job on a runner of GitHub" >&2
    return 1
  fi
  began="$(sed -n 's/^began://p' <<<"$lines")"
  now="$(date +%s)"
  if [[ ! "$began" =~ ^[0-9]+$ || ! "$now" =~ ^[0-9]+$ ]] || ((now - began > 7 * 24 * 60 * 60)); then
    echo "[ran] run $run: $job is older than seven days, or its time is not known" >&2
    return 1
  fi
  for step in "$@"; do
    # One step of the name: a second one could be left out with no notice.
    if [[ -z "$step" || "$(VAPOR_STEP="$step" awk '{ name = $0 }
      sub(/^step:[^:]*:/, "", name) && name == ENVIRON["VAPOR_STEP"]' <<<"$lines")" != "step:success:$step" ]]; then
      echo "[ran] run $run: $job did not do the step \"$step\"" >&2
      return 1
    fi
  done
}
