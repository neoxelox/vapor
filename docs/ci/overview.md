# CI Overview

GitHub Actions workflows are defined in `.github/workflows/`:

- `lint.yml`: runs lint and format checks via repository scripts, then
  the script tests of Tier 1 (`./scripts/test.sh --scripts`). They need
  the processor too, so they do not share a runner with the suites of
  the `test` job, which have a time budget.
- `test.yml`: runs the Tier 1 suites via repository scripts, and the
  Tier E2E harness (`./scripts/e2e.sh`) on every OS. On Linux
  one job does both. On macOS and Windows the work is in two jobs next to each
  other, such as `daemon (macos-latest)` and `others (macos-latest)`, and `test
  (macos-latest)` adds them up ("Two jobs behind one check", below). The
  macOS run passes `--full` (the launchd round-trip on a disposable runner) and
  runs the scenarios that attach a disk image, which no contributor's
  Mac runs. With `--full` the harness ends with an error on a Mac that it
  does not know as a virtual one, so a runner that changes makes the job
  red. Each run of the harness uploads its JSON report as the
  `e2e-report-<os>` artifact. A report that does not reach GitHub leaves a
  warning in the log and makes no green test red. Scenarios whose needs the host cannot
  meet skip by name: the Linux job runs the daemon scenarios, and of
  the ones with a disk those that need a plain one or btrfs (not the
  launchd round-trip or what only `hdiutil` makes), the Windows job runs
  the harness and `S01` and picks up the daemon scenarios once its
  native traits ship. The Linux job also runs the contract of
  `ServiceInstaller` against the systemd of its user
  (`./scripts/service-contract.sh`, about two minutes). It starts that
  systemd first, because a step of a job has no login session.
- `build.yml`: runs distribution builds via repository scripts. The
  macOS job also builds the installer, unsigned, installs it on the
  runner, and checks that the app is in `/Applications`, that `vapor`
  is on the `PATH`, and that the CLI finds the daemon through the link
  (`apps/macos/scripts/verify-package.sh --install`), so a break in the
  packaging shows at the pull request and not at a release. The package
  build fails when an executable has an entitlement, and the check of
  the installer also installs it over a newer app. The build and the
  package compile `vapor` and `vapord` through one function
  (`scripts/rust/shipping.sh`), so the second one compiles nothing and
  the size check reads the binaries that ship. Lint and the tests
  compile the other crates.
- `perf.yml`: Tier 2, a release gate and on demand, never a PR gate:
  the property tests at 4 000 cases each, then one soak cell against
  the release profile with the SLO checks
  asserted on its report, then the latency suite with each figure
  against the budget of the runner's class (`scripts/perf.sh`), on a
  runner matrix that holds `macos-latest` today. Each entry of the
  matrix names its class of host, because a budget is a figure that
  this class measured
  (`docs/performance/acceptance-budgets-and-benchmark-harness.md`).
  `prove.yml` calls it through `workflow_call`; `workflow_dispatch`
  takes a duration and a seed for a run by hand, with the release
  numbers as defaults, and `rounds`: more than one runs the soak cell
  and the latency suite that many times to measure budgets, and gates
  no latency figure. The macOS entry of the matrix also runs the
  supervisor case (`--supervisor`), which installs a real service: a
  GitHub-hosted runner is thrown away after the job, and the flag is
  refused anywhere else.
  Every run uploads the soak and the latency reports, with the daemon
  logs of the latency suite, as the `perf-reports-<os>` artifact.
  The `fuzz` job of the same workflow runs on `ubuntu-latest`, next to
  the matrix: `./scripts/fuzz.sh --install` adds the pinned nightly
  toolchain and `cargo-fuzz` (the script refuses this anywhere but a
  GitHub-hosted runner), then `./scripts/fuzz.sh` runs each parser's
  target under libFuzzer for five minutes and prints how many inputs
  it ran. A fault fails the job and uploads the input that failed as
  the `fuzz-findings` artifact. A run with no fault uploads the corpus
  it grew, merged with the seeds and minimized, as `fuzz-corpus`. A
  run by hand may give each target more time (`fuzz_seconds`); a
  release cannot pass it. The job installs no action that the
  others do not use.
- `soak.yml`: Tier S, a release gate and on demand, never a PR gate: soak
  cells (mode, load, faults, throttle) on `macos-latest` and
  `ubuntu-latest`, many side by side on each machine. The job `plan` names
  the machines: one `long` machine for each system runs each cell for 45
  minutes, and the `short` ones run cells of 15 minutes with other seeds.
  Each machine uploads the report,
  status, op log, model, and every part of the daemon log of its cells as the
  `soak-<os>-<machine>` artifact. It has no concurrency group: a group keeps
  one waiting run and cancels the others, so a run by hand could cancel
  the soak of a release. The disk-full fault is macOS-only (its image comes from
  `hdiutil`), so Linux runs that cell without it. A cell that is skipped makes its
  machine red. The plan gives no runner a cell that it cannot run, so a skip means that a runner
  changed, for example that the driver no longer knows it as a virtual
  Mac, and the gate must not pass with a cell that did not run.
  `prove.yml` calls it through `workflow_call`;
  `workflow_dispatch` takes the length of the cells, the number of short
  machines, and a seed for a run by hand.
- `search.yml`: hours of random work of real tools against a Google Drive in
  memory (`./scripts/perf.sh --search`), on up to 18 `ubuntu-latest` machines
  with other seeds each. With `red_again` they share the list of all programs that
  were ever red (`core/daemon/tests/drive_model_red_runs.txt`) and run each one in
  many orders. A red run goes on. Each red one comes out as a file of the
  `search-<machine>` artifact, with a line in the summary of the job. How to read
  one: `docs/development/runbook.md`. By hand (`workflow_dispatch`) it is no gate:
  the large search between two releases starts this way. With `programs` it searches
  nothing, and compares these red programs with the last published release.
  `prove.yml` calls it as a
  gate, and `./scripts/search.sh` has its size: 18 machines for 25 minutes, about
  300 000 programs with new seeds. Each red program then runs 2 000 times more, here
  and on the last published release, and the job `verdict` is red when a fault came
  since then (the runbook has the exception for `1.0.0-alpha.3`). It has no build cache, which would push out the ones of the pull
  requests.
- `try.yml`: tests or scenarios of a branch on an `ubuntu-latest` machine, a
  `windows-latest` one, or both, 1 to 20 times. With `--changed` it runs clippy
  and the tests of what the branch changes (`scripts/parts.sh`), so a fault that
  one system alone shows is known before a pull request opens. With `--all` it
  runs clippy, every test of every crate, and the script tests on both systems,
  and every scenario on Linux, for a tree that no pull request tests. With
  `--all --merge <commit>,<commit>` that tree is the one that `main` has after
  the merge of these pull requests, in this order. The machine makes it, as
  GitHub does at a squash merge, so nobody pushes it. It takes the heads of pull
  requests from branches of this repository, and no commit of a fork. The report
  has the id of the tree after each merge, to compare with `git merge-tree` and
  later with `main`. Such a run also checks the texts and the format on Linux.
  No Mac runs here, so it names each changed file with code that only a Mac
  compiles: the app, and the lines under a condition for macOS. A pull request
  also has the Macs, the check of the dependencies, the release build, the
  service contract on Linux, the scenario of Windows, and the limit of 300 s for
  the tests. `./scripts/try.sh` starts it, waits, and prints only what is red
  (`docs/development/runbook.md`). By hand only (`workflow_dispatch`) and no
  gate. It runs from `main` and gets the commit as an input, so a branch from
  before the workflow can use it. The commit has to be the end of a branch of
  this repository, because its code runs with the rights of `main` to the
  caches. The workflow reads the Rust caches of `test.yml` and `lint.yml` and
  writes none, and it has no secret.
- `vm.yml`: a few scenarios of Tier VM on a runner with macOS 26, the minimum
  that Vapor supports, or with macOS 27. A runner cannot hold a guest, so the
  harness installs and drives the build on the runner itself. By hand only
  (`workflow_dispatch`) and no gate: it takes one Mac for about 20 minutes. It has
  no secret and no Google Drive, and its evidence is public for 7 days
  (`docs/development/vm-verification.md`, "On a Mac of GitHub").
- `prove.yml`: every test of a release that GitHub runs: `lint.yml`,
  `test.yml`, `perf.yml`, `soak.yml`, and `search.yml`, with no cache. A person starts it
  on the release branch, and `release.yml` calls it at a tag whose tree no
  such run tested ("A tag of a tree that was tested"). It has six
  macOS jobs, and GitHub runs five at one time. So one of them waits for the
  end of `lint`, about six minutes, when no pull request needs a macOS runner.
- `release.yml`: the tag-driven pipeline: preflight, `prove.yml` when it is
  needed,
  one `package (<platform>)` job per shipping platform under that
  platform's environment, then one `publish` job that assembles the
  GitHub Release.

Three things about when a run exists, and what it tests:

- A pull request that conflicts with `main` gets no run. A job checks
  out the merge, and GitHub cannot make it. The pull request goes on
  showing the checks of an older head.
- The runs of `main` go one after the other. GitHub keeps one that runs
  and one that waits, and a newer merge replaces the one that waits,
  which ends as `cancelled`. A run looks only at what its own merge
  changed, so code of a cancelled run is tested by the next merge that
  touches code, and a red run can come from an earlier pull request.
- A run of a pull request tests the merge with the `main` of the last push,
  or of the moment that the pull request was opened or reopened. A run starts when the pull request is opened or
  reopened, at each push, and when it becomes ready for review or a draft
  again. A later merge that makes a job shorter or
  repairs a test reaches the pull request with a new run only: the next
  push, or a pull request that is closed and reopened. `test` and `build`
  do not repeat there when the same code passed already ("A push with
  the same code").

## What a job runs for a change

`lint`, `test`, and `build` run only what a change touches (owner,
2026-11-26). Each of the three workflows starts with a job `scope` on
Ubuntu. It asks `scripts/scope.sh`, which reads the changed files and
prints one mode for each job of the matrix, and the runner that the job
takes:

| Changed files | Mode of each job |
|---|---|
| Any file of the core: `core/`, `tools/`, `scripts/`, `.github/`, the Cargo and toolchain files, every path that the script does not name, and `assets/windows/unplated/vapor-256.png`, which the CLI has in it | `full` in all nine jobs |
| The app of one system only. macOS: `apps/macos/`, `assets/macos/`, `tools/vm/driver/` (everything in the targets of the app counts, Markdown too: the build reads its resources). Windows: `apps/windows/`, the rest of `assets/windows/`. Linux: `apps/linux/`, `assets/linux/`. | `full` in the three jobs of that system; `docs` in `lint (ubuntu-latest)` when it does not run in full; `skip` in the others |
| What the apps share: every other file under `assets/`, the locale catalogs among them | `full` in the jobs of each system that has an app under `apps/`, which is macOS today |
| Documents only: Markdown outside `.github/` and outside those targets, `docs/`, `.agents/`, `.claude/`, `LICENSE` (a test of the Rust workspace reads every file under `.github/`) | `docs` in `lint (ubuntu-latest)`; `skip` in the other eight |

The classes of the files are in `scripts/parts.sh`. The check of a commit
uses it too, in finer parts (`docs/development/runbook.md`, "Git
hooks").

- `later` is for a job of macOS in a draft ("A draft waits with macOS",
  below).
- `full` runs every step. `docs` runs the text checks of lint
  (`./scripts/lint.sh docs`: the locale catalogs parse, the titles of
  the Mac app are in title case, no tracked file holds an em dash, and a change
  of what ships has its line for the changelog, `scripts/changelog.sh`).
  `skip` runs nothing. `passed` is for a push
  that keeps the code of an earlier green run ("A push with the same
  code", below). `tested` runs nothing: the pull request did all of the
  work on the tree that `main` gets ("A merge of a tree that was tested",
  below).
- A job with nothing to do on its own system runs on Ubuntu, under its
  own name: `lint (macos-latest)` of a change to documents waits for no
  macOS runner. Those are the scarce ones, and a pull request of
  documents would wait behind the jobs of every other one to say that it
  has nothing to do. A job with work always takes the runner of its
  system. A push of a document to a pull request that also holds code is
  a push with the same code (below), and `lint` runs in full for it.
- A job always starts and always reports. The ruleset of `main`
  requires the nine checks by name, and a check that does not report
  blocks the merge. So the gate is a condition on each step. Never give
  one of these workflows a `paths` filter, and never let a condition
  leave the matrix job out: it then reports under no leg's name. Its one
  `if` (`!cancelled()`) does the opposite. It starts the matrix also when
  the job `scope` failed.
- With no answer from the job `scope`, a job runs in full on the runner
  of its system. A run again of one job does not ask again, because
  GitHub gives it the answer of the first attempt. It always takes the
  runner of its system, and `passed` and `tested` become `full`.
- The changed files of a pull request are the difference between the
  merge that the job checks out and the first parent of that merge,
  the base. For a push to `main` they are what came after the commit
  before the push. The job `scope` fetches two commits deep for that.
- Whenever the changed files are not known, the mode is `full`: a
  release (`workflow_call` on a tag), a checkout that is no merge, an
  event that is neither a pull request nor a push to `main`. A wrong
  `full` costs minutes, and a wrong `skip` lets a break through.
- Two files of the Mac app are read by a test of the Rust workspace on
  every system: `AccessibilityID.swift` and `assets/locales/en.json`
  (`tools/vm/src/scenario.rs`). The macOS jobs run that test, so a
  change of their content stays a change of the Mac app. A change of
  their name, or of the name of a folder above them, runs everything:
  macOS folds case and Linux does not, so only the Linux job sees that
  the old name is gone.
- A Markdown file that a build or a test starts to read is no longer
  a document. Name it in `scripts/parts.sh` in the same change.
- The app of one system is built by the jobs of that system only, and
  the core runs on every system. So the daemon, the CLI, the platform
  layer, and anything else that the systems share always run
  everything. That holds for the native files of one system inside
  the platform layer too: they are part of the shared runtime, and no
  file name inside `core/` gates a job.
- A new top-level path is `core` until `scripts/parts.sh` names it.
  `scripts/tests/scope.sh` holds the cases, and Tier 1 runs it on macOS
  and Linux.
- Tier 1 on Windows does not run the script tests of `scope.sh` and
  `version.sh`. The bash of Git for Windows can run the body of a
  `$( )` twice at the same time, which fails a test with no fault in
  the script. Each process that a test starts is one more chance, and
  these two start thousands. `scope.sh` runs on Ubuntu only, so nothing
  is lost there. But nothing checks on Windows that `version.sh` bumps,
  checks, and refuses correctly. Its `check-sync` still runs for real in
  each Windows job that has work, before the build, the lint, and the
  tests.
- Tier 1 on Windows does not run the tests of `rollback.sh` and
  `release.sh` either. Their fake `gh` is a shell script, which the
  Python of `rollback.sh` cannot start there. The release workflow runs
  `rollback.sh` on Linux, and the release gate needs a Mac.
- Tier 1 on Windows does not run the test of `words.sh`, so nothing
  checks that a push from Windows is searched for private words. A case
  starts tens of git processes.
- Tier 1 on Windows does not run the tests of `heavy.sh` and `parts.sh`.
  The lock for heavy jobs does nothing there, because that bash has no
  program that locks a file. The test of the commit check starts many
  processes. `scope.sh` reads its classes from `parts.sh` for real in
  each Windows job.
- The other bash steps of a Windows job can meet the same fault: the
  step fails with an error, or in rare cases it ends early with status
  0. They start tens of processes, not thousands, so no guard is built
  for it.

## Two jobs behind one check

The tests of the daemon take most of the time of Tier 1, and on macOS they
came near its limit of 300 s. The end-to-end tests are the longest part of a
pull request there, and they need nothing of the tests of the daemon. So macOS
has two jobs that run at the same time:

| Job | Its steps, one after the other |
|---|---|
| `daemon (macos-latest)` | the tests of `vapor-daemon` in two steps (`./scripts/test.sh --daemon`, then `--daemon-rest`), then those of every other crate (`--others`) |
| `others (macos-latest)` | the tests of the Mac app and the Tier VM driver (`--app`), those with real exFAT and FAT32 cards (`./scripts/cards.sh`), then Tier E2E |

A pull request waits for `others`, the longer one, so it holds only what has to
run before the end-to-end tests.

Windows has two jobs too, because of its machines. They have different
processors, and the tests keep them busy for 80 to 90 percent. On 2026-12-29 the
same 2,584 tests of the daemon took 129 s on an AMD EPYC 9V45, 191 and 196 s on
an Intel Xeon 8573C, and 247 to 280 s on an AMD EPYC 7763. More threads, a volume
in a file, and a Dev Drive changed nothing. With the other crates after them,
three pull requests were red with 303 to 333 s and no failed test. In the one with
303 s the tests of the daemon took 271 s. On 2026-12-30 the job `daemon` was red
with 311 s on `main`: the same tests of the daemon took 116 s on one machine and
293 s on that one, and the job next to it had 39 s of tests. Since then the
tests of the two jobs take about the same time. By calculation, all of them take
about 390 s on a machine as slow as that one.

| Job | Its steps, one after the other |
|---|---|
| `daemon (windows-latest)` | most tests of `vapor-daemon` (`--daemon`) |
| `others (windows-latest)` | the rest of them (`--daemon-rest`), then those of every other crate (`--others`), 220 s and 80 s, so 300 s together, then Tier E2E |

Which tests of the daemon are in the second step is a list of names in
`scripts/rust/test.sh` (`REST_OF_THE_DAEMON`). `--daemon-rest` runs what the
list names, and `--daemon` leaves out the same names, so each test is in one of
the two, whatever the list holds. A new crate is in `--others`. A script test
checks it. On macOS each call of `test.sh` has the limit of 300 s for itself.

GitHub's Mac runners differ a lot with the same tests. All the tests of the
daemon took 129 to 211 s in eight runs of 2026-12-29, most of them about 205 s,
and 328 s in another one. So a step that takes 180 s in most runs is too long
for a slow runner, and one run says little. The line `Tier 1 ran in` of a run
has the time. To shorten a step, move a name. On Windows a name that moves is in
the other job, so look at both sums.

The tests of the app stay before the end-to-end tests, in the same job. On
2026-12-29 nine runs had the scenarios with no tests of the app before them,
and five were red: some calls of macOS for a disk image took 20 s to 2 minutes,
daemons did not end in time, and scenarios missed their limits. None of 24 runs
with the tests of the app before them was red for that. Why these tests help is
not known. It is not the time that they take, and not the volume in memory that
six of the nine runs had: a run with a pause of the same length and no such
volume was red.

The ruleset of `main` requires `test (macos-latest)` and `test
(windows-latest)`. Each one is a third job on Ubuntu that takes some seconds. It
is green only when both parts of its system are green. A part that is red, cancelled, or left out makes it red.

- It starts whatever the parts did (`always()`). GitHub counts a check that
  a condition leaves out as green, so a condition such as `!cancelled()`
  would let a cancelled run pass. In a draft the sum of macOS has another name,
  which nobody requires, and it is green whatever the parts did: "ready" right
  after a push cancels the run of the push, and that is no fault.
- It writes the record of a pass ("A push with the same code", below),
  because only it knows that both parts passed.
- For a merge into `main`, `scripts/scope.sh` looks at the two parts and not
  at the sum: each one has to have done its steps on the tree
  (`scripts/ran.sh`).
- *Re-run failed jobs* repeats the red part and the sum, and keeps the green
  part. A repeat of the sum alone only adds up again. *Re-run all jobs* is the
  way to run the tests once more.
- A new job of macOS or Windows in `test.yml` is one more part. The test of `scope.sh`
  is red until the check waits for it.

## A draft waits with macOS

A pull request opens as a draft as soon as the change compiles, and its review
starts at that moment (owner, 2026-12-29). `lint`, `test`, and `build` run on
Linux and Windows, and no Mac works. On 29 December 2026 the review or one of
these two systems sent most changes back one time, and 38 percent of the Mac
minutes of that day went into heads that never merged. The account has five
Macs.

`gh pr ready <number>` starts the three workflows again, on the same head:

| | In a draft | At "ready for review" |
|---|---|---|
| macOS, every workflow | the mode `later`: some seconds on Ubuntu, also in a run again | `full`, and `tested` at a second "ready" on the same tree |
| Linux and Windows, every workflow | `full` | `tested`, when a green run of this head did all of its work on exactly this tree, and `full` otherwise |

- **The tree is the merge into `main` that GitHub made at the last push.** GitHub
  makes no new one at "ready". On 2026-12-29 a draft became ready after its base
  had moved, and its jobs still worked on the tree with the old base. So when
  `main` moved, the branch is rebased and pushed directly before "ready". That is
  another tree, and Linux and Windows run in full, next to the Macs. The record of
  the same code (below) does not count at "ready", because it says nothing about
  what `main` changed.
- **A Mac that waits is no pass.** Its job has another name, such as `test
  (macOS waits for "ready")`, which is green. The check `test (macos-latest)`,
  which the ruleset of `main` requires, is not there, and a check that is not
  there blocks a merge. A merge with the rights of an admin passes over that, so
  whoever merges counts the nine names. GitHub merges no draft at all.
- The jobs `daemon (macos-latest)` and `others (macos-latest)` keep their names
  and do nothing. They are not required. For a merge into `main`,
  `scripts/scope.sh` looks at the steps of their work, and not at their colour.
- A change with nothing to do on macOS does not wait: its three checks are green
  in the draft, as for each pull request.
- Only the word `true` in the message of a run makes a Mac wait.
- When the message of a run says "draft", `scripts/scope.sh` asks GitHub what the
  pull request is now. On 2026-12-29 a push and "ready" came in one second: GitHub
  started the runs of the push alone, their message said "draft", and the Macs
  waited for a "ready" that was over. With no answer the message counts.
- A second "ready" with no push leaves the older green checks of the head there
  until the new ones report, and `test (macos-latest)` reports last. So nine green
  names count only when no run of the head goes on.
- `gh pr ready --undo <number>` makes a draft again, and ends the Mac jobs that
  run.
- After a merge, `main` finds the run of the draft for Linux and Windows and the
  one of "ready" for macOS, each on its tree ("A merge of a tree that was
  tested", below).

## A push with the same code

A pull request that conflicts with a `main` that moved needs a rebase
and a push, and that push often changes no code of the pull request:
the fix of a conflict in a task list or a table of scenarios, a rebase over a
`main` that moved in other files, a change to a document. `test` and
`build` then do not repeat a pass of the same code on the same system
(owner, 2026-12-05). A pull request that is only behind `main` needs
no push: it merges with the checks of its own head
(`required-checks.md`).

**The code of a pull request.** `scripts/scope.sh` hashes the lines of
`git diff --raw --no-abbrev --no-renames` between the merge that the
job checks out and its base, for each file that is not of the class
`docs`, and the workflow file of the job. Each line holds the path, the
modes, and the blob ids before and after: the content of the file on
the current base and in the merge. So the code is the same only when
the pull request changes the same files of code to the same bytes, and
`main` changed none of them between the two bases. A change of one
space or of a file mode is another code. Documents are not in the
hash, so what a pull request writes in a document cannot change which
record matches.

**The record of a pass.** A `test` or `build` job that ran in full and
is green uploads an artifact as its last step:
`vapor-<job>-passed-<system>-<code>`. When it does not reach GitHub, the job
stays green and has no record. A later run of the same pull
request lists the artifacts of that name (`gh api`, which needs
`actions: read`). It counts a record only when it has not expired, and
its run is a `pull_request` run of the workflow of the job, of this
repository (not a fork), on the head branch of the pull request. A run
again (*Re-run jobs*) runs in full: that is how a person asks for the
tests. The record lives seven days: GitHub renews its runner
images about once a week, and a pass on an older image says less about
the runner of today. A pull request that stays open longer runs in
full again. The Actions cache is no place for a record: the Rust
caches fill it past its limit, and GitHub evicts an entry within
hours.

**The mode `passed`.** With a record, the job gets `passed`, and the
summary of the job `scope` names the run and the head of the pass, with
a link.

| Job on a push with the same code | Runs | Time |
|---|---|---|
| `lint`, each system | every step, as for any change of code: clippy compiles every target of the rebased tree, tests included | 0.5 to 5 min |
| `others (macos-latest)`, a part of `test (macos-latest)` | compiles the Swift tests and the Tier VM driver, and runs none: no other job compiles them | 1.5 min |
| `test` on Linux and Windows | nothing, on Ubuntu | 6 to 20 s |
| `build`, each system | nothing, on Ubuntu | 6 to 20 s |

The same push today took 13 to 14 minutes for `test (macos-latest)`
and 7.5 to 9 for `build (macos-latest)`.

- What a rebase adds under a pull request is a file that only `main`
  changed, and the hash does not hold it. The pull request compiles
  that tree, and does not test it. Its tests, the link of the release
  binaries, and the build of the installer run on `main`, at the merge
  of the pull request, so `main` is the net for a break that only two
  pull requests together cause.
- A new test script, scenario, or check that lands on `main` reaches
  an open pull request at its next change of code, and at the merge.
  A change of the workflow file of a job on `main` changes the code of
  that job, so the job runs in full again after the rebase.
- Whenever a pass is not known, the job runs in full, and the log of
  the job `scope` says why: no pull request, a checkout that is no merge, a change with
  no file of code, no workflow file for the job, a run again, no `gh`,
  an API that does not answer, no record, an expired record, a record
  from a fork, from another branch, or from a run that is not a pull
  request run of the job.
- A release, a tag, and a push to `main` never look for a record. A
  release and a tag run every step. A push to `main` runs what its
  changed files need, unless its tree was tested (below).
- To get a wrong `passed`, an author must make an earlier run of the
  pull request upload a record for code that it did not test: a
  change to a workflow or a script, in an earlier head. A force push
  can take that change out of the final diff, but the timeline of the
  pull request keeps the force push and the run of that head. The gain
  is small: `main` runs every test after the merge, so the break shows
  there, at that merge or at the next one that touches code.
- `release.yml` calls `prove.yml`, which calls `lint.yml` and `test.yml`, so
  both give `actions: read` on. A called workflow cannot ask for more than
  its caller gives.

## A merge of a tree that was tested

A pull request that holds all of `main` gives `main` its own tree when it
merges. Its last run tested exactly that tree, so `lint`, `test`, and
`build` do not repeat it on `main` (owner, 2026-12-27). Each job gets the
mode `tested`, runs nothing on Ubuntu, and the summary of the job `scope`
links the run that did the work. In 40 merges before this rule, `test`
could have been left out 15 times, `build` 14 times, and `lint` 21 times.
A full round on `main` takes about 40 minutes of macOS runners, and the
account has five of them.

The proof is GitHub's own entry of the run, which no job can write
(`scripts/ran.sh`). An artifact is no proof here: each job of the
repository can upload one with any name. All of these have to hold, or the
job runs in full and the log of `scope` says why:

- The push is one commit on the `main` of before, as each merge makes it.
- The run is a green `pull_request` run of the same workflow, of this
  repository.
- In it, the job of this system is green, it ran on a runner of GitHub in
  the last seven days, and each step of its work ran and is green. A job is
  green too when it had nothing to do, so its colour says little. A run
  with the mode `passed` left those steps out, and does not count: `main`
  tests what a rebase put together, as before.
- One of these steps is named "Work on the tree" with the tree of the
  commit on `main`. The job asks git for the tree of its checkout, which is
  the merge of the pull request into its base, and GitHub writes the name
  of the step into the entry. So a pull request into another branch, or on
  an older `main`, counts only when its merge had the same tree.
- `main` has the caches that the job writes, and the commit changes no file
  that their keys are made of (`VAPOR_SCOPE_CACHES` in the workflow). A pull
  request reads the caches of `main`, and only a full run on `main` writes
  them. On Windows an older cache of the job counts too: its files have
  other line ends, so Ubuntu cannot calculate the key. When a run on `main`
  failed before it wrote a new cache, Windows compiles a little more until
  the next full run.

A person who can push a branch can write a workflow file that names any
tree. That person can change `scope.sh` too, so the repository trusts
everybody who can push.

`scripts/ran.sh` lists the steps of the work of each job. A step that runs
a command and is not in the list fails the test of `scope.sh`, so a new
check cannot be left out with no notice.

## A tag of a tree that was tested

A release is tested one time, before its tag (owner, 2026-12-27). A person
starts `prove.yml` on the release branch. The squash of the release pull
request keeps the tree, as long as `main` did not move. At the tag,
`preflight` asks `scripts/proof.sh` for a run on exactly the tree of the tag.
With one, the package starts at once. Without one, `release.yml` calls
`prove.yml` and waits for it, a little over an hour.

A wrong yes would ship code that nobody tested. So each of these has to
hold, and whatever is not known is a no:

- The run tested the tree of the tag. The workflows are files of that tree,
  so the run used exactly the workflows of the release. The name of a
  workflow proves nothing: a branch can change what stands under it.
- It is a run by hand of `prove.yml`, of this repository, and each run on
  this tree that was not green ended before it. One that failed, or that was
  cancelled after a job of it had failed, ended before the green one began. So
  a red run after a green one is a no, and so is a run on this tree that still
  goes on. Start a second run only when the first one is over: one that waited
  behind a run that failed began too early, and is a no.
  `prove.yml` has no inputs, because the entry of a run does not say which
  ones it got.
- It is green, and somebody started it a day ago at most, because the runner
  images, Rust, and Xcode change. A repeat of the failed jobs keeps the good
  jobs of the first attempt, so it does not make the run younger.
- Each job of the list in `scripts/proof.sh` is green, on a runner of GitHub,
  and did the steps of its work (`scripts/ran.sh`). The test of `proof.sh`
  compares the jobs and the steps with the workflows.

Nobody can write the entry of a run. Who has write access can start a run,
repeat it, or delete it, and a deleted one means that every test runs at the
tag. The summary of `preflight` links the run that counts, for the person who
approves the package. It names each other run by hand on the same tree that was
not green, each job that was not green before a repeat, and each other green
run. Every search has other programs, and a green one can name some to read too.
So that person makes sure that somebody read what each of them named. The tests
of a release run itself are not in that list.

GitHub gives up on a question after 10 seconds. The script asks for the jobs one
time, in small pages, and asks again when no answer comes, three times at most.
A no with "GitHub did not list", "the API did not list", or "not every job of it
is in the answer" says nothing about the tests: cancel the release run, and
repeat all its jobs. A run of `prove.yml` that somebody cancelled at once can
have no job at all. On the tree of the tag it is a no each time, until somebody
deletes it.

The answer counts: with a yes no test runs at the tag (owner, 2026-12-31). When a
yes is not to be trusted:

1. Cancel the release run, when its package waits for the approval.
2. Delete each run that a yes can name. `./scripts/proof.sh <tag>` says "not
   proved" then.
3. Repeat all jobs of the release run ("Re-run all jobs"). Every test runs at the
   tag. "Re-run failed jobs" keeps the old answer.

For all releases, `COUNTS: "false"` in `release.yml` does the same: the summary
has the answer, and nothing is left out.

## Toolchain defaults in CI

- Runners: `macos-latest` (full Rust + Swift), `ubuntu-latest` (Rust only),
  `windows-latest` (Rust only). The `-latest` aliases track GitHub's newest
  stable image (`AGENTS.md` §8.2); `macos-latest` is macOS 26 arm64 today. The Swift wrapper scripts skip themselves on
  non-Darwin hosts, so `apps/macos` is exercised only on macOS while
  `core/*` is verified on every supported OS.
- Xcode and Swift: `latest-stable` (macOS job only).
- Rust: `stable` (every job).
- Temporary folders: on Windows the Tier 1 steps of `test.yml`
  (each compile and each run) set `TEMP` and `TMP` to `RUNNER_TEMP`, on
  the drive of the workspace. A test that opens a state database in a
  temporary folder costs 0.25 to 0.5 s on the system drive of the
  runner, against about 0.01 s on Ubuntu, and Tier 1 has a budget of
  300 s. On macOS the tests of the daemon get a volume in memory
  (`TMPDIR`), because most of their time was the disk of the runner: the
  writes of the state databases, and the flushes. When the runner makes no
  such volume, the job says so and uses its disk. Ubuntu, the other macOS
  job, and a contributor's machine keep the default, so the tests also meet
  a real disk. The volume holds up to 2 GiB of memory. Only the workflow makes this volume, and no script does.
- Flushes of the state database: the unit tests of the daemon make none
  (`synchronous = OFF` under `cfg(test)`). They live through no loss of
  power, and a process that ends loses nothing that it wrote. The tests
  under `core/daemon/tests/` and Tier E2E use the value of the product.
- Log lines of the tests: `scripts/rust/test.sh` runs the tests with
  `VAPOR_LOG_LEVEL=warning`, unless the variable is set. The tests of one
  run share one log file, and thousands of them waited for it.
- Time limits: the `test` job has 45 minutes, and so has each part of macOS and
  Windows. The Rust tests compile in a step of their own, and each
  step that runs Tier 1 has 10 minutes; the one of the Mac app compiles in
  that time too. The
  budget of 300 s is checked when the tests end, so it cannot stop a
  test that never ends; the limit of the step does.

## Pinned CI action versions

Every `uses:` is pinned to a commit SHA with a trailing `# vX.Y.Z` comment,
and the repository enforces `sha_pinning_required`:

- `actions/checkout` v7.0.1
- `maxim-lobanov/setup-xcode` v1.7.0
- `actions-rust-lang/setup-rust-toolchain` v1.17.0
- `actions/cache` v5.1.0 for Rust (`cargo`) and SwiftPM caches. Each
  of `lint.yml`, `test.yml`, and `build.yml` has its own word in the
  Rust key (`cargo-lint-`, and the same for `test` and `build`), the job
  `daemon (macos-latest)` has `cargo-daemon-and-crates-`, the two
  of Windows have `cargo-daemon-` and `cargo-others-`, and the last two workflows
  have one in the SwiftPM key (`spm-test-`, `spm-build-`), so they do not
  overwrite each other inside one release run. `lint` builds
  no Swift. The lint key also carries the cargo-deny version,
  because the cache holds that binary. The Rust keys follow
  `Cargo.lock`, and in `lint.yml`, `test.yml`, `soak.yml`, and
  `perf.yml` the root `Cargo.toml` too: it holds the profile of the
  debug and test builds. GitHub writes an entry
  one time for each key, so with the old key a changed profile would
  compile its crates again in every run. The SwiftPM key follows
  `apps/macos/Package.swift`. The `package` job of `release.yml` has
  no build cache: a job that signs builds from a clean tree.
- `actions/upload-artifact` v4.6.2 for the Tier E2E report, the soak
  and perf reports, the release packages, and the record of a pass of
  `test` and `build`
- `actions/download-artifact` v8.0.1 for the release packages in the
  `publish` job

## Tools installed with cargo

`lint.yml` installs `cargo-deny` (pinned in the workflow) with `cargo
install`, from crates.io, into `~/.cargo/bin`, which the Rust cache
keeps. It is a cargo subcommand, not an action, so the allowlist below
does not change. `./scripts/lint.sh` runs `cargo deny check` against
`deny.toml`: RustSec advisories and yanked crates, licenses, and crate
sources. A new advisory can turn lint red on a change that did not
touch a dependency; the fix is a dependency update, or an entry in
`deny.toml` `ignore` with the reason. The cargo-fuzz crate
(`tools/fuzz/libfuzzer/`) is outside the workspace and builds with a
copy of the workspace's `Cargo.lock`. Cargo resolves the crates that
only it adds (`libfuzzer-sys` and what it needs) at each run, and lint
checks their advisories, bans, and sources but not their licenses,
because the crate never ships.

## Action allowlist

The repository only runs allowlisted actions (`allowed_actions: selected`):
GitHub-owned actions (`actions/*`, `github/*`), the repository's own
reusable workflows, and these explicit third-party patterns:

- `maxim-lobanov/setup-xcode@*`
- `actions-rust-lang/setup-rust-toolchain@*`
- `Swatinem/rust-cache@*`, not referenced by any workflow directly;
  `setup-rust-toolchain` is a composite action whose `action.yml` uses
  it, and the policy is evaluated for every nested reference at
  *Set up job*, even though our call sites pass `cache: false` and the
  nested step never runs.

Marketplace "verified creators" are **not** allowed as a class; every
third-party action is listed by name.

**Add the allow rule before the workflow references the action.** An
action that is not on the list is refused by GitHub before the step
starts, with an error like *`owner/repo@sha` is not allowed because all
actions must be from a repository owned by neoxelox, a GitHub-owned
action, or match a pattern*. The workflow change cannot go green until
the setting has changed, so the order is: read the action's
`action.yml` for nested `uses:` lines, allow every pattern, SHA-pin the
`uses:` line, update the list above, then push. Removing an action
from the workflows should remove its pattern (and its nested ones)
too. Upgrading an action can change its nested references, so check
the diff of its `action.yml` on every bump.

Inspect and change the list:

```bash
gh api repos/neoxelox/vapor/actions/permissions/selected-actions
gh api -X PUT repos/neoxelox/vapor/actions/permissions/selected-actions --input - <<'EOF'
{"github_owned_allowed": true,
 "verified_allowed": false,
 "patterns_allowed": ["maxim-lobanov/setup-xcode@*",
                      "actions-rust-lang/setup-rust-toolchain@*",
                      "Swatinem/rust-cache@*"]}
EOF
```

The `PUT` replaces the whole list, so send every pattern each time.

## Dependency source defaults

- Rust crates: `crates.io` via Cargo
- Swift packages: SwiftPM package dependencies

`lint.yml`, `test.yml`, and `build.yml` run on pull requests and pushes to `main`, and also expose `workflow_call` so release automation can reuse the same gates. All three workflows fan out via a `strategy.matrix` over `macos-latest`, `ubuntu-latest`, and `windows-latest`; `fail-fast` is disabled so a Linux-only or Windows-only regression is visible even when macOS stays green. The macOS job runs both Rust and Swift; the Linux / Windows jobs run only the Rust workspace (the Swift wrappers detect a non-Darwin `uname -s` and exit cleanly).

Pull requests from forks do not start these workflows until a maintainer approves the run (repository setting *Approval for running fork pull request workflows from contributors* = **all external contributors**). Fork runs already get a read-only token and no secrets, but they still execute the PR's code on the runner, including `./scripts/e2e.sh --full`, which installs a real LaunchAgent; the approval step keeps that a deliberate act. Inspect or change it with `gh api repos/neoxelox/vapor/actions/permissions/fork-pr-contributor-approval`.

The files and the tag of a published release are locked (repository setting *Immutable releases*, on since 2026-12-11). Inspect it with `gh api repos/neoxelox/vapor/immutable-releases`, as an admin of the repository. `./scripts/release.sh` reads it at its start, because the token of a workflow cannot. What it means for a release: `docs/operations/release-process.md`, "Immutable releases".

`perf.yml` and `soak.yml` have no schedule and no PR trigger: `prove.yml` calls both through `workflow_call` for a release, and `workflow_dispatch` runs either by hand with a duration and a seed (`perf.yml` also with `rounds`, `soak.yml` with the `systems` to run on, `all`, `macos`, or `linux`, one `cell`, and the number and the time of the short machines).

`release.yml` runs on pushed tags matching `v*`. Preflight validates that the tag exactly matches `VERSION`, that the tagged commit is on `main` and is the release commit that the release pull request merged (`./scripts/version.sh check-release`), that `CHANGELOG.md` has the tag's section, that no line is left under `.changelogs/`, and that every published release still holds its installers (`./scripts/rollback.sh`, read only, with the workflow token); then it looks for a run of `prove.yml` on the tree of the tag, and calls that workflow when there is none ("A tag of a tree that was tested"). After that, `package (<platform>)` runs once per shipping platform, on that platform's runner and under its protected environment (`release-macos` in the matrix today; `release-windows` and `release-linux` exist with the same protection and join the matrix when those surfaces ship), and uploads its assets as the `release-<platform>` artifact (`Vapor-macos-arm64.pkg` on macOS, after the same install check as the `build` job); `./scripts/build.sh package` stays the source of truth. The `publish` job then downloads every platform's assets, writes one `Checksums.txt` over all of them, creates or updates the draft GitHub Release, and compares the files of the draft with `Checksums.txt` (`./scripts/rollback.sh --draft <tag>`, read only). A person publishes the draft. Preflight and `publish` run on `ubuntu-latest`: nothing in them is platform work.

The `main` ruleset (required checks, bypass policy, how to inspect and recreate it) is documented in `docs/ci/required-checks.md`.
