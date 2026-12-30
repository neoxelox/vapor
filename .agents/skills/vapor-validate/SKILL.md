---
name: vapor-validate
description: Runs Vapor's validation ladder (the checks and the compile of a commit, the tests and scenarios of the change by name, everything else on GitHub, and vm for changes to the Mac app or its install), explains which tier a change needs, and reads a red run. Use before committing any change under core/*, apps/*, or scripts/*, and whenever a script run fails and the failure needs classifying.
license: GPL-3.0-only
---

# Validate a change

## The order

Always the wrapper scripts, never the raw tools; they set `VAPOR_DIR`
(`./.vapor`), `VAPOR_ENV=dev`, and the other environment the suite
relies on.

```
./scripts/format.sh                    # applies rustfmt and swift-format
./scripts/lint.sh --changed            # clippy -D warnings, swift-format lint, format check, version sync
./scripts/test.sh --changed --no-run   # compiles the change with its tests, and runs none
./scripts/e2e.sh --only Sxx            # Tier E2E: real vapor + vapord, the scenarios of the change (see below)
./scripts/vm.sh                        # Tier VM: the installer and the app in a macOS virtual machine (see below)
```

Heavy jobs take turns on the machine, whatever checkout they come from
(`AGENTS.md` §8.4). `lint`, `test`, and the pre-commit hook are build
jobs. Two of them run next to a guest run (`vm.sh`), or three while no
guest run needs its lane and the machine has 8 GB of memory to give.
`e2e.sh` runs alone, but with `--provider gdrive`, or with `--only` and ten
scenarios at most, it is a build job. The
scripts take the locks for that.
`[heavy] waits for ...` is not a hang: another job runs, and the line
names it. Run a long one
in the background and do not start it again. Never start `cargo` or
`swift` by hand to get past the wait.

What runs where (owner, 2026-12-29):

- **Each commit** checks and compiles the parts that it changes, and runs
  no test. The pre-commit hook runs the second and the third command
  above, so with the hook installed do not run them by hand too. The line
  `the next commit changes ...` says what runs. A file that
  `scripts/parts.sh` cannot place checks everything.
- **As soon as the change compiles**, the pull request opens as a draft.
  GitHub runs every check, every test, and every scenario of Linux and
  Windows for it, next to the review (`vapor-pr`).
- **At "ready for review"** the Macs of GitHub run theirs. They are few, so
  no Mac works for a draft (owner, 2026-12-29).
- **Your machine** runs, by name, the tests and scenarios of the change that
  only a Mac shows, and never the full `./scripts/lint.sh`,
  `./scripts/test.sh`, or `./scripts/e2e.sh`. Quote the runs that you made in
  the pull request.

One test, or a few, by a part of their names. Read how many ran: a name
that no test has gives a green run of 0 tests.

```
./scripts/rust/test.sh run vapor-daemon -- <part of a name>
bash scripts/tests/<name>.sh
```

**Everything wider than that runs on GitHub**, on Linux and Windows machines
that nobody waits for. All tests of a crate never run on your machine: they
take minutes of its build lane, and GitHub runs them again for the pull request.
Push the branch, which needs no pull request, and then:

```
./scripts/try.sh --changed --scenarios S137        # a branch with no pull request yet
./scripts/try.sh --tests "<part of a name> <another one>" --rounds 5
./scripts/try.sh --tests "<part of a name>" --on windows
./scripts/try.sh --tests all --crates vapor-providers
./scripts/try.sh --all                             # a branch that holds more than one change
./scripts/try.sh --all --merge <commit>,<commit>   # `main` after the merge of these pull requests
./scripts/try.sh --scenarios all --rounds 15       # a rare red one
```

A draft runs all of that by itself. The script is for a branch with no pull
request, for more rounds, and for a run on code that must be red. `--changed` is
clippy, and every test of the crates and scripts that the branch changes, on
both systems at the same time. Your Mac compiles neither system, so a red
Windows shows here and not after a round of the pull request. A crate that only
uses a changed one compiles and does not run: the pull request tests it.
`NOTHING RAN` says that the branch has no test for that system.

It tests the branch as it is on GitHub, takes no turn on your machine, and
prints only what is red. A name that no test has and a named scenario that Linux
skips are red. Read how many tests ran on each system. What only a Mac shows stays on
your machine or in a guest: the watcher, volumes, and the app. The logs are
public, so it never runs with the Google Drive test account. One run at a time
for each change: the pull requests use the same machines.

`./scripts/test.sh --changed` runs the same tests on your machine. It is for a
red run on macOS that you look into, and for nothing else.

A commit that passes says that the change and every crate that uses it
compile, with their tests. It says nothing about a test.

With 8 cores or more, Rust, Swift, and the texts run side by side. The output
is one line for each, and the log of a part is
`.vapor/logs/<step>-<part>.log`. When a part fails, its log is in the
output, and the last line names it. On CI the script tests run in the
`lint` jobs, so a red `lint` can be a script test: its last line names the
file.

`format` first because `lint` fails on unformatted code. A green run from
before an edit proves nothing. A rebase is not an edit of yours: `vapor-pr` step 2 says what
runs after one.

## Which tier a change needs

| Change | Tiers |
|---|---|
| Docs only, `assets/locales` only | `./scripts/lint.sh docs`, the text checks of `lint`: the locale catalogs parse, the titles of the Mac app are in title case, and no tracked file holds an em dash |
| Tests only | the checks of the commit, and the tests that changed |
| Anything under `core/*` or `scripts/*` that a user could observe through the daemon or CLI, including startup, shutdown, IPC, schema, config and build changes to the shipping binaries | the above, and the scenarios of the change (`./scripts/e2e.sh --only Sxx`) |
| `apps/macos`, the packaging scripts, or the installer | the checks of the commit, the tests that changed, and `vm`; hand the owner the screenshots of the run and a list of what to judge, since an agent verifies behaviour and never the look |
| Performance-sensitive engine changes | the above plus `./scripts/perf.sh` (Tier 2, release gate; not a PR gate: the property tests at 4 000 cases each, one release-profile soak cell with the SLO checks, and the latency suite, which gates on a host only with `--budgets <class>`; `--only <groups>` runs a part of the suite for a second look) |
| Changes to the executor, reconcile, deletion, or conflict paths | the above plus a soak (`vapor-soak` skill); quote its report. When a kill of the daemon can cut the changed step, also the loop that kills it while a program saves (`tools/vm/workloads/drive_kills.py`, in a guest): it found faults that the soak and the reviews missed |

The long runs (`vm`, a soak, `perf`, a check with the Google Drive test
account) can start when the draft is open, next to CI and the review
(`vapor-pr` step 3).

## Tier 1 rules

- Budget: under 2 minutes locally, under 5 minutes on CI; the `test`
  workflow sets `VAPOR_TEST_MAX_SECONDS=300` and `scripts/test.sh` fails a
  slower green run. A change that blows the budget moves its slow tests
  to Tier 2, it does not raise the budget.
- Deterministic: no `thread::sleep` for timing assertions (inject a
  clock), no retry decorators, every integration test on its own
  `TempDir`, no network, never `~/.vapor`.
- A new test counts after you saw it fail: take the fix out one time.
  For a change that adds guards (on a deletion, an overwrite, a link, a
  hold), take out one guard at a time. A guard whose removal fails no
  test has no test. The limit of `AGENTS.md` §9.8 holds: never take out
  a guard that keeps a test away from the keychain, launchd, or a
  volume.
- What passes on a Mac and fails on Windows or Linux:
  `docs/architecture/testing-strategy.md`, "Passes on the Mac, fails on
  CI". Read it before the first push of a new test.
- CI builds the Mac app with the newest stable Xcode of the runner
  image, which can be older than yours: Swift 6.3.3 in December 2026,
  against 6.4 on a contributor's Mac. That compiler crashed on a method
  reference as the setter of a `Binding` and as an action of a view, so
  write a closure literal there. `MD_APPLE_SDK_ROOT` in the log of a
  macOS job names the Xcode.
- A flaky test blocks merging until fixed or removed; removing one needs
  an issue naming the invariant it covered.
- A script test under `scripts/tests/` that makes a git repository
  first drops git's hook variables (`GIT_DIR`, `GIT_INDEX_FILE`, and
  the others at the head of `scripts/tests/version.sh`). A git hook
  that starts the test sets them, and with them every git command of the
  test acts on the real repository.
- A script test is a list of cases that `scripts/tests/cases.sh` runs
  side by side, because a case starts tens of processes. A case is a
  function with a fixture of its own, and a new case goes into the
  list. A case that needs the state of another one builds that state
  in its own fixture.
- A test that reads a file outside its own crate, and a script test that
  reads a script, need a rule in `scripts/parts.sh`, or
  `./scripts/test.sh --changed` does not run the test for a change of the
  file. `scripts/tests/parts.sh` fails when one has none.
- A script test that starts hundreds of processes or more does not run
  on Windows (`scripts/test.sh` skips it there): the bash of Git for
  Windows can run the body of a `$( )` twice, each process is one more
  chance, and the test fails with no fault in the script. Name in
  `docs/ci/overview.md` what Windows then no longer checks.
- A script test sources `cases.sh` and calls `explain_failures` before
  its first step, so a command that ends the test is named with its
  status, its line, and the calls that led to it. A case leaves the
  error output of the script that it tests in its log, never in
  `/dev/null`.
- The scripts set `pipefail`, so the last command of a pipe reads to the
  end. `grep -q`, `head`, and an `exit` in `awk` stop early, and a
  command that still writes then fails with status 141, now and then.
  Read the output into a variable first, or skip the rest with a flag.
- Every `vapor … --json` command keeps an explicit shape test, and a
  new command or flag that changes the shell contract (exit code,
  stdout versus stderr) gets a case in `core/cli/tests/binary.rs`.
- A new `core/platform` trait ships its contract body run against the
  fake and the native implementation (`fs_watch/contract.rs` is the
  shape to copy).

## Tier E2E rules

- `./scripts/e2e.sh` is host-safe: everything lives under
  `.vapor/e2e/`, no service install, no app launch, no network.
- Never run `--full` locally: it installs a real LaunchAgent and is for
  disposable CI runners. The harness refuses it on a Mac that is not a
  virtual machine.
- On a contributor's Mac each scenario with the need `disk-image` or
  `disk` skips
  by name (owner, 2026-12-23). When the change touches what one of them
  proves, run it in a guest: `./scripts/vm.sh --e2e --only Sxx`. Report
  that run too.
- A change that adds e2e-observable behaviour adds a scenario under
  `tools/e2e/src/scenarios/` in the same change set, run once against
  the base commit (must fail) and once after (must pass). A green run
  of old scenarios proves non-regression, not the new feature.
- Every scenario ends with the tree oracle (local root equals cloud
  root) and log hygiene (no ERROR, only declared warnings, no failed
  intents); a change that makes either fail is a finding, not noise.
- `--only Sxx` runs one scenario; `--json` writes the report; a
  `KNOWN-GAP` line is an expected failure, a `FIXED?` line means a
  marker must be removed and makes the run red.
- The harness sets `VAPOR_THROTTLE_INPUTS=static` so a developer at
  the keyboard does not hold the daemon at `Throttled`.
- Details and the manual sandbox: the `vapor-e2e` skill.

## Tier VM rules

- `./scripts/vm.sh` needs a Mac with Apple silicon, macOS 27, and Tart
  with the guest image. When one is missing it says so and exits with
  2; report that as a blocker, and do not install Tart or pull the
  image unless the owner asked.
- The packaged app starts inside a guest only, or on a GitHub-hosted
  runner by `vm.yml`, and never on the host.
- The whole suite is for a change to the app or its install. A change
  in another place that adds or changes a scenario runs that scenario
  only (`--only Vxx`).
- A change that adds behaviour a user sees in the app or in the
  install adds a scenario under `tools/vm/src/scenarios/` in the same
  change set: it must fail before the change and pass after.
- A new control in a window gets an accessibility identifier in
  `apps/macos/Sources/VaporCore/AccessibilityID.swift`. A Tier 1 test
  fails when a scenario uses one that the app does not define.
- The run keeps screenshots and the report under
  `.vapor/vm/run-<id>/`. Look at the screenshots before reporting.
- Details and the manual guest: the `vapor-vm` skill.

## Reading a red run

- `format.sh check` diff: run `./scripts/format.sh` and re-run lint.
- `cargo deny` in lint: a missing tool is fixed with `cargo install
  cargo-deny --locked`, when the owner asked for it (`AGENTS.md`
  §10.1). `could not read Username for 'https://github.com'` is a
  network fault and no problem of a sign-in: run it again. An advisory
  turns every pull request and every commit hook red at once. It is
  fixed with a dependency update, in a small pull request of its own
  that merges first;
  an advisory that does not apply goes into `deny.toml` `ignore` with
  the reason, never silently. The check reads the advisory database
  from the network.
- A title found by lint: write it as the message says. When a short
  word is a part of a new verb, as in "Sign In", add the verb to the
  list in `scripts/titles.sh` that the message names.
- A full stop found by lint: a text of one sentence in the catalog has
  none at its end. The app puts it between sentences that it joins.
- An em dash found by lint: rewrite the sentence with a comma, a
  colon, or two sentences.
- Clippy: fix the lint, do not `allow` it; `#[allow]` needs a comment
  stating why the lint is wrong here.
- A failing test: read the assertion message and the test body before
  the code; the tests are the specification. If the test is wrong, say
  so in the commit.
- A run of Tier 1 that is red for its time budget only, with no failed
  test: compare the time of each test program with a green run. When the
  programs that the change does not touch are slower by the same factor,
  the runner was slow: rerun once. When only the touched one is slower,
  the change is the cause.
- A failing `timing_guardrail_*` test on a busy host is a timing
  event: rerun once; if it holds, treat it as a real slowdown. Never
  loosen its budget in the same change as a logic fix.
- A failing property test prints the minimal failing input under
  `Test failed` and saves it in a `proptest-regressions/` file next to
  the test; read the input, reproduce it as a plain test, and keep the
  regression file in the change.
- `version.sh check-sync`: `VERSION`, `[workspace.package] version` and
  every member's lockfile entry disagree; run `./scripts/version.sh sync`
  only as part of a release, otherwise fix the stray edit.
- e2e `FAIL Sxx`: the harness prints status, diagnostics, queue rows,
  and log tails for every daemon in the scenario and keeps the sandbox
  (`.vapor/e2e/run-<id>/Sxx/`); read that output, then use the
  `vapor-debug` skill on the preserved directory. `FIXED?` means a
  known-gap marker is stale: remove it in the same change.

## Evidence and report

- A command passed only when you ran it and saw the result. Quote the
  last line of each script you ran.
- If a step was skipped, say which and why. A red step is never
  summarised as "mostly green".
- Report each failure and whether the change caused it. A failure that
  is older than the change is still reported.
- Never change a test, loosen an assertion, raise a budget, or add an
  `#[allow]` to make an incorrect implementation pass.
- On CI, an infrastructure failure with no code signal (runner lost,
  network error, a timeout before the job started) is rerun once. A
  second failure is real. Never call a failure flaky without reading
  its log.
