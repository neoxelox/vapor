# shellcheck shell=bash
# Sourced by scope.sh and proof.sh. What GitHub's own entry of a run says
# about the work that the run did.
#
#   vapor_parts_of_job <workflow> <macos | linux | windows>
#       The jobs that do the work of the check `<workflow> (<runner>)`, one
#       on a line: the check itself, or the jobs that it adds up.
#   vapor_work_of <job> <macos | linux | windows>
#       The steps that do the work of the job, one on a line.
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

# Fails, and says why, when anything of it is not known.
vapor_job_did() {
  local run="$1" job="$2" gh="${VAPOR_SCOPE_GH:-gh}" lines step total began now
  shift 2
  if [[ ! "$run" =~ ^[0-9]+$ || -z "$job" || $# -eq 0 ]]; then
    echo "[ran] no run, no job, or no step that says what its work is: [$run] [$job]" >&2
    return 1
  fi
  # The newest attempt of each job, so a job that ran again counts by its
  # last answer, and one that did not has the time of its own start.
  if ! lines="$(VAPOR_JOB="$job" "$gh" api "repos/$GITHUB_REPOSITORY/actions/runs/$run/jobs?per_page=100" \
    --jq '"total:\(.total_count)", (.jobs[] | select(.name == env.VAPOR_JOB)
      | "job:\(.status):\(.conclusion):\(.runner_group_name)",
        "began:\(.started_at | if . == null then "" else fromdateiso8601 end)",
        (.steps[] | "step:\(.conclusion):\(.name)"))')"; then
    echo "[ran] the API did not list the jobs of run $run" >&2
    return 1
  fi
  # gh on Windows can end a line with a carriage return.
  lines="${lines//$'\r'/}"
  # The answer is one page. A job on the next one could have the same name.
  total="$(sed -n 's/^total://p' <<<"$lines")"
  if [[ ! "$total" =~ ^[0-9]{1,3}$ ]] || ((10#$total > 100)); then
    echo "[ran] run $run: not every job of it is in the answer" >&2
    return 1
  fi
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
