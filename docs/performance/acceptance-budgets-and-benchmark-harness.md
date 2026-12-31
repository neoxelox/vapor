# Acceptance Budgets and Benchmark Harness

## Scope

Define measurable performance and reliability targets with explicit pass/fail thresholds.
All thresholds below are initial SLOs and are intended to tighten as benchmark coverage matures.

Each threshold carries its state, so nobody reads a target as a
measured fact:

- **gated**: `scripts/perf.sh` asserts it, and a release does not ship
  without it. The row names what gates it: the soak cell of the gate,
  or a figure of the latency suite by its id.
- **tested**: a test asserts the rule in a constructed case (Tier 1,
  or the e2e scenario the row names); no release run measures it under
  the soak workload.
- **not measured**: a target with no tool behind it yet
  (`docs/tasks/core.md`).

A target and a budget are two numbers. A target is what the product
must stay under on any device, and the tables below state it. A budget
is what one class of host measured for a figure, plus a margin, and it
is what the gate checks. A build that gets slower fails its budget long
before it reaches a target. A measured figure that is worse than its
target is a finding, with a task in `docs/tasks/core.md`.

## Scenario SLO thresholds

### SLO-1 Idle impact budget (10 minute idle window)

| Threshold | State |
|---|---|
| Daemon CPU average <= 1.0% | gated: `idle-10k-cpu-avg`, and `quiet-cpu-avg` |
| Daemon CPU p95 <= 3.0% | gated: `idle-10k-cpu-p95`, and `quiet-cpu-p95` |
| Disk read+write throughput p95 <= 1.5 MB/s | gated: `idle-10k-disk-p95`, and the average `quiet-disk-minute` in KiB for each minute |
| Throttle state stays out of `Suspended` for >= 99% of sampled intervals | gated: `idle-suspended` |

The `idle-10k` figures and `idle-suspended` are one window of ten
minutes after the 10 000-file fixture, read each second, with the
daemon on the throttle inputs of the host: the window of the target.
The `quiet` figures read the same daemon in the 20-second `quiet`
phases of the soak cell, after churn.

### SLO-2 Load protection

| Threshold | State |
|---|---|
| Daemon CPU average <= 5.0% across the cell, throttle walk included | gated: soak cell |
| Daemon CPU p95 <= 12.0% | gated: `cell-cpu-p95` |
| Work outside `Idle` stays inside the caps of the state: one planner, one hash worker, one upload, and one download in `Throttled` | tested |
| The daemon uses well under half a core while a transfer waits for bandwidth | tested (e2e S59) |
| p95 intent-to-queued latency <= 2.0 seconds | gated: `queued-p95`, one change at a time on an idle daemon; under load, not measured |

### SLO-3 Storm backpressure and bounded memory

| Threshold | State |
|---|---|
| Event/intent bookkeeping stays bounded (global pending path entries <= 20_000, per-subtree pending entries <= 5_000 before coalesce/reconcile deferral) | tested |
| Daemon RSS p95 <= 350 MB | gated: soak cell, `sync-10k-rss` for a sync of 10 000 files, and S352 of Tier E2E for the ignore files of 300 projects (at most 150 MiB) |
| The memory of the daemon does not grow with the time that it runs: the last quarter of a run holds at most 10% and 4 MiB more than the second one, or 48 MiB in a `bulk` run on a host that is too slow for that comparison | gated: the `pull-only-bulk` cell of `soak.yml` (`memory-growth`). The other cells kill the daemon, and a new one starts with fresh memory |
| No DB, hash, or network work in the callback path | tested (the `timing_guardrail_*` tests) |
| After pressure clears, pending intents converge to < 500 within 15 minutes | gated: `storm-drained`, for a storm of 6 000 files on an idle daemon |

`storm-drained` times a storm of 6 000 files in 60 folders, from its
last write until the queue is empty, which is stricter than fewer
than 500. The storm compacts into scans of its folders, but it reaches
neither the global cap of 20 000 pending paths nor a throttle state
other than `Idle`.

### SLO-4 Network degradation and rate-limit resilience

| Threshold | State |
|---|---|
| Retry backoff is exponential with jitter, at most 15 minutes, and a provider `Retry-After` is honoured even when longer | tested |
| On a 429/5xx burst, uploads, downloads, and planner probes narrow to one each within 10 seconds | tested |
| After network recovery, the failed-attempt rate falls below 5% within 10 minutes | gated: the Google Drive soak cell of `./scripts/release.sh` |

The Google Drive soak cell cuts the route of its daemon to Google
Drive for 60 to 300 s (the `network-cut` fault). The daemon logs each
attempt that reached no server, met a rate limit, or met a server
error, and the driver counts the attempts of each minute after the
route comes back. In the tenth minute, fewer than 5% of them may fail.
More is a `failed-attempts` violation, and a cut that the daemon never
saw is a violation too; either one fails the gate
(`docs/development/soak-testing.md`, "Google Drive mode"). The cell
runs on the maintainer's Mac and never in CI. The `filesystem`
provider has no network to recover.

### SLO-5 Crash/restart durability and replay

| Threshold | State |
|---|---|
| A crash loses zero persisted intents, and every injected crash is followed by a phase that converges with no oracle violation | gated: soak cell |
| Every phase of the cell converges inside its deadline | gated: soak cell |
| Replay begins within 30 seconds after daemon restart | gated: `replay-begins` |
| On an idle device, replay of 10_000 queued intents reaches >= 95% completion within 5 minutes | gated: `replay-95` |

## SLO applicability under user resource ceilings

SLO-1 through SLO-5 above are measured against default `resourceLimits` (`cpuPercent: 15`, `memoryPercent: 10`, `bandwidthPercent: 25`) with `idleBoost` enabled at defaults. User-configurable ceilings do not relax these SLOs; they tighten the throttle controller's admission envelope so Vapor stays inside its budget at all times.

- **Lowered ceilings.** When a user lowers `resourceLimits.*Percent` below defaults, the SLO thresholds still apply as stated. The daemon then takes workers away earlier, and goes to `Throttled` earlier, at a lower CPU share of its own; a lower bandwidth share is a lower rate. That keeps the daemon inside the SLO envelope by construction. A ceiling never gives `Suspended`: only critical thermal pressure does. A test case at `resourceLimits.cpuPercent = 5` must still pass SLO-1 idle CPU p95 `<= 3.0%` and SLO-2 active CPU p95 `<= 12.0%`.
- **Raised ceilings.** User values above defaults are allowed but never relax the throttle controller's decision points; SLO thresholds still apply because the throttle controller remains the binding constraint at the SLO-level workload mix.
- **Idle-boost engaged.** Under an active idle boost, CPU/memory/bandwidth may transiently approach `boost*Percent` while the machine is genuinely idle. SLOs are evaluated over representative workload windows that explicitly include idle-boost-eligible periods; boost-driven transient headroom consumption does not count as an SLO violation as long as the state of the host (every throttle input except the daemon's own CPU) is `Idle` and all idle-boost gating conditions hold.
- **A first sync at full speed.** A first sync uses the CPU and the bandwidth of the idle boost from its start, also with a user at the device. The memory ceiling stays the base. The same limits hold as for an engaged idle boost.
- **Profile overrides.** Effective daemon ceilings resolve by MIN-lowering across global and enabled-profile values (see `docs/architecture/data-flow.md`). SLO runs must cover representative profile configurations: global-only, single profile with override, and two profiles with divergent overrides.

The resource-ceiling integration tests (`core/daemon/tests/resource_ceilings.rs`) cover the cross-product `{default, cpuPercent=5, memoryPercent=5}` x `{idle, active, storm}` x `{boost-enabled, boost-disabled}` x `{global-only, profile-override-lowered}`. Each cell runs the composed daemon with scripted inputs and a manual clock, and asserts the ceilings that hold, the idle-boost state, the throttle state, the worker caps, and the cache trim; the work reaches the cloud, and no state stops sync. The measured SLO figures above stay with the soak cell of the release gate.

- **Storm.** A storm is a burst of 120 queued files with the daemon's own CPU (20%) and memory (2.5 GiB of 16 GiB) over both base ceilings. Storm handling reads the throttle state and no ceiling, and the ceilings read nothing of a storm, so a burst reaches a ceiling only through the CPU and the memory that the daemon measures for itself. The storm cell starts under load: the burst is the first sample.
- **Cells that run.** Global: default with every workload (boost on; boost off for idle and storm), `cpuPercent=5` with idle and storm (boost off), `memoryPercent=5` with idle (boost on and off). Profile-lowered: `cpuPercent=5`, `memoryPercent=5`, and `idleBoost.enabled=false` in the profile, each on an idle device and equal to the same value written globally.
- **Cells past the cross-product.** Four cells test where the CPU thresholds and boost meet, with the default budget. The daemon at 40% with other load at 5% and boost on: the state stays `Idle` and the ceiling stays at 50% at every sample. Other load at 25% with the daemon at its ceiling of 15% and boost off: the state is `Idle`, because the 35% and 60% thresholds read the CPU load outside Vapor, and no worker is taken. The daemon at 60% with boost on: `Throttled` at the boosted ceiling of 50%, and boost stays. From there, a user who comes back snaps the ceilings to base in the same tick.
- **Active repeats.** Boost engages only when the host is `Idle`, and a user at the device gives `Throttled`, so the boost setting changes nothing there. The `Throttled` tier is one worker of each kind and a lower CPU ceiling only lowers caps, so `cpuPercent=5` repeats the default. The cache trim does not read the throttle state, so `memoryPercent=5` repeats the idle cell.
- **Boost repeats.** An active boost replaces the base ceilings with the boost ceilings, which a lower base does not change, so `cpuPercent=5` and `memoryPercent=5` with boost on repeat the default cell. The one exception runs: `memoryPercent=5` on an idle device, where the trim of the base comes back under the boost.
- **Lowered memory with a storm repeats** the default storm: 2.5 GiB is over both the 10% and the 5% share.
- **Profile repeats.** A profile value is MIN-lowered into the one budget of the daemon, so a profile cell equals the global cell with the same resolved values. One cell for each value that changes what is held proves that the daemon takes it from the profile.

## Benchmark scenarios

- Idle machine with low event throughput.
- Active coding workload with frequent small file writes.
- Event storm burst with thousands of path updates.
- Network degradation and API rate-limit responses.
- Restart during pending queue replay.

## Harness expectations

- Deterministic fixture generation for each scenario.
- Scripted execution for local and CI use.
- Metrics artifact output per run with scenario-level summaries.
- Threshold-based pass/fail evaluation against this document.
- Current Rust micro-regression coverage includes callback burst, debounce tick, and scheduler superseding hot-path guards inside the daemon test suite.
- Current Rust stress coverage also exercises large per-subtree caps, large global caps, and multi-subtree deferred-storm markers so bounded in-memory behavior stays regression-tested.

## Release gate (Tier 2)

`scripts/perf.sh` runs three parts, all against the release profile:

1. The property tests at 4 000 cases each (`testing-strategy.md`).
2. One soak cell.
3. The latency suite: what a user waits for.

A red part makes the gate red. The gate is a release gate and runs on
demand. It is never a PR gate and has no schedule.

`perf.yml` has one more leg, the `fuzz` job: `./scripts/fuzz.sh` runs
each parser's fuzz target under libFuzzer for five minutes, on a Linux
runner next to the macOS job, so its load moves no figure of this
document. A fault in a parser makes the gate red too
(`docs/architecture/testing-strategy.md`, Fuzz tests).

### Where it runs at a release

`release.yml` calls `perf.yml`, which runs `./scripts/perf.sh` on a
GitHub-hosted `macos-latest` runner. That run is the gate of a
release. `./scripts/release.sh`, which runs on the maintainer's Mac,
does not run the perf gate. Its first leg is the Google Drive cases of
the latency suite (`./scripts/perf.sh --provider gdrive`, "The cases"),
which `perf.yml` never runs, with the budgets of the class
`maintainer-mac-gdrive`.

A budget belongs to one class of host, so each entry of the `perf.yml`
matrix names its class, and `perf.sh` takes it as `--budgets <class>`.
The runner is the class `github-macos-arm64`. A run with no
`--budgets` prints every figure, gates no latency figure, and says so
in one line. That is what a contributor's Mac does: it has no measured
budgets, and the budgets of the runner would be loose on a faster Mac
and say nothing there. The soak cell checks its targets on every host.

The supervisor case installs a real service, so it runs only where
`perf.yml` asks for it with `--supervisor`, on a GitHub-hosted runner,
which is thrown away after the job. `perf.sh` and the tool refuse that
flag before anything runs unless `GITHUB_ACTIONS` is `true` and
`RUNNER_ENVIRONMENT` is `github-hosted`, so the case never runs on a
contributor's machine or on a self-hosted runner. A signal that ends
the tool during the case leaves its two jobs on the runner, which is
thrown away all the same.

One run of the gate on the runner takes about 45 minutes: 3 for the
property tests, 15 for the soak cell, 2 for the build of the tool,
and about 24 for the latency suite, ten of them the idle window. A run
that measures budgets runs the soak cell and the latency suite once
for each round: about two hours for three rounds. The `fuzz` job runs
at the same time and takes less: the build, then twenty minutes of
libFuzzer.

### The soak cell

`./scripts/soak.sh --release --mode two-way --load steady --faults
crash --throttle walk`, twelve minutes by default
(`VAPOR_PERF_SOAK_DURATION` overrides). The `steady` load is the
`mixed` load with no storm and no folder operation: the budgets of the
cell were measured with its stream of operations, and a Tier 1 test
keeps that stream as it was. `perf.sh` asserts on its report:

- zero oracle violations (nothing lost, nothing invented, both trees
  converged after every phase);
- every phase converged inside its deadline and every injected crash
  was followed by a clean phase (SLO-5);
- daemon RSS p95 under 350 MB (SLO-3);
- daemon CPU average under 5% across the cell, throttle walk included
  (SLO-2).

Those five checks are targets, the same on every host. The latency
suite reads four more figures from the same report and checks them
against measured budgets: `cell-cpu-p95`, `quiet-cpu-avg`,
`quiet-cpu-p95`, and `quiet-disk-minute`. The soak driver, its model, and
how to read its report are in `docs/development/soak-testing.md`.

`quiet-disk-minute` is what the daemon reads from and writes to the disk
in one minute with nothing to sync, as an average over a phase of 125
seconds. A daemon writes its statistics once at the start of a minute that
follows one with work, about 48 KiB. A phase of that length holds the start
of a minute at least two times, so the second in which it begins does not
decide the figure. What the daemon wrote before the phase still flows to the
disk in it, so the figure moves a lot: 36 soak cells on macOS runners had
0 to 563 KiB in a minute of their quiet phases (2026-12-30). The margin of the
budget is therefore 800 KiB at least. The largest reading of one second is
printed next to it and judges nothing. A daemon that writes all the time is
over the budget, also with one such write each two seconds.

## The latency suite

`vapor-soak perf` (`tools/soak/src/perf/`) starts the real `vapord` in
a sandbox under `.vapor/e2e/` and drives it through `vapor`, as a user
does. The daemon has what a user's daemon has: the default settings,
the default log level, the `filesystem` provider (Google Drive in the
`drive-changes` group), and a link that it measures. Only its throttle inputs come from a file
(`VAPOR_THROTTLE_INPUTS=file:`), so a run is not shaped by who types on
the host. "A user at the device" is that file saying so. The one
exception is the idle window of the `ten-thousand` group, which reads
the inputs of the host on purpose: it is where a daemon that suspends
itself on a normal host shows.

### How a case is timed

A case makes a change and looks at the other folder every 20
milliseconds. Its sample is the time from the moment the change is
complete to the moment the other folder holds exactly that change.

- A light case runs seven times. A heavy case, which costs tens of
  seconds or gigabytes, runs three times.
- The figure of a case is the median of its samples. One slow sample
  does not move it, and a slower build moves every sample.
- A few figures are not a median of samples, and the table of cases
  names each one: the first save next to a storm is one sample,
  `queued-p95` is a 95th percentile, `sync-10k-rss` a maximum, the
  windows of 90 seconds and of ten minutes an average, a 95th
  percentile, or a share of readings taken each second, and the
  adapter figures the median of five batches of 200 uploads.
- A sample that does not arrive in 180 seconds fails its group. The
  other groups still run, and the run is red.
- Nothing runs a second time. A run that is red stays red.
- A sample that is three times worse than the median of its case gets
  a `NOTE` line in the output and in the report. It fails nothing: the
  median is the figure so that one slow sample does not fail a build.
  It is still something a user met, so a reader looks at it.

The daemon log of every sandbox outlives it in
`.vapor/e2e/perf-last-logs/`, and in the artifact of `perf.yml`, so a
figure over its budget can be read against the log of the daemon that
gave it.

### The cases

| Group | Cases |
|---|---|
| `changes` | One change at a time, each direction: a new 300-byte file, an edit, a new 5 MB file, a rename, a deletion (`new-file-*`, `edit-*`, `file-5mb-*`, `rename-*`, `delete-*`). The time from a change on this device to its row in the durable queue (`queued-p95`). A new file with a user at the device (`in-use-new-file-*`). 20 changes on each side during a pause, from the resume, and while the daemon was stopped, from its start (`catch-up-pause`, `catch-up-stop`). A kill: the tool starts the daemon at once, and the figures are the time to `running` and to one synced change of each side (`restart-running`, `restart-first-sync`). A daemon with two open questions and nothing to sync, over 90 seconds: a name that is a file here and a folder in the cloud, and a conflict (`question-cpu`, `question-rss-growth`). |
| `bulk` | A save next to a folder that a tool rewrites twice a second, 300 files at a time: the first save, and the median of the seven after it (`busy-neighbour-first`, `busy-neighbour-save`). A burst of 1 500 small files, from its last write (`burst-first`, `burst-last`). 6 000 files of 100 bytes, from the last write, and the time until the queue is empty (`small-files-rate`, `storm-drained`). The CPU of the daemon during that burst, from its first write until the last file is in the cloud folder, as a share of the whole host (`small-files-cpu`): a faster burst that costs more CPU shows here. It has no budget in a class until runs of that class measured it. The last write is when the user who made a burst starts to wait; a file that reaches the cloud folder before it gets a `NOTE` line. One file of 256 MiB each way (`large-file-up`, `large-file-down`). The three figures that follow the runner's disk are also set against a probe of the host taken just before each sample (see "A busy runner or a slower build"): `small-files-ratio`, `storm-drained-ratio`, `large-file-down-ratio`. |
| `ten-thousand` | 10 000 files of 1 KiB wait in the durable queue when the daemon is killed, three times, each time with a daemon that never ran before. From the next start: the first file that moves, 9 500 files in the cloud folder, all of them, and the most memory the daemon held (`replay-begins`, `replay-95`, `sync-10k`, `sync-10k-rss`). Then ten minutes idle on the throttle inputs of the host (`idle-10k-cpu-avg`, `idle-10k-cpu-p95`, `idle-10k-disk-p95`, `idle-suspended`). |
| `remote-apply` | 8 000 new files in the cloud folder, three times, each batch put there whole by one rename. The time of a batch, and the time of its last quarter against its second quarter, which is 1 when the cost of a file does not grow with the number of files (`remote-apply-8k`, `remote-apply-growth`). The two quarters run on the same host in the same half minute, and the wait before the first file is in neither. |
| `drive-changes` | Only with `--provider gdrive`, and then alone: the cloud folder is a folder of the Google Drive test account, and the daemon has the sign-in of that account. One change at a time, each direction, seven times: a new 300-byte file, an edit, a new 5 MB file, a rename, a deletion (`drive-new-file-*`, `drive-edit-*`, `drive-file-5mb-*`, `drive-rename-*`, `drive-delete-*`). A change in Google Drive is timed from the answer to the request that made it. The tool looks at Google Drive every 500 ms and not every 20, as each look costs requests of the shared account. Before the daemon starts, the tool measures the link with a small file and one of 5 MB, three times up and down, and puts both speeds into the report. Under 60 Mbit/s in one direction no case starts, and the run fails with that reason: a 5 MB file would then tell how slow the link is and nothing about the build. `./scripts/release.sh` gates the figures with the budgets of `maintainer-mac-gdrive`, and a figure over its budget names the rate-limited answers of its run; a case that fails fails the run. |
| `adapter` | In the tool's own process: 200 uploads of 1 KiB through `FilesystemProvider`, against the same bytes written under a temporary name, flushed to the drive, and renamed (`adapter-upload`, `adapter-overhead`). |
| `supervisor` | On a GitHub-hosted runner only. `vapor service install` registers the daemon and its supervisor with the service manager, and the daemon is killed three times. The figure is the time from the kill to a new daemon that answers as running (`supervisor-restart`). The crash history is cleared between kills, so each one is a first crash. After a restart the supervisor looks again soon, so a daemon that crashes again is seen then: the first kill after the install takes about 10 s, the two after it about 7.5 s. |

Each group has a sandbox and a daemon of its own. Every group that
syncs must pass the tree oracle: a figure of a run that left the two
folders apart is no figure. The `changes` group passes it before it
opens its two questions, which hold a file apart on purpose.

A file of megabytes reaches the cloud folder complete: the tool writes
it outside both roots and renames it into place, as a cloud shows an
object when its upload ended. On this device the tool writes a file in
place, as a program that saves it does.

### A busy runner or a slower build

The suite measures the host too, with no daemon in the path:

- `host-timer-delay`: how late a 20 ms sleep of the tool ends, at the
  95th percentile of every poll of the run. A host whose CPUs are
  taken wakes the tool late, and the daemon with it.
- `host-fsync`: the time of a 4 KiB write with a flush to the drive,
  taken between the samples. Every transfer ends with that flush.
- `host-disk-write`: the rate of a 128 MiB write with a flush, taken
  just before each large download.
- `host-file-create`: the rate at which the tool writes 1 000 files of
  100 bytes in one folder and then flushes the drive once, taken just
  before each burst of 6 000 small files.

The two probes of the disk flush the drive before they start their
clock, so a probe does not pay for what the case before it left in the
cache of the drive.

The last two also make the ratio figures. A figure that follows the
disk of the runner is set against the probe taken next to it:
`large-file-down-ratio` is the download rate over the write rate of
the disk, `small-files-ratio` the rate of the burst over the rate of
the probe, and `storm-drained-ratio` the time to empty the queue over
the time the probe would take for 6 000 files. A runner whose disk is
slow for a while moves both sides of a ratio, so a ratio keeps
catching a build that got slower there.

A ratio adds to its figure and does not replace it: both are gated. A
ratio can miss what its figure catches. When the daemon still writes
while the probe runs, the probe reads slow and the ratio looks better;
and a probe that reads fast on a disk that is busy again for the case
makes the ratio look worse, with every control in range.

A host control fails no run. It says what a failure means:

| Verdict | When | Exit code |
|---|---|---|
| every figure is inside its budget | no figure is over its budget | 0 |
| the build is slower | a figure is over its budget, and every control is in its range | 1 |
| the host was busy: no verdict on the build | a figure is over its budget, and a control is out of its range | 4 |
| a group failed | a sample did not arrive in time, or the trees differ | 1 |
| the host is of another class: no verdict | the host has another count of CPUs than the hosts that measured the budgets; the gate stops before it measures anything | 4 |

The controls tell a host that starves the tool, or one whose drive
got slow. A host with some load from other programs can slow a
case and move neither control. That is one more reason why a budget
belongs to the runner that measured it, and why a contributor's Mac
gates nothing.

The ranges of the controls belong to a class too. The runner runs a
job as a background process: a 20 ms sleep ends about 80 ms late at
the median and 154 ms late at the 95th percentile, where a Mac at a
desk reads 5 ms and 10 ms. The daemon of an install is a background
process as well (`ProcessType` `Background` in its LaunchAgent), so the
figures of the runner are close to what an install gives. A sample on
the runner is exact to about a tenth of a second.

A run with no verdict is still red. Run the gate one more time; a
second failure is real. `./scripts/perf.sh --only <groups>` runs a part
of the suite alone, for a second look at one case; that run is not the
gate.

## Budgets

### They are data

`tools/soak/src/perf/budgets.json` holds, for each class of host, the
figures that runs on that host measured, each with the run that it came
from. It also holds the rule that makes a limit from them, and the
targets of the tables above. It holds no limit, and the code holds no
number: the tool computes each limit when it runs. A budget cannot be a
number that somebody assumed, and a Tier 1 test reads the file.

### The rule

A run that measures budgets gives one figure for each round. For a
figure where lower is better:

    budget = worst round + margin
    margin = the largest of: the spread of the rounds,
                             25% of the worst round,
                             the floor of the unit

A rate, where higher is better, is judged as the time it takes for one
unit (one file, one MiB): the rule runs on those times, and the budget
is the rate of the time limit. So a rate two times as bad is a time
two times as long, and a wide spread never brings the budget of a rate
to zero. No rate unit has a floor.

- **The spread** (the highest round minus the lowest) is what the
  runner itself moved the figure by, between rounds and between
  runners.
- **25%** is the margin of a figure that did not move. Most latencies
  here are set by timers of the daemon, and their rounds agree to a
  few hundredths of a second. Three runs cannot show every runner,
  so a quarter stands for the runners that were not seen. The gate has
  to catch a figure that got twice as bad, and a quarter leaves that
  far outside the budget.
- **The floor** is the smallest step that a unit can tell: 0.25 s (one
  debounce tick of the daemon), 0.5 points of a percentage (a share
  of CPU, a share of time in a state), 8 MiB of memory,
  1 ms, 16 KiB/s, 0.1 of a ratio. It keeps a figure near zero from a
  budget near zero.

A budget is never over the target of its figure. Where the rule gives
more than the target of a row above, the target is the budget, and the
table says "the target". So a figure that gates a row never passes
with that row broken.

A budget that the spread set, and that is over 1.8 times the median
(for a rate: a time for one unit over 1.8 times the median one),
cannot catch a figure that got twice as bad. The table marks such a
figure "noisy". The answer to a noisy figure is a better measurement,
never a wider rule.

### The budgets of `github-macos-arm64`

The class is the GitHub-hosted `macos-latest` runner: the macOS 26
image, Apple silicon, 3 CPUs. The table is what `vapor-soak
perf-budgets github-macos-arm64` prints from the file.

The file holds the count of CPUs of the class. A runner of the same
name can come with another machine: one measuring run on 2026-12-05
got 5 CPUs and 14 GiB, with a disk two times as fast, and its figures
that follow the disk were up to two times as fast. A gate on a host
with another count gives no verdict and stops before it measures
anything (`perf.sh` asks `vapor-soak perf-host <class>` first), and
`perf-adopt` refuses the report of such a host. Start the gate again
to get a runner of the class.

| Figure | What it measures | Runs | Rounds | Median | Worst | Margin | Budget |
|---|---|---|---|---|---|---|---|
| `new-file-up` | a new small file, this device to the cloud folder | 7 | 21 | 1.46 s | 1.58 s | 0.40 s | at most 1.98 s |
| `new-file-down` | a new small file, the cloud folder to this device | 2 | 6 | 1.99 s | 2.11 s | 0.53 s | at most 2.64 s |
| `edit-up` | an edit of a small file, this device to the cloud folder | 7 | 21 | 1.43 s | 1.54 s | 0.39 s | at most 1.93 s |
| `edit-down` | an edit of a small file, the cloud folder to this device | 2 | 6 | 2.03 s | 2.11 s | 0.53 s | at most 2.63 s |
| `file-5mb-up` | a new 5 MB file, this device to the cloud folder | 7 | 21 | 1.33 s | 1.42 s | 0.35 s | at most 1.77 s |
| `file-5mb-down` | a new 5 MB file, the cloud folder to this device | 2 | 6 | 2.03 s | 2.05 s | 0.51 s | at most 2.57 s |
| `rename-up` | a rename, this device to the cloud folder | 7 | 21 | 1.46 s | 1.54 s | 0.38 s | at most 1.92 s |
| `rename-down` | a rename, the cloud folder to this device | 2 | 6 | 8.74 s | 8.85 s | 2.21 s | at most 11.1 s |
| `delete-up` | a deletion, this device to the cloud folder | 7 | 21 | 1.46 s | 1.54 s | 0.39 s | at most 1.93 s |
| `delete-down` | a deletion, the cloud folder to this device | 2 | 6 | 8.81 s | 8.90 s | 2.23 s | at most 11.1 s |
| `queued-p95` | a change on this device to its row in the durable queue, 95th percentile | 7 | 21 | 1.63 s | 1.71 s | 0.43 s | at most 2.00 s (the target) |
| `in-use-new-file-up` | a new small file with a user at the device, to the cloud folder | 7 | 21 | 1.45 s | 1.57 s | 0.39 s | at most 1.96 s |
| `in-use-new-file-down` | a new small file with a user at the device, from the cloud folder | 2 | 6 | 1.99 s | 2.08 s | 0.52 s | at most 2.60 s |
| `catch-up-pause` | 40 changes on both sides during a pause, from the resume | 2 | 6 | 1.43 s | 1.58 s | 0.40 s | at most 1.98 s |
| `catch-up-stop` | 40 changes on both sides while the daemon was stopped, from its start | 7 | 21 | 2.34 s | 2.39 s | 0.60 s | at most 2.99 s |
| `restart-running` | a killed daemon answers as running again, from its start | 7 | 21 | 0.14 s | 0.19 s | 0.25 s | at most 0.44 s |
| `restart-first-sync` | a change on each side while the daemon was dead, from its start | 7 | 21 | 1.54 s | 1.60 s | 0.40 s | at most 2.00 s |
| `question-cpu` | CPU of a daemon with two open questions and nothing to sync, average | 7 | 21 | 0.19 % | 0.23 % | 0.50 % | at most 0.73 % |
| `question-rss-growth` | growth of its resident memory over that window | 7 | 21 | 0.02 MiB | 0.05 MiB | 8.00 MiB | at most 8.05 MiB |
| `busy-neighbour-first` | the first save next to a folder where a storm of writes just began | 2 | 6 | 1.58 s | 1.66 s | 0.42 s | at most 2.08 s |
| `busy-neighbour-save` | one later save next to that folder, while the storm goes on | 7 | 20 | 1.49 s | 1.60 s | 0.40 s | at most 2.00 s |
| `burst-first` | the first file of a burst of 1 500 in the cloud folder | 7 | 20 | 2.10 s | 2.27 s | 0.57 s | at most 2.84 s |
| `burst-last` | the last file of a burst of 1 500 in the cloud folder | 7 | 20 | 3.15 s | 3.95 s | 1.24 s | at most 5.19 s |
| `small-files-rate` | 6 000 files of 100 bytes to the cloud folder | 7 | 20 | 822 files/s | 585 files/s | 176 files/s | at least 409 files/s (noisy) |
| `storm-drained` | the queue is empty after that burst of 6 000 | 7 | 20 | 7.30 s | 10.3 s | 4.43 s | at most 14.7 s (noisy) |
| `large-file-up` | one 256 MiB file, this device to the cloud folder | 7 | 20 | 76.5 MiB/s | 61.2 MiB/s | 13.6 MiB/s | at least 47.6 MiB/s |
| `large-file-down` | one 256 MiB file, the cloud folder to this device | 2 | 6 | 90.8 MiB/s | 73.8 MiB/s | 14.9 MiB/s | at least 58.9 MiB/s |
| `small-files-ratio` | small-files-rate against the rate at which the host creates small files, taken next to it | 3 | 9 | 0.10 x | 0.08 x | 0.03 x | at least 0.06 x |
| `storm-drained-ratio` | storm-drained against the time the host takes to create 6 000 small files, taken next to it | 3 | 9 | 9.68 x | 11.8 x | 5.01 x | at most 16.9 x |
| `large-file-down-ratio` | large-file-down against the write rate of the host's disk, taken next to it | 2 | 6 | 0.10 x | 0.06 x | 0.02 x | at least 0.04 x (noisy) |
| `replay-begins` | the first file of 10 000 queued moves after a kill, from the start | 4 | 12 | 1.27 s | 1.49 s | 0.84 s | at most 2.33 s (noisy) |
| `replay-95` | 9 500 of those 10 000 files are in the cloud folder, from the start | 4 | 12 | 12.0 s | 14.9 s | 6.18 s | at most 21.0 s |
| `sync-10k` | all 10 000 files are in the cloud folder, from the start | 4 | 12 | 12.5 s | 15.6 s | 6.39 s | at most 22.0 s |
| `sync-10k-rss` | resident memory of the daemon during that sync, maximum | 4 | 12 | 38.7 MiB | 39.9 MiB | 9.98 MiB | at most 49.9 MiB |
| `idle-10k-cpu-avg` | CPU of an idle daemon that holds 10 000 files, average | 3 | 9 | 0.17 % | 0.20 % | 0.50 % | at most 0.70 % |
| `idle-10k-cpu-p95` | CPU of an idle daemon that holds 10 000 files, 95th percentile | 3 | 9 | 0.33 % | 0.42 % | 0.50 % | at most 0.92 % |
| `idle-10k-disk-p95` | disk reads and writes of an idle daemon that holds 10 000 files, 95th percentile | 3 | 9 | 0.00 KiB/s | 0.00 KiB/s | 16.0 KiB/s | at most 16.0 KiB/s |
| `idle-suspended` | share of an idle window in `Suspended`, on the inputs of the host | 3 | 9 | 0.00 % | 0.00 % | 0.50 % | at most 0.50 % |
| `remote-apply-8k` | 8 000 new files of the cloud folder are on this device | 2 | 6 | 13.3 s | 15.5 s | 6.05 s | at most 21.5 s |
| `remote-apply-growth` | time of the last quarter of that batch against its second quarter | 2 | 6 | 0.95 x | 1.38 x | 0.55 x | at most 1.93 x (noisy) |
| `adapter-upload` | one small upload through the provider | 7 | 21 | 1.33 ms | 2.15 ms | 1.38 ms | at most 3.53 ms (noisy) |
| `adapter-overhead` | that upload against a plain durable write of the same bytes | 7 | 21 | 1.25 x | 1.47 x | 0.42 x | at most 1.89 x |
| `supervisor-restart` | a daemon killed under the supervisor of an install answers as running again | 2 | 6 | 7.65 s | 7.82 s | 1.95 s | at most 9.77 s |
| `cell-cpu-p95` | CPU of the daemon across the soak cell, 95th percentile | 5 | 15 | 3.59 % | 4.14 % | 1.04 % | at most 5.18 % |
| `quiet-cpu-avg` | CPU of the daemon in the quiet phases of the soak cell, average | 5 | 15 | 0.23 % | 0.29 % | 0.50 % | at most 0.79 % |
| `quiet-cpu-p95` | CPU of the daemon in the quiet phases, 95th percentile | 5 | 15 | 0.58 % | 1.08 % | 0.70 % | at most 1.77 % (noisy) |
| `quiet-disk-minute` | disk reads and writes of the daemon in one minute of the quiet phases, average | 1 | 3 | 27.0 KiB/min | 265 KiB/min | 800 KiB/min | at most 1065 KiB/min |
| `host-timer-delay` | how late a 20 ms sleep of the tool ends, 95th percentile | 7 | 21 | 153 ms | 154 ms | 38.6 ms | at most 193 ms (host control) |
| `host-fsync` | a 4 KiB write with a flush to the drive, median | 7 | 21 | 3.03 ms | 3.47 ms | 1.00 ms | at most 4.47 ms (host control) |
| `host-disk-write` | a 128 MiB write with a flush to the drive, median | 3 | 9 | 943 MiB/s | 568 MiB/s | 194 MiB/s | at least 375 MiB/s (host control) |
| `host-file-create` | 1 000 files of 100 bytes written in one folder, then one flush of the drive, median | 3 | 9 | 6884 files/s | 4341 files/s | 1664 files/s | at least 2677 files/s (host control) |

The runs that the figures come from:

| Run | Date | Commit | Rounds | What is left out |
|---|---|---|---|---|
| [46298965804](https://github.com/neoxelox/vapor/actions/runs/46298965804) | 2026-11-29 | `cc5064a` | 3 | Nine figures: the suite measured eight of them in another way then (the placement of a large file in the cloud folder, one sample for the replay, three sizes for the scaling), and a rename from the cloud folder works another way since this run. The four figures of the soak cell and the three idle figures left the file later, when their cases changed, and so did the ten figures that the feed of the cloud folder moved, and `busy-neighbour-first`. The bulk group failed in round 2, so its figures have two rounds. |
| [46305861176](https://github.com/neoxelox/vapor/actions/runs/46305861176) | 2026-11-29 | `9a21517` | 3 | `rename-down`, for the reason above. The figures of `ten-thousand`, `remote-apply`, and the soak cell, and the idle figures, left the file later, when their cases changed, and so did the ten figures that the feed of the cloud folder moved, and `busy-neighbour-first`. |
| [46314548513](https://github.com/neoxelox/vapor/actions/runs/46314548513) | 2026-11-29 | `ebbd1d7` | 3 | The figures of `ten-thousand`, `remote-apply`, and the soak cell, and the idle figures, left the file later, when their cases changed, and so did the ten figures that the feed of the cloud folder moved, and `busy-neighbour-first`. |
| [46386631597](https://github.com/neoxelox/vapor/actions/runs/46386631597) | 2026-11-30 | `126b6fa` | 3 | The idle figures: this run read an idle window of 90 seconds. The ten figures that the feed of the cloud folder moved, and `busy-neighbour-first`, left the file later. |
| [47513924146](https://github.com/neoxelox/vapor/actions/runs/47513924146) | 2026-12-05 | `e546d61` | 3 | The ten figures that the feed of the cloud folder moved, `supervisor-restart`, and `busy-neighbour-first` left the file later. |
| [47690682516](https://github.com/neoxelox/vapor/actions/runs/47690682516) | 2026-12-06 | `7a1e506` | 3 | `remote-apply-growth`, for the reason below. |
| [47690691855](https://github.com/neoxelox/vapor/actions/runs/47690691855) | 2026-12-06 | `7a1e506` | 3 | `remote-apply-growth`, for the reason below. |
| [52714764864](https://github.com/neoxelox/vapor/actions/runs/52714764864) | 2026-12-30 | `673b886` | 3 | Every figure but the four of the soak cell: it is the first run with the longer quiet phase of that cell. |

Twelve of the thirteen figures with two runs in the column "Runs",
all but `remote-apply-growth`, rest on the two runs of 2026-12-06. Each one
moved since the runs before, and its old rounds left the file:

- Ten moved when the changes feed of a cloud folder on a disk began
  to report a file when it stays the same, on 2026-12-05: each change
  in the cloud folder reaches this device about one second later.
  `new-file-down`, `edit-down`, `file-5mb-down`, and
  `in-use-new-file-down` read about 2.0 s, where they read 0.8 to
  1.0 s. The others are `catch-up-pause`, `rename-down`,
  `delete-down`, `remote-apply-8k`, `large-file-down`, and
  `large-file-down-ratio`.
- `supervisor-restart` reads 7.5 to 7.8 s, where it read 27.1 s.
  Since 2026-12-05 the supervisor of an install looks again soon after
  it restarts the daemon, so a daemon that crashes again is seen then
  and not at the next tick, 30 s later.
- `busy-neighbour-first` reads 1.50 to 1.66 s, where it read 25.2 to
  25.9 s. Since 2026-12-06 a storm of writes is compacted in its own
  folder, so the first save next to it does not wait for the storm.

The two runs also widen four budgets of figures that did not move on
purpose: `burst-last` from 4.83 to 5.19 s, `replay-95` from 17.0 to
21.0 s, `sync-10k` from 17.8 to 22.0 s, and `idle-10k-cpu-p95` from
0.82 to 0.92 %. Their new rounds read higher, and so did the control
`host-fsync` (median 3.38 ms, where it read 2.97 ms), so these
runners were probably slower. Each new round is inside the old
budget.

`delete-down` reads 8.0 to 9.2 s in its 42 samples, where it read
about 1.0 s before 2026-12-05. A deletion in the cloud folder now has
three waits that it did not have:

1. The feed reports the removal when the path stayed the same for
   1 s, the quiet window of a file that was written in one go. The
   other figures from the cloud folder gained the same second.
2. The removal on this device waits until the cloud removed nothing
   for 3 s (`CLOUD_REMOVAL_SETTLE_SECONDS`). A cloud folder that is
   removed with its files loses them one by one, and until the last
   one is gone, a missing file does not tell the removal of a sync
   root from the deletion of one file.
3. The planning after that wait also gives the other half of a rename
   3 s (`MOVE_SETTLE_DELAY_SECONDS`), because the poller of the feed
   expects more changes at that moment: the debug log of three removals
   in an e2e manual sandbox shows this wait in each one, with no
   download queued.

The third wait came after the second one had already given the cloud
3 s. A deletion that the cloud made now waits for the other half of a
rename only while a queued download could be the new name, so it no
longer pays the third wait, and neither does the slow way of
`rename-down`. In its place it waits for one read of the feed that
starts when the quiet is over, which in a cloud folder on a disk is a
local read of a few milliseconds. The budgets of both figures still hold that wait: a
budget is an upper limit, and it stays until a measuring run on the
class adopts the figures again.

`rename-down` measures the slow way of a rename in the cloud folder in
most samples: 38 of its 42 samples read 8.2 to 9.2 s, and 4 read 1.9
to 2.1 s. In the slow way the old name goes to the trash as a cloud
deletion, with the waits of `delete-down`, and the new name comes down
as a new file. In the fast way the daemon renames the file on this
device. The slow starts walked the whole scope after the feed of the
cloud folder lost its place, and the walk wrote the index rows of the
seed files in the order of their names, so the planner asked about a
file of `delete-down` with the same size and time. The planner now
asks first about the file whose old name waits for its removal from
the cloud, so every start takes the fast way. The budget stays until
a measuring run on the class adopts the figures again.

`remote-apply-growth` is left out of the two runs of 2026-12-06, and
its budget rests on the two runs before them. Its six new rounds read
1.28 to 1.67, where the six before read 0.83 to 1.38. The whole batch
took 13.3 s at the median of the new rounds, where it took 12.2 s:
about the one second of the feed. The reports of these runs keep the
time of a batch and the ratio, not the time of each quarter, so they
do not say if the second quarter got faster or the last one slower.
The new rounds pass under the old budget. A report now keeps the
seconds of the four quarters of each batch next to the ratio (`parts`
of `remote-apply-growth`).

Seven figures are noisy: their budget is over 1.8 times their median,
or for a rate a time for one unit over 1.8 times the median one.
A figure that got two times as bad is at the edge of such a budget or
inside it. The last column says how much worse than its median a
figure must get before the budget catches it. A hang always fails the
case after 180 seconds.

| Figure | Median | Budget | Caught when worse than the median by |
|---|---|---|---|
| `small-files-rate` | 822 files/s | at least 409 files/s | 2.0 times |
| `storm-drained` | 7.30 s | at most 14.7 s | 2.0 times |
| `large-file-down-ratio` | 0.10 x | at least 0.04 x | 2.5 times |
| `replay-begins` | 1.27 s | at most 2.33 s | 1.8 times |
| `remote-apply-growth` | 0.95 x | at most 1.93 x | 2.0 times |
| `adapter-upload` | 1.33 ms | at most 3.53 ms | 2.7 times |
| `quiet-cpu-p95` | 0.58 % | at most 1.77 % | 3.1 times |

- `small-files-rate` and `storm-drained` moved by up to 1.7 times
  between rounds on one runner while the timer and the flush stayed
  flat. The probe of small files did not track the burst, and the two
  ratios of the burst moved as much as their figures.
- The probe of the disk tracked the large download in the run of
  2026-12-05: its slow round had half the download rate and half the
  write rate. It did not track it in run 47690682516: the probe read
  828, 1175, and 595 MiB/s while the download read 89, 74, and
  80 MiB/s, so `large-file-down-ratio` moved by nearly two times where
  its figure moved by a sixth. `large-file-down-ratio` rests on the
  two runs of 2026-12-06, and `small-files-ratio` and
  `storm-drained-ratio` rest on three runs.
- `replay-begins` read 1.2 to 1.5 s in seven rounds and 0.65 to
  0.72 s in the other five, with the controls in range. All three
  rounds of one run read the high value. The cause is not known.
  `replay-95` and `sync-10k` gate the replay as a whole and are not
  noisy.
- `remote-apply-growth` sets the last quarter of a batch against its
  second quarter, each about three seconds. One round read 1.38 where
  the others read 0.8 to 1.1: a stall of about one second in one
  quarter moves it that far. `remote-apply-8k` gates the batch as a
  whole.
- `adapter-upload` is one upload of about a millisecond. Its rounds
  read 0.8 to 1.7 ms in the first four runs, 1.7 to 2.1 ms in the
  fifth, and 1.0 to 2.0 ms in the two runs of 2026-12-06.
  `adapter-overhead` sets the same upload against a plain durable
  write of the same bytes on the same disk, and is not noisy.
- `quiet-cpu-p95` read 1.08, 0.43, and 0.66 % in the three rounds of
  run 47690691855. Its neighbours in that run moved less:
  `quiet-cpu-avg` read 0.21 to 0.29 %, and `cell-cpu-p95` 3.4 to
  4.1 %. Its other twelve rounds read 0.38 to 0.80 %.

- `quiet-disk-minute` read 265, 27, and 0 KiB in the three rounds of run
  52714764864, the first one that measured it. It took the place of
  `quiet-disk-p95`, whose phase of 20 seconds met the write of the
  statistics by chance, in about one run of three.

### The budgets of `maintainer-mac-gdrive`

The class is the maintainer's Mac with the Google Drive test account:
Apple silicon, 12 CPUs. It gates the Google Drive cases in
`./scripts/release.sh`, which runs on that Mac. The rounds ran on
2026-12-07, at the local commit `34807c85` of the change that added
the class, on `main` at `863dcd5a`, with no other build or test on the
host. One idle Tier VM guest ran during the rounds. No round had a
rate-limited answer or a failed case. The table is what `vapor-soak
perf-budgets maintainer-mac-gdrive` prints from the file.

The daemon of these rounds is older than the daemon that the gate
will hold to them. Two later changes on `main` touch the cases: small
files move through Google Drive with fewer requests, which touches the
cases of a small file, most of all those that go up; and a rename in
Google Drive reaches this device as one rename, which touches
`drive-rename-down`. The budgets are here so that the gate has figures.
The three rounds run again on the daemon of the first release that the
gate holds, and their budgets replace these
([`docs/tasks/core.md`](../tasks/core.md)).

| Figure | What it measures | Runs | Rounds | Median | Worst | Margin | Budget |
|---|---|---|---|---|---|---|---|
| `drive-new-file-up` | a new small file, this device to a cloud folder in Google Drive | 1 | 3 | 3.73 s | 4.07 s | 1.02 s | at most 5.09 s |
| `drive-new-file-down` | a new small file, a cloud folder in Google Drive to this device | 1 | 3 | 6.90 s | 7.35 s | 1.84 s | at most 9.19 s |
| `drive-edit-up` | an edit of a small file, this device to Google Drive | 1 | 3 | 3.32 s | 3.33 s | 0.83 s | at most 4.16 s |
| `drive-edit-down` | an edit of a small file, Google Drive to this device | 1 | 3 | 7.10 s | 7.21 s | 1.80 s | at most 9.02 s |
| `drive-file-5mb-up` | a new file of 5 MB, this device to Google Drive | 1 | 3 | 4.06 s | 4.14 s | 1.04 s | at most 5.18 s |
| `drive-file-5mb-down` | a new file of 5 MB, Google Drive to this device | 1 | 3 | 7.04 s | 7.11 s | 1.78 s | at most 8.89 s |
| `drive-rename-up` | a rename of a small file, this device to Google Drive | 1 | 3 | 4.07 s | 4.11 s | 1.03 s | at most 5.13 s |
| `drive-rename-down` | a rename of a small file, Google Drive to this device | 1 | 3 | 7.41 s | 7.45 s | 1.86 s | at most 9.31 s |
| `drive-delete-up` | a deletion of a small file, this device to Google Drive | 1 | 3 | 2.74 s | 2.79 s | 0.70 s | at most 3.49 s |
| `drive-delete-down` | a deletion of a small file, Google Drive to this device | 1 | 3 | 7.51 s | 7.58 s | 1.89 s | at most 9.47 s |
| `host-timer-delay` | how late a 20 ms sleep of the tool ends, 95th percentile | 1 | 3 | 9.99 ms | 10.0 ms | 5.00 ms | at most 15.0 ms (host control) |
| `host-fsync` | a 4 KiB write with a flush to the drive, median | 1 | 3 | 5.47 ms | 5.77 ms | 1.44 ms | at most 7.21 ms (host control) |

### To measure budgets again

A class holds the runs that describe the build of today. Measure again
when the runner changes (a new image of `macos-latest`, or another
machine for good), and when a
change makes a case faster or slower on purpose. A case that gets
slower on purpose is a decision for the project owner, with the new
figures in the same change.

A round for a class of the maintainer's Mac runs with no other build or
test on the host, because a busy host makes a loose budget. The report
of each round holds the load average of the host at its start and at
its end (`load_at_start`, `load_at_end`), and the tool prints both.

1. Start `perf.yml` by hand with `rounds` at 3, two times, so that two
   runners measure. Such a run runs the soak cell and the latency
   suite three times, and gates no latency figure. It holds a macOS
   runner for about two hours, one less for the checks of the open pull
   requests, so start it when none waits.
2. Download the `perf-reports-<os>` artifact of each run.
3. Build the tool (`cargo build --release -p vapor-soak`). For each
   artifact, add the figures of its `perf-last-report.json` to the
   class:
   `target/release/vapor-soak perf-adopt <perf-last-report.json>
   --host-class <class> --run <name> --url <link of the run> --date
   <date> --commit <sha>`. To replace what a class holds, remove its
   old runs from the file first. `--except <figures>` leaves out a
   figure that the run measured in a way the suite no longer does, and
   `--note` says so in the file. The tool refuses the report of a host
   with another count of CPUs than the class: measure that run again.
4. Print the table for this document:
   `target/release/vapor-soak perf-budgets <class>`.
5. Start `perf.yml` one more time with `rounds` at 1. It must be green.

### When a change moves a figure on purpose

A change can make a case slower or faster by design: a fix that waits
until a file is quiet before it moves it, a pairing that makes a rename
faster. The budgets of such a figure then describe the old build. A
figure that got faster only loosens the gate. A figure that got slower
makes every gate on the new `main` red.

1. The pull request of the change names each figure that it moves,
   the direction, and why.
2. The project owner decides that the move is wanted. A budget is never
   widened to make a slower figure pass.
3. After the change merges, a measuring run of `perf.yml` (`rounds` at
   3) runs on the new `main`.
4. The rounds of each moved figure leave the data file, from every
   run: `target/release/vapor-soak perf-forget --host-class <class>
   --figures <ids> --why <one sentence>`. Each run that loses a figure
   says so in its note. The other figures keep their rounds.
5. The new rounds go in with `perf-adopt`, and `perf-budgets` prints
   the new table for this document. A moved figure then rests on one
   run, and the table says so.
6. A gated run on that commit must be green, and the new budgets merge
   before the next release.

### What the gate does not measure

- A class of host other than the runner. A platform joins `perf.yml`
  when its class has measured budgets.

Each one is in `docs/tasks/core.md`.

## Reporting policy

- Record baseline results for each release line.
- Track regressions by scenario and metric.
- Include a soak report reference (`soak-last-report.json` or the CI artifact) in PRs that change daemon hot paths, throttling, scheduler behavior, deletion, or provider execution flow.
- For a change that is meant to move a latency figure, include the
  latency report (`perf-last-report.json` or the CI artifact) too.
- On a host that does other work, judge a change by a count that the
  load does not move: requests, listings, or quota units for each file.
  A time says something there only when the base and the change ran in
  turns, under the same load.
