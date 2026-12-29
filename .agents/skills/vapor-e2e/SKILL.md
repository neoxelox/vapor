---
name: vapor-e2e
description: Runs Vapor's Tier E2E verification (the real `vapor` and `vapord` binaries, black-box through the CLI, one disposable sandbox per scenario under the repo-local `.vapor/e2e/`) through the `tools/e2e` harness, as the scripted suite, a single scenario, or a manual sandbox with a live daemon; and adds a scenario for new behaviour. Use after a feature or fix that changes daemon- or CLI-observable behaviour, before its pull request opens; to watch a feature work or reproduce a bug in the real product; or when a scenario must be written or a known gap flipped. Runs on the host it is built on: macOS and Linux run the daemon scenarios, and Windows skips them until its native traits ship.
license: GPL-3.0-only
---

## What I do

I run Vapor's Tier E2E verification: the real `vapor` + `vapord`
binaries, driven only through the CLI, inside disposable sandboxes
under `<repo>/.vapor/e2e/`. The harness is the `vapor-e2e` crate in
`tools/e2e`; `./scripts/e2e.sh` builds it and forwards arguments.
Three modes:

1. **Scenario suite** (`./scripts/e2e.sh`): every scenario the host can
   run, one per core (three per core on a virtual Mac), each in its own sandbox,
   each ending with the
   tree oracle and the log-hygiene check. About the length of the
   slowest scenario, a little over a minute.
2. **One scenario** (`./scripts/e2e.sh --only S23`): the loop while
   implementing or fixing something.
3. **Manual sandbox** (`./scripts/e2e.sh --sandbox`): a provisioned,
   running daemon I can poke at.

Full process doc: `docs/development/e2e-verification.md`. Policy:
`AGENTS.md §9.8`. Catalog: `./scripts/e2e.sh --list`.

## When to use me

- After a feature or bug fix that changes behavior observable through
  the daemon or CLI: run the scenarios that the change adds or changes,
  by name, before the pull request opens. GitHub runs the whole suite
  for the pull request.
- While developing: run the one scenario that covers the change, or
  poke at a manual sandbox.
- Not needed for doc-only, UI-only, or test-only changes.

## Safety rules (absolute)

- Everything happens inside `<repo>/.vapor/e2e/`. Never touch
  `~/.vapor`. The harness points `HOME` at the sandbox for every
  process it starts, and a sandbox has its own secret scope, so a
  scenario cannot reach the real home or the real sign-in. A check
  against older binaries that the harness did not start has no such
  guard: never run one outside a sandbox.
- Never pass `--full` on a developer machine: it installs a real
  LaunchAgent (the `R01` round-trip) and is for disposable CI runners.
  It refuses on a Mac that is not a virtual machine, and when a
  `sh.arn.vapor.daemon` LaunchAgent exists.
- Never attach a disk image or change a volume on a contributor's Mac,
  also not by hand for a reproduction (owner, 2026-12-23). A scenario
  with `Need::DiskImage` skips there by name. Run it in a guest:
  `./scripts/vm.sh --e2e --only Sxx`. A new scenario that needs a disk
  image, a full disk, or a read-only disk declares `Need::DiskImage` and
  uses `diskimage::DiskImage`; nothing else is to do.
- Never open the macOS app or any packaged app.
- No network. The filesystem provider is the default; `--provider
  gdrive` is opt-in and needs credentials the owner provides.
- Stop what you started: `./scripts/e2e.sh --sandbox-stop` removes
  manual sandboxes and their daemons; `./scripts/clean.sh` does the
  same for all of `.vapor`.

## Mode 1 and 2: the suite and one scenario

```
./scripts/e2e.sh                     # build + all
./scripts/e2e.sh --skip-build        # reuse target/debug binaries
./scripts/e2e.sh --only S16,S23      # by id or name
./scripts/e2e.sh --keep              # keep sandboxes after a green run
./scripts/e2e.sh --json out.json     # machine-readable report
./scripts/e2e.sh --daemon vapord     # drive the shipped daemon binary
./scripts/e2e.sh --jobs 1            # one at a time
./scripts/vm.sh --e2e                # each scenario with a disk image, in a macOS guest
./scripts/vm.sh --e2e --only S95     # one of them
```

A failure that looks like a timeout gets its cause from the daemon log
before anybody runs it again. A pass alone (`--only Sxx --jobs 1`)
proves nothing: deadlines already grow with the job count, so a scenario
that fails only next to the others can have met a race in the product
(`AGENTS.md` §9.6). Prove the fix alone, and then three times together
with the others. After a fix that changes a rule, run the whole leg
again, not only the scenario of the change.

Read the verdict line per scenario: `PASS`, `FAIL`, `SKIP` (with the
need the host lacks), `KNOWN-GAP` (expected failure, marker names the
gap), `FIXED?` (a known-gap scenario passed; remove the marker in the
same change). The run is green only with zero `FAIL` and zero
`FIXED?`. The JSON report holds the same facts plus notes and
preserved sandbox paths.

On `FAIL` the harness prints status, diagnostics, queue rows, and log
tails for every daemon in the scenario and keeps the sandbox. Read
those first, then use the `vapor-debug` skill on the preserved
directory.

## Mode 3: manual sandbox

```
./scripts/e2e.sh --sandbox [--skip-build] [--daemon vapord]
```

Prints the layout, the daemon PID, and a cheat-sheet. Typical loop:

```
export VAPOR_DIR="<printed home path>"
vapor=target/debug/vapor

echo hi > "<printed local root>/demo.txt"    # feed the watcher
$vapor status --json                         # daemon state
$vapor diagnostics --json                    # why an intent is stuck
$vapor logs --tail 50                        # watch the pipeline react
$vapor pause / resume / reconcile
target/debug/vapor-e2e verify-trees "<local>" "<cloud>"   # tree oracle by hand
```

Finish with `./scripts/e2e.sh --sandbox-stop`.

## Writing a scenario

1. Pick the group file under `tools/e2e/src/scenarios/` (basics, sync,
   cli, structure, resilience, modes, service, drive) and add an entry to its
   `scenarios()` list: next free `Sxx` id, kebab-case name, one-line
   `proves` stating the invariant, `needs`, `expect`.
2. Write the body as `fn name(ctx: &mut Ctx) -> Result<(), Failure>`.
   Configure the scope (`ctx.configure_scope(&home)`), start a daemon
   (`ctx.start_daemon()`), make the change, wait with a `mark` +
   `converge_from(&mark, n, timeout)` or `settle(timeout)`, then
   assert on files with `ensure!`. Declare expected warnings
   (`ctx.allow_warning`), and opt out of the oracle only with a reason.
3. Run it alone (`--only Sxx`), then run it against the base commit:
   it must fail before your product change and pass after. The base has
   no such scenario, so run the product of the base with the harness of
   the head: in a worktree of the base commit, `git checkout <head> --
   tools/e2e`, then `./scripts/e2e.sh --only Sxx`. Where the new harness
   needs a type that the old product lacks, take that one file from the
   base, never the scenario. Read why it failed: only the message of the
   fault counts (`AGENTS.md` §9.8). Quote both runs in the report.
4. If the scenario documents behavior the product does not have yet,
   mark it `Expect::KnownGap("what is missing, in words")` and add the
   task to `docs/tasks/core.md`; never weaken the assertion.
5. Update the catalog table in `docs/development/e2e-verification.md`
   (mirror of `--list`).

Rules: observe only through product surfaces; bounded waits with named
conditions, no bare sleeps (`hold_for` proves that something stays
true); one behavior per scenario; own your setup.

Things the product does on purpose that a scenario must account for:

- A deletion of a synced file waits one settle window (3 s) only
  while the create half of a rename may still come: other local
  events are inside their quiet window, or a transfer that could be
  the new name is queued. Budget for it in waits.
- A decision (`vapor decisions list --json`) holds only its scope and
  never pauses the daemon: assert `run.state` stays `running` and
  `decisions` counts it; answer with `vapor decisions resolve`.
  While a sync root is missing or replaced the profile holds instead
  (`Error`, with a `root-missing` or `root-replaced` decision), and the
  daemon starts in `Error` when a local root is missing: use
  `start_daemon_in(&home, kind, false)` and wait for the state you
  mean.
- What Vapor removes on this device goes to `<home>/trash/<profile>/`;
  `vapor trash list --json` reads it. The cloud side of the filesystem
  provider is removed outright.
- Both roots carry a hidden `.vapor-root` marker; the tree oracle
  ignores it, a listing you assert on must too.
- A folder with the name of build output (`out`, `build`, `dist`) is
  ignored by default, so do not use one as test data.
- `vapor status --json` is one moment. Wait for a count, never read it
  one time.
- The daemon makes the cloud root on a worker, a second or two after
  its start.
- The filesystem provider's feed is a watcher on the cloud root, and
  the daemon reads it each second: a cloud-side change is seen within
  a second or two.

## Known limits (today)

- The default run uses the filesystem provider. `./scripts/e2e.sh
  --provider gdrive` runs the Google Drive scenarios against the
  dedicated test account, each run in a cloud folder of its own.
  `--drive-check` says if the sign-in is still good, and
  `--drive-sign-in` renews it (it ends each week). Never in CI. When
  such a run fails on its waits, measure the network first
  (`--drive-check`, and `networkQuality` on macOS), then run the failed
  scenario alone. A scenario that is red on a network that works is a
  finding.
- Windows: the harness builds and runs `S01` on its CI job; daemon
  scenarios skip until the native traits ship. Linux runs them.
- A scenario that needs a volume that folds case skips by name on one
  that does not.
- Long runs, random fault injection, and the no-loss model checker are
  the soak tier's job, not this one's.
