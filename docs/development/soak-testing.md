# Soak testing (Tier S)

Authoritative reference for Vapor's long-run tier: the real `vapor` and
`vapord` under hours of file churn, with faults, and a model that says
whether anything was lost. The policy summary lives in `AGENTS.md
§9.5`; the agent procedure is the `vapor-soak` skill.

## Why this tier exists

Tier 1 proves the modules; Tier E2E proves the shipped binaries on
scripted scenarios that each last seconds. Neither answers the question
a user asks before pointing Vapor at their own files: does it still do
the right thing after the ten-thousandth operation, after the daemon
was killed mid-transfer for the fifth time, after the disk filled up
while a folder was being renamed? A soak answers that with evidence:
every operation is recorded, every phase ends with an oracle, and the
first violation freezes the run with the sandbox intact.

## What a soak is

`./scripts/soak.sh` builds the driver (`tools/soak`, crate
`vapor-soak`) and the product binaries, provisions a sandbox under
`.vapor/e2e/soak-<id>/`, starts a daemon on it, and runs phases until
the planned duration elapses:

| Phase | What happens |
|---|---|
| `seed` | the local side creates a tree of files |
| `local-churn` | the local side creates, overwrites, edits in place, appends, renames, renames so that only the case of a name changes, moves, deletes, removes a file and puts it back with the same bytes and time after 0.5 to 4 seconds, removes subtrees, makes directories, flips modes, gives a folder with files another name or place or changes only the case of its name, and runs one storm |
| `cloud-churn` | the same, on the cloud root (another device, the web UI) |
| `both-churn` | both sides at once, on disjoint halves of the files, interleaved (see "Two writers in one phase") |
| `conflicts` | the same paths edited on both sides at once (two-way only) |
| `quiet` | nothing, so idle health can be sampled: 20 seconds, and 125 in the cell of the perf gate (`--load steady` with the cloud folder on the disk), whose figures count by the minute |

The cycle repeats. Every operation is seeded: the same `--seed` replays
the same operations in the same order, and every file's content is
derived from `(seed, path, version)` and begins with a header line that
names all three, so a preserved sandbox is readable by hand. An
operation that does not apply (the daemon moved its file) changes the
tree the next draws see, so a replay is exact up to the first such
skip.

A seed replays on the driver that ran it. A change to a load shape
draws another stream: the storms and the folder operations changed
every shape but `steady`, so a seed of a run from before them gives
other operations now. `steady` draws the stream that `mixed` drew
before them, and a Tier 1 test keeps it so, because the perf gate
measured its budgets with that stream.

## Storms

A storm is the load of a tool that writes many files of one folder at
once: a build, a checkout, an export. Each churn phase of a shape with
storms runs one, at an operation that the seed picks, on the side of
the phase. A storm on the local side rewrites files while their
uploads run, and a storm on the cloud side rewrites them while their
downloads run. In a one-way mode, a storm on the side that is not the
truth is a burst of writes that the daemon must undo; a pass whose
files the daemon removed already skips them.

1. Pass 0 writes every file of the storm folder: a folder of the side
   with 200 files or more (the daemon's storm threshold for one
   folder), or else a new folder `storm-<hex>` of 240 small files,
   each named with the folder's `<hex>`. The daemon takes the folder
   in as one scan.
2. The driver waits, 45 seconds at most, until the daemon has a
   transfer under the folder in work (a leased intent in the state
   database).
3. Three to six more passes, 100 to 400 ms apart, rewrite every file,
   each with the byte count it has.

A rewrite that lands while the transfer of its file runs leaves a sync
index row that vouches for no time of the file, and the scan after the
storm must still carry the rewrite over: such a row once kept an older
version in the cloud for good. The seed draws the whole storm (the
folder, the sizes, the passes, the gaps) before pass 0, so the moment
of pass 1, which waits on the daemon, changes no draw. `ops.jsonl` has
a line for the storm, one for each write (version, hash, folder,
pass), the wait, and one for each pass with the transfers in work
under the folder when it began and when it ended.

A storm whose rewrite passes met no transfer missed its window. That
is no violation, and no proof either: `soak-report.json` lists each
storm with the passes that met a transfer, and the status counts the
storms that hit and those that missed. While a fault stops every
transfer (the cloud root parked or unreadable, the disk full, the
throttle walk at `overloaded`), the storm does not wait, and its
record names the fault. `steady`, `trickle`, and `large` have no
storm.

## Folder operations

A folder with files gets another name in its place, a name that
differs in case only, or another place: a folder of the side that is
not under it and does not hold it already, or a new folder. The move
is one rename(2). A rename or a move of a file or a folder onto a
name that the volume holds already (on a volume that folds case, in
any spelling) is refused and skipped, as a user's file manager asks
first. `steady` has no folder operation.

## Two writers in one phase

In `both-churn` the two sides write at once, so each owns half of the
files, and a path has one writer all the same. In a load with folder
operations the seed picks one of two splits for each phase; `steady`
always splits file by file and draws nothing for it:

- Every other file to each side, so both sides write in the same
  folders. A folder operation or a subtree removal would take files of
  the other side with it, so neither happens in such a phase, and
  neither does a storm.
- Every other top-level folder, with all files under it, to each side.
  A side's creates, moves, folder operations, subtree removals, and
  storm stay in its own folders or make a new top-level one.

After every phase the driver waits for the daemon to go quiet (queue
empty and no new intent for ten seconds, a requested reconcile, the
same again) and then runs the oracle.

## The oracle

The model holds the last write per path. Inside a phase a path has one
writer, and phases are separated by quiescence, so once the daemon has
converged both trees must hold exactly the model. A folder that gets
another name or place takes every file under it, so the model moves
each path under the old name to the new one. In a one-way mode a
folder operation of the side that is not the truth leaves the model as
it was, and each moved path joins the writes that the daemon must
undo, as for a file rename. A moved copy must go whether it holds the
truth or a write that the daemon has not undone yet. The checks, in
order:

1. **Convergence.** The local root and the cloud root hold the same
   files (paths, sizes, content hashes; ignored and provider-internal
   names excluded).
2. **No loss, no wrong content.** Every path in the model exists on
   both sides with the recorded hash. A path that the model no longer
   holds fails check 1 when it is on one side, and check 6 when it
   comes back on both.
3. **Contested paths.** For the conflict phase only: both payloads
   survive somewhere (canonical or a replicated `~conflict-` copy) and
   the canonical is one of the two.
4. **Reverts** (one-way modes): a write on the non-authoritative side,
   and a copy that side moved, has been undone.
5. **No invention.** Every file's content on either side was written by
   the workload at some point. A hash the model has never seen is a
   truncated or corrupted payload.
6. **A removed path stays removed** (`two-way`). A path that left the
   model (a delete, a subtree removal, the old name of a rename or a
   move) is on neither side. A deletion propagates on the evidence of
   the sync index (`AGENTS.md` §4), so a removal may be undone only
   when that evidence was not certain: the path entered the model in
   the same phase, so the index may have had no row for it; the phase
   before did not converge, or ended with a violation on that path; or
   the other side changed the path in the same phase. Such a path is listed under `came_back` in the
   phase report, with the reason and the operation that removed it,
   and is no violation. A crash is no such reason: the index row and
   the queued intent survive a kill. Once a phase ends clean with the
   path on neither side, any later return of it is a violation.

One fault of the product that has a task is **known** here, for a
`two-way` run on a disk: a kill cuts off the move of a folder, a save in
that folder ends in a conflict copy, and the file has its text from
before. No text is lost. `tools/soak/src/driver/cut_moves.rs` tells it by
its proof, all of it. The daemon log of the phase has these lines, in this
order: the move, a new start with no stop in order before it, the line that
gives the move up because the folder changed since, and, from the same
start, the line that keeps both versions of exactly this file and this
copy. The copy holds the newest text on both sides. The file has one text
on both sides, and it had that text since the last phase that ended right.
With any part missing the phase is red, also when a log file can be
missing. The
phase report lists such a file under `known`, and the last line of the run
counts and names it. The rule goes when the fault is repaired.

Plus, per phase: no `[ERROR]` line in the daemon log (a violation),
and any warning outside the expected set is listed in the report for
triage (never a violation by itself). The executable bit is not part
of the contract: modes carry over on transfers, but a permissions-only
change does not propagate (`data-flow.md`).

The model adopts what the daemon legitimately creates (conflict
copies, a restored file) after a clean phase, so later phases can
touch those files too.

An operation of the workload that fails (a full volume refuses a move,
a file is not where the generator expected it) is logged as skipped
and leaves the model as it was. Recording it would invent a loss at a
path the file never reached, or hide one: a delete that finds no file
must not make the model forget the file. Two operations can fail after
a part of their work, and only that part is recorded: a restore that
removed its file and could not write it back, and a subtree removal
that stopped part of the way.

## Faults

`--faults` selects what the driver does to the daemon and its world:

| Fault | Mechanism | Fires |
|---|---|---|
| `crash` | SIGKILL, then a restart | between operations |
| `crash-mid-transfer` | waits for a leased intent, SIGKILL, restart | between operations |
| `freeze` | SIGSTOP for 3 to 15 s, then SIGCONT | between operations |
| `pause-resume` | `vapor pause`, a few operations, `vapor resume` | between operations |
| `config-reload` | `resourceLimits.bandwidthPercent` to 5 and back through `vapor config set`. The driver waits after each of the two until the daemon log says that the change is applied, and a wait of more than 30 s fails the run. The report counts the applied ones (`config_reloads_applied`) | between operations |
| `cloud-root-vanish` | the cloud root is renamed to a folder next to it for the phase, on its own volume, and restored after it | per phase |
| `cloud-root-permissions` | every permission is taken off the cloud root for the phase and given back after it: the root is there but unreadable, sync blocks with no question asked, and the daemon recovers on its own | per phase |
| `throttle-walk` | with `--throttle walk`, the throttle inputs file is set to idle, battery, user-active, or overloaded for the phase | per phase |
| `disk-full` | with `--cloud-image-mb`, a filler file outside the cloud root fills its volume to the last block for the phase. After half of these phases the driver asks for a sync (`vapor reconcile`), as a user who freed space does | per phase |
| `network-cut` | with `--provider gdrive`, the route of the daemon to Google Drive is cut for 60 to 300 s and given back (see "Google Drive mode") | per phase, at most one cut at a time |

`none`, `crash`, `all`, or a comma-separated list. A fault that fires
between operations has a chance of 2% after each operation. A load
with few operations in a phase (`large`) gets a higher chance, so that
about one such fault fires in a churn phase. A storm counts as one
operation: the seed draws at most one such fault for it, which fires
between two of its passes, so a crash can come while the transfers of
the folder run. Extra operations a
fault performs stay on the phase's side and path subset, so the
one-writer rule holds through a fault. After a crash the driver
restarts the daemon itself (the driver starts its own daemon, with no service and so no supervisor). While the driver has
the cloud root parked, the daemon holds the profile with a
`root-missing` question; the driver expects that state, leaves the
question alone, and after restoring the root waits for the daemon to
lift the hold on its own. Any other decision the daemon opens fails
the run: the driver does not know the right answer and never guesses.
A daemon that re-creates the parked root is a finding.

An upload that finds the cloud volume full waits one retry interval
(15 minutes) with no attempt spent, and the run state is `error` with a
reason that starts with `uploads wait` until the uploads that waited
went through (`docs/architecture/data-flow.md`, "What stops a whole
profile"). So after a `disk-full` phase the driver waits for that hold
to end before it asks for convergence, and the phase gets its converge
deadline from then on. A sync request ends the hold at once, which is
what the driver sends after half of these phases. A daemon that
restarts while the volume is full goes to that state at once, and the
driver takes it as started. Any other `error` state fails the run as
before. The warning of the daemon that the cloud has no room is
expected from the fill to the end of that phase; the same warning at
another time is an unexpected warning.

## Throttle walk

`--throttle walk` starts the daemon with
`VAPOR_THROTTLE_INPUTS=file:<sandbox>/throttle-inputs.json`. The daemon
re-reads that document on every sample (a `ThrottleInputs` object under
`inputs`, plus `idle_seconds`), so the driver walks it through
`Idle`, `Light`, `Throttled`, and `Suspended` while the workload
runs. A missing or half-written document samples as the neutral
defaults, so the daemon never wedges on the driver. `vapor doctor`
names the source.

## Health and SLOs

Every ten seconds the driver samples the daemon's resident memory, CPU
utilisation since the previous sample, the bytes it read from and
wrote to storage in that time, thread count, and (every sixth sample)
open descriptors. CPU time and disk bytes come from the kernel's
accounting of the process, which is exact where `ps` counts in
hundredths of a second; `ps` and `lsof` give the rest. The first
reading of a daemon has no reading before it, so it carries no rate
and counts in no average. In a `quiet` phase the driver also reads
each second, and the report holds the health of the quiet phases alone
(`quiet_health`): what the daemon costs a device with nothing to
sync. The latency suite of the Tier 2 gate checks those figures
against their budgets. The report carries
the maximum and the 95th percentile of each, and the checks from
`docs/performance/acceptance-budgets-and-benchmark-harness.md`: RSS
p95 under the storm budget, CPU average under the active budget, every
injected crash followed by a converged phase with no loss, every phase
converged inside its deadline. The CPU budget only means something
against the release profile (`--release`); a debug daemon burns CPU no
user sees. A run on Google Drive with `network-cut` also checks the
failed attempts of the daemon after each cut (SLO-4, in "Google Drive
mode").

The memory of a daemon must not grow with the time that it runs. The
driver compares the highest reading of the last quarter of the run with
the highest of the second quarter; in the first one the daemon fills its
caches. The last may be 10% and 4 MiB higher, which leaves room for a
larger burst. More is a `memory-growth` violation, which fails the run
at its end and freezes nothing.

The caches fill with the operations and not with the time, fast for
about 17,000 of them. A Linux machine of GitHub makes 23,000 to 26,000
in the first half of 45 minutes, and a Mac 7,000 to 11,000. So in a
`bulk` run with fewer than 17,000 in the first half the second quarter
is no measure. There the last quarter may hold 48 MiB: the mean of seven
such runs, 40 MiB, and the same 10% and 4 MiB. The verdict then says
that too few operations came. The smallest leak that shows in a run is 8
to 13 MiB in an hour on such a host, and 12 to 15 on a fast one. When
the daemon needs more memory for a good reason, measure the 40 MiB
again. Nobody measured it for another load or on Google Drive, so each
such run is compared with its second quarter.

A run of less than 40 minutes is not judged, and neither is one in which
the daemon ended: a new process starts with fresh memory. A daemon that
ends with no fault behind it is a `daemon-ended` violation. So the
`pull-only-bulk` cell judges it for a release. The report always holds
an answer (`slo.memory`): `settled` or `grew` with both figures, or
`not-judged` with the reason. Each phase holds its highest memory, and
the memory and the threads at its end.

A red `memory-growth` says that the process got larger, and not why. An
allocator can hold memory that the daemon gave back. Tell the two apart
before you call it a leak:

1. Run the same cell again with the same seed, on the same system, and
   with a longer duration. Look at the memory of the `quiet` phases in
   the report, next to the number of files.
2. Read the books of the allocator in two `quiet` phases of that run, one
   early and one late. On macOS, `vmmap -summary <pid>` gives the bytes
   that are allocated in each malloc zone. On Linux, `malloc_info` gives
   them, and `gdb` can call it in the daemon:

   ```
   gdb -p <pid> -batch \
     -ex 'set $f = (void*)((void*(*)(const char*, const char*))fopen)("/tmp/books.xml", "w")' \
     -ex 'call ((int(*)(int, void*))malloc_info)(0, $f)' \
     -ex 'call ((int(*)(void*))fclose)($f)'
   ```

   At the end of that file, `system` less the free bytes (`fast` and
   `rest`), plus the blocks of `mmap`, is what the daemon uses.
3. What the daemon uses grows while the number of files stays the same:
   that is a leak, and a finding as any other. Only the free bytes grow:
   the allocator holds them. On Linux many arenas do that, and the daemon
   limits them to two (`core/platform/src/allocator.rs`). The run is red
   in both cases, and the limit does not go up for it.

## Rounds of a person

`--load person` runs no phases and no storms. It runs rounds: short stories
of what somebody does with files in the Finder and in programs, on two
devices. The other loads ask if Vapor keeps every file under hours of
work of a tool. This one asks what a person sees: is each file where I
put it, on both devices, with what I saved last?

A round has 15 to 40 actions with pauses of 0.2 to 20 s. The person
saves a document the way programs save (a new file that takes the name,
as Word, as vim, or into the file itself), renames, moves, duplicates,
deletes, and puts back from the trash. They make folders, drag one into
another, and let two names change places. They unpack 30 files at once,
change only capitals, and use accents and emoji. They go to the other
device and work on what arrived there. In some scenes both devices work
at once: in two folders, on different files of one folder, on one file,
or one device moves a folder while the other one works in it. One round
in five ends with a mistake: a file comes from one device, and the person
at the other one gives it and a file next to it each other's name, and
gives the names back some seconds later. The lid closes (the daemon
stands still for some seconds), and the internet goes away: a cut of the
route to Google Drive, or a cloud folder on a disk that leaves its place.

`tools/soak/src/person.rs` draws the whole story from the seed and the
number of the round before the first action, so it does not depend on
how fast Vapor is. Each round has a folder of its own, `Day 0007`.

**The check.** A round asks for no scan. The driver waits until both
sides are right, the queue is empty, and both stay so for three seconds.
A round is red when something is wrong and the daemon has had nothing to
do for 20 s, or when the limit passes (two minutes on a disk, five on
Google Drive). On Google Drive it must also have read the changes feed to
its end in that time, which can take most of a minute. Then the driver
asks for a scan and looks again. The folder of a round that was right
stays for 12 more rounds. It must still be right when the person throws
it away, and at the end of the run.

The other device saves in Google Drive as the app of Google does: over
the file that it opened, wherever that file is by now, and with no look
at what this device saved in the last second. That text is then in the
versions of the file only, and the round does not ask Vapor for it.

| Kind | What a person would say |
|---|---|
| `missing`, `wrong-place`, `wrong-content` | my file is not there, it is in another folder, it has an old text |
| `came-back`, `old-place`, `stray-file` | I deleted this file, I renamed or moved it, or I never made it |
| `broken-file` | there is something in it that nobody saved |
| `old-text` | I renamed the file and saved it on the other device, and the text from before is there too (Google Drive only: on a disk the report counts it) |
| `needless-copy` | a conflict copy, and nobody worked on that file on both devices |
| `lost-text`, `too-many-copies`, `lost-name` | we both saved the file: one text is gone, a text is there twice, or no file has its name |
| `sides-differ` | the two devices do not show the same |
| `needs-a-scan` | all of this was wrong until somebody asked for a scan |
| `a-scan-broke-it`, `changed-later` | it was right, and a scan changed it (each fifth round asks), or it changed some rounds later |
| `never-came` | I waited for the file on the other device, and it did not come |
| `not-as-the-person-left-it` | I could not do it: a file or a folder in front of me was gone, or the name was still taken |
| `too-many-rounds` | more than one round in ten waits for a repair (see below) |
| `asks-a-question`, `daemon-error`, `daemon-ended`, `never-rests`, `scan-failed` | Vapor asks me something, fails, ends, never stops working, or does not end a scan |

When both devices saved one file at the same time, each text must be
there one time, and one of them under the name of the file. When one
device moved a folder while the other one worked in it, a file that the
other one saved may be in the folder under its old or its new name.
Everywhere else one place and one text are right. An empty folder is not
checked, because it does not sync.

Vapor can move a folder in the middle of a save or a deletion in it. The
person then does it again where the file is now, and the story says "in
two tries".

A fault of the product that has a task (`docs/tasks/core.md`) is
**known**: `known_fault` in `tools/soak/src/driver/rounds.rs` tells it by
the story and the log. A round with nothing else is not red, the report
names the fault, and the exit code stays 0. So a new kind stands out. The
rule goes when the fault is repaired.

A change that shows some rounds later is red, with one exception: the
conflict copy of an old version that Vapor had set aside. It is known
there too when the daemon log names this very copy after the end of the
round, when the copy is the same on both sides and holds an earlier text
of the file, and when the file has its newest text at its name on both.
The last line of a run says how many files were excused as known, in
which rounds, and for which fault.

**What the first release does not wait for.** One rule decides it: after
the scan, each file that the person has is at its name with its newest
text, on both sides. What is there next to it is counted, and the round
is not red. It says "waits for a repair after the first release", and
the report lists what it found under `beside`. These kinds can be in such
a round: `needs-a-scan`, `came-back`, `old-place`, `stray-file`,
`old-text`, `needless-copy`, and `too-many-copies`. Every other kind makes
the whole round red, also next to one of these: a missing file, a wrong
text, a fault that a scan makes, a daemon that fails or does not rest, or
a question. A story can stop because a file came only with the scan, or
because a name was still taken. Then the driver judges, after the scan,
all that the person had by that moment.

The first release waits only for a fault that loses or mixes up a text,
sends a hidden file to the cloud, or works without end (owner,
2026-12-24). The faults that such a round shows have their tasks in
`docs/tasks/core.md`, or get one: read its story as you read a red one.
More than one of these rounds in ten makes the run red. People side by
side are counted together, and a run of one round is red with one. This
rule goes after the first release, and each of these rounds is red again
then.

A red round prints its story, one line for each action, and what is
wrong, and so does a round that waits for a repair. `red-round-<n>/` in
the sandbox keeps the story with a list of the files on both sides, the
state database, and the logs. The run goes on with the next round and
stops after ten red ones.

```
./scripts/soak.sh --load person --people 8 --rounds 50 --seed 3   # side by side, a sandbox each
./scripts/soak.sh --load person --seed 3 --round 17               # one story again, alone
./scripts/soak.sh --load person --provider gdrive --duration 15m
./scripts/soak.sh --load person --one-device --rounds 20          # a person with no other device
```

One story again does the same actions with the same pauses. What Vapor
does between them has its own timing, so a race can need more than one
try. A `changed-later` needs the rounds after it too. The report lists each round with the seconds from the last action
until both sides were right (`rounds`, `waited_seconds`), and the last
line of a run gives the half, the 95%, and the longest of them. There is
no limit on that time yet. On the maintainer's Mac (2026-12-25), with
people side by side, 40 rounds with a cloud folder on a disk had 1.7 s,
9.2 s, and 9.4 s. Five rounds on Google Drive took 7 to 17 s.

## Running it

```
./scripts/soak.sh --duration 2h                     # two-way, mixed load, no faults
./scripts/soak.sh --duration 1h --faults all --throttle walk --cloud-image-mb 512
./scripts/soak.sh --duration 30m --mode pull-only --load bulk
./scripts/soak.sh --duration 20m --load large --faults crash --release
./scripts/soak.sh --duration 30m --local-image-mb 1024 --local-image-fs apfs-case-sensitive \
  --cloud-image-mb 1024 --cloud-image-fs apfs-case-sensitive        # no volume folds case
./scripts/soak.sh --seed 42 --duration 10m --continue-on-violation   # collect, do not freeze
./scripts/soak.sh --status .vapor/e2e/soak-<id>/soak-status.json     # one line
./scripts/soak.sh --verify .vapor/e2e/soak-<id>                      # oracle on a preserved sandbox
```

`--cloud-image-mb` and `--local-image-mb` put a root on a throwaway
disk image of its own (macOS). A disk image is attached on a virtual
Mac only (`e2e-verification.md`, "Scenarios that run in a guest"), so
on a contributor's Mac such a cell skips by name, and with `--no-skip`
it fails. The cells with an image run on the GitHub-hosted runner only:
start `soak.yml` by hand for one. The image has the file system that
`--cloud-image-fs` and `--local-image-fs` name. With
`apfs-case-sensitive` on both, a change of capitals is a plain rename
on both sides, as on Linux. The default volume of a Mac folds case.

Load shapes: `mixed` (default), `steady` (`mixed` with no storm and no
folder operation: the load of the perf gate's soak cell), `trickle`
(an operation every few seconds), `coding` (many small edits of code
and text), `bulk` (thousands of small files), `large` (files of tens
of megabytes), `person` (see "Rounds of a person").

The console prints one line per phase and one per fault. The files
that matter live in the sandbox:

| File | Rewritten | Holds |
|---|---|---|
| `soak-status.json` | every five seconds | run state (`running`, `frozen`, `finished`, `failed`), phase, counts (cycles, operations, storms that hit and missed), latest and summary health, the last verdict, the daemon pid |
| `soak-report.json` | at the end, or at the freeze | every phase's verdict, every fault, every violation, each removed path that came back by right, every storm, the operations by side and kind, the SLO checks, the health of the quiet phases, the daemon's error lines |
| `ops.jsonl` | continuously | one line per operation, fault, and note, with the version and hash written |
| `model.json` | after every phase | the model, for `--verify` |
| `home/logs/vapord.log` | by the daemon | the daemon log, the newest part |
| `daemon-logs/vapord-<ms>.log` | when the daemon sets a log file aside | each older part of the daemon log, by the time of its first line; the daemon itself keeps three. Measured on Linux: from 27 MB in two hours (`large`) to 132 MB in 108 minutes (`coding`) |
| `primary-daemon.out` | by the daemon | its stdout and stderr: a panic, or a daemon that ends before its log opens |
| `daemon-threads.txt` | when the driver fails with a daemon that runs | what each thread of the daemon did then: on Linux its state and the kernel call that it waits in, on macOS its stack |

A clean run deletes its sandbox (keep it with `--keep`) and leaves the
report at `.vapor/e2e/soak-last-report.json`. The first violation
freezes the run: the workload stops, the daemon stays up, the cloud
volume stays mounted, the report is written, and the exit code is 1.
`--continue-on-violation` records violations and keeps going instead,
for a run meant to collect. `./scripts/clean.sh` stops the daemon,
detaches the volume, and removes everything. A signal that ends the
driver (an interrupt, a termination, a hang-up) ends the daemons it
started too, so a run that is stopped leaves none behind.

## Google Drive mode

`--provider gdrive` puts the cloud root in the dedicated test account
of Google Drive, the account of the Google Drive leg of Tier E2E
(`docs/development/e2e-verification.md`). The daemon syncs a sandbox
with a real folder of that account, and the other device acts on the
folder through the provider crate, as the e2e harness does.

```
./scripts/soak.sh --provider gdrive --duration 10m --load steady \
  --faults crash,crash-mid-transfer,freeze,pause-resume,config-reload
```

- **Sign-in.** The script reads the OAuth client and the sign-in from
  the environment or from the gitignored `.env`, as `./scripts/e2e.sh
  --provider gdrive` does. The sign-in stays in the memory of the
  driver. It reaches the store of the sandbox on the standard input of
  `vapor auth login --token -`, and that store lives in the driver
  process (`VAPOR_SECRETS_COMMAND`), so no keychain is involved. A run
  with no sign-in stops at its start with exit 2, and a run where `CI`
  is set stops there too.
- **The folder.** A run works in `/<prefix><run id>/root` and nowhere
  else. The prefix is `VaporSoak-`, or what `--drive-prefix` gives. A
  clean run removes the run folder from the account for good. A run
  that keeps its sandbox (a violation, `--keep`, a driver that failed)
  keeps the folder too, with a record under `.vapor/drive-runs/`.
  `./scripts/clean.sh` keeps those records, and the first Google
  Drive run after a sandbox is gone, of the soak or of the e2e suite,
  moves its folder to the trash.
- **The other device.** It starts at most one operation a second, and
  makes no storm: a storm in the cloud is more than a thousand
  uploads. It sends the whole file for an append, as Google Drive
  takes no append. A restore takes the same object out of the trash.
  A change of mode is skipped, as Google Drive keeps no executable
  bit. The local side runs its whole load, storms included.
- **A busy account.** The other device tries a call four times, 3
  seconds apart, while Google says that it is busy. After an operation
  that failed so at every try, the driver waits 60 seconds. Three such
  waits are allowed, and the fourth stops the run with exit 1: the
  account is too busy for a verdict, and the report holds no
  violation for it. A change that failed after a try whose answer was
  lost (a time-out, a failure of the server) may have landed, so the
  model cannot know what the cloud holds, and that stops the run at
  once. A restore asks for its object first, and stops the run only
  when that look fails too.
- **Leaks.** The driver writes the report, the status file, and its
  own output without the tokens of the account, and a token that would
  have been in them is a `secret-leak` violation. At the end it
  searches every file of the sandbox and its own runtime directory for
  the tokens, and for anything with the shape of a Google token, which
  is how it finds one that the daemon got from a refresh. It searches
  its directory once more after the run folder left the account. A
  file that holds one is removed and is a violation. A frozen run
  keeps its daemon up for triage, so a file that the daemon writes
  after the search is not searched.
- **The cost.** The `drive` section of the report holds the requests
  that the driver sent and the requests that the daemon sent, each in
  total and in a minute. The daemon logs each request at debug level,
  and the driver counts those lines in the log and in its rotated
  files. A refresh of the access token is not counted. When rotation
  may have dropped a file, `daemon_requests_complete` is false and the
  count is a lower bound. Each phase of the report holds its own
  requests too (`drive_requests`: the driver's, the daemon's, and both
  in a minute of the phase).
- **Quota units, minute by minute.** Each phase of the report holds
  `drive_minutes`: for each minute from the start of the phase, the
  quota units, the rate-limited answers, and the requests by kind, of
  the daemon and of the driver. The console names the busiest minute
  of each. The last minute of a phase can be short.
  - The driver reads both counts every 10 s, so the figure of a minute
    is exact to one read: what was sent between two reads is in the
    minute of the later one. Nothing is read while the oracle checks a
    phase, so all the requests of that check are in the last minute.
  - The daemon's counts are the request counts of
    `vapor status --json`. A daemon that a crash restarts counts from
    zero. What its old process sent after its last read is lost, and
    the minute says `daemon_lower_bound`.
  - The driver counts each request to Drive that it sends, as a
    provider counts its own (`vapor_providers::gdrive::count_request`).
    A refresh of the sign-in is not counted.
  - The units count every request sent, whatever its answer. A
    rate-limited answer is a request that Google refused for its rate
    limit or its quota, as the provider classes it. A request that
    never reached Google, as in a cut of the network, counts as sent
    and costs no quota, so a minute with a cut says `network_cut`.
  - A minute in which the driver alone uses more than 81 250 units is
    a `request-budget` violation: a quarter of the 325 000 units that
    one user of a project may use in a minute. The daemon has no cap
    (coordinator, 2026-12-07).
  - The limit and the costs are Google's figures, and Google can
    change them. They were read on 2026-12-07 from the page of the
    Drive API quotas, and live in one table for every dev tool,
    `tools/e2e/src/drive_quota.rs`. A list and a read of the changes
    feed cost 100 units, a download 200, a create, an update, a
    deletion, and an upload request 50, a get and any other request 5.
    That a part sent to an upload session costs 50 is an assumption:
    the page names no cost for it.
- **The cut of the network.** With `network-cut`, the daemon reaches
  Google Drive through a proxy that the driver runs on loopback.
  `HTTPS_PROXY` names the proxy in the environment of the daemon
  process alone: the driver, the other processes of the host, and the
  settings of the system keep their route, and no setting of the host
  changes. The proxy carries TLS tunnels (`CONNECT`) to the hosts of
  the Google APIs and nothing else, so it sees no request and no
  token. A cut closes every open tunnel and refuses new ones for 60 to
  300 s, while the other device goes on. A cut needs room in the run
  for its longest hold and the ten minutes after it. The first phase
  of churn with that room has a cut. A later phase has one only when
  the cut before it was judged. A daemon that runs through a cut keeps `running`, and its
  reason says that the cloud cannot be reached now. A daemon that a
  crash restarts during a cut says `starting`, with that reason, until
  a check of its cloud folder gets through, once a minute. A cloud that
  cannot be reached is no error: during the cut and for 90 s after it,
  the driver allows `starting`, never `error`. A frozen run
  keeps its daemon, which loses its route when the driver exits.
- **SLO-4.** The daemon logs each failed attempt at debug level, next
  to the line of the request: an attempt that reached no server, met a
  rate limit, or met a server error. A refusal that is an answer (a
  missing file, a changed precondition) is no failed attempt. The line
  names the method, the endpoint with no id and no query, and the
  outcome (`unreachable` or the status), and holds no token and no
  URL. For each cut, the driver counts the attempts and the failed
  attempts during the cut and in each of the ten minutes after it
  (`drive.network_cuts` in the report). A cut with no attempt that
  got no answer is a `network-cut-unseen` violation: the cut did not
  reach the daemon, so nothing was measured. A rate limit or a server
  error is an answer. In the tenth minute after the
  route came back, fewer than 5% of the attempts may fail, or the run
  has a `failed-attempts` violation. `slo.failed_attempts_recovered`
  is true when every judged cut passed, and empty in a run with no
  judged cut. A run that ends less than ten minutes after a cut notes
  that the cut was not judged. A run with `network-cut` that judged no
  cut has a `network-cut-unjudged` violation: SLO-4 has no verdict.

The oracle reads the cloud folder after each phase with requests of
its own, one for each folder, and with none of the rules of the
provider: a second object at a path shows, and so does a document of
Google, which the workload never makes. A listing gives an MD5 for
each file, so the
model keeps the MD5 of every content it made, and checks 1 to 6 run on
the listing as they run on a tree. Two checks belong to Google Drive:

7. **Every name syncs.** No two objects have one name in one folder,
   and no name is one that no path can hold (`folder-names`). The
   workload makes neither.
8. **A removal goes to the trash.** Each file that left the listing
   since the phase before is asked for by its id, with the folders
   above it. In the trash it is fine. When Google has no object of
   that id, the file is gone for good (`gone-for-good`). A live object
   outside the cloud folder left the folder that syncs
   (`left-the-folder`). A live object in the folder that the listing
   did not show is `listing-missed`.

The listing cannot show the executable bit, a modification time, an
old revision, or an object that came and went inside one phase.

Three faults and two loads do not run on Google Drive. The driver
refuses each one with its reason, and `--faults all` leaves them out:

| Refused | Why |
|---|---|
| `disk-full` | It fills a volume, and Google Drive has none: the quota of the test account is shared with every other run. |
| `cloud-root-permissions` | It cannot happen: the owner of a folder in Google Drive always keeps access to it. |
| `cloud-root-vanish` | It renames the folder, which keeps its id in Google Drive, and the e2e suite covers that case. |
| `bulk` | It makes thousands of files in a phase: more requests than the shared test account takes. |
| `large` | It writes files of 96 MiB again and again: more than the shared quota of the test account holds. |

`network-cut` is the other way round: it runs on Google Drive only. A
run with a cloud folder on a disk refuses it, as a folder on a disk
has no route to cut, and `--faults all` leaves it out there.

`--cloud-image-mb` is refused too, and `--verify` cannot read the
cloud side of a Google Drive sandbox: the report holds the verdict of
its last phase. A Google Drive run never runs in CI: `soak.yml` and
`perf.yml` have no such step, and the driver stops at its start when
`CI` is set.

## Reading a violation

A violation names its kind, the path, and the detail: which side, which
version, how many bytes, which hashes. The triage order:

1. `ops.jsonl`, filtered on the path: which side wrote which version
   when, and which faults fired around it.
2. `home/logs/vapord.log` and `daemon-logs/` around those timestamps:
   what the daemon decided (a keep-both, a refused delete, a retry).
3. The trees: the file's header line names its version.
4. `vapor status --json` and `vapor diagnostics --json` against the
   frozen daemon (`export VAPOR_DIR=<sandbox>/home`).

The model is the specification, not a suggestion. A violation is a
finding until a person decides otherwise; the driver and the model are
never edited to make a run green. The one legitimate reason to change
the model is a documented product rule it does not encode yet (the way
mode-only changes are excluded), and that change comes with the doc
pointer.

## Sandbox discipline

The same rules as Tier E2E: everything under `.vapor/e2e/`, never
`~/.vapor`, no service install, no app launch, no network with the
filesystem provider. A disk image, for the cloud root, the local
root, or both, is created and mounted under the sandbox with `hdiutil`,
on a virtual Mac only, and detached by the driver or by `clean.sh`.

## Where the long runs happen

Locally, a run of a few minutes is a smoke check; the runs that find
things take hours of cells. The `soak.yml` workflow is a gate of the
release pipeline: `prove.yml` calls it next to `lint`, `test`, and
`perf`, and a release ships only after every cell passed on every runner.

A cell waits most of its time for its own daemon, so ten of them side by
side leave most of a machine free. `./scripts/soak.sh --cells <list>` runs
them so; the names of the cells are in that script. The workflow has two
kinds of machine:

- **`long`**, one on `macos-latest` and one on `ubuntu-latest`: each of the
  six cells one time, 45 minutes. The `large` load needs up to 35
  minutes for its first cycle of phases, and `bulk` up to 19, and the
  check of the memory judges nothing under 40 minutes.
- **`short`**, one on macOS and eight on Ubuntu: eleven cells of 15
  minutes each, of the four kinds that finish a cycle in that time. Only
  one cell with a disk image runs on a machine at a time, so three of the
  four `mixed` ones on macOS run without the full disk. Most
  faults that a soak found needed two events close to each other and no
  old tree, and cells side by side bring many seeds in the same time.
  With more cells on one machine each wait for a daemon gets longer, by the
  rule of the e2e suite (`--side-by-side`): 30 s for a start become 120 s
  with eleven cells. A start of more than 5 s has a line `slow start` in the
  log of the cell, and the DEBUG lines of the daemon log say which step it
  waited for.
  On 2026-12-30, 5 of 70 starts of eleven cells on one macOS runner took
  7, 8, 18, 19, and 34 s, each after a kill, and the wait was in the opening
  of the state database. The check of its pages is not the reason: it took
  1.4 s at most there, and 11 ms for the 20 MB of 20,000 files on a quiet
  Mac.

Five of the six cells are the same on both systems. The sixth is
`two-way` with the `mixed` load: on macOS with every fault, and on Linux
with every fault but `disk-full`, which needs the `hdiutil` image (a
`tmpfs`-backed image for Linux is open work). A macOS cell has its local
root on the runner's default volume, which folds case, and an Ubuntu
cell on one that does not, so a change of capitals in a name is another
operation on each runner.

The first seed comes from the id of the run and its attempt, and each
cell of a run takes one of its own. A repeat of the failed jobs alone
keeps the seeds, because the job `plan` does not run again. A repeat of
`soak / plan` runs every cell with other ones. The name and the seed of
a cell stand at the start of each line that it prints, and the last
lines of a job say which cells are red.

The workflow also runs by hand through `workflow_dispatch`, with the
length of the cells, the number of short machines, a first seed, the
systems (`all`, `macos`, or `linux`), and one cell or all. It never runs
on a schedule. `linux` alone leaves the macOS runners to the open pull
requests, and one cell replays a seed that found something:

```
gh workflow run soak.yml --ref <branch> -f systems=linux -f duration=2h -f seed=42
gh workflow run soak.yml --ref <branch> -f systems=linux -f cell=push-only-mixed -f seed=42
```

`scripts/perf.sh` runs one bounded cell in the
same pipeline, asserts the SLO checks on its report, and then runs
the latency suite, which shares the driver's crate and none of its
workload
(`docs/performance/acceptance-budgets-and-benchmark-harness.md`).
Windows joins
the matrix when the daemon's native watcher ships there.

The Google Drive cell runs in `./scripts/release.sh`, by hand on the
release commit and never in CI: two-way mode, steady load, seed 6, 30
minutes, `--throttle walk`, and the faults `crash`,
`crash-mid-transfer`, `freeze`, `pause-resume`, `throttle-walk`,
`config-reload`, and `network-cut`, which judges SLO-4. The gate checks
the sign-in of the test account before its first leg, and the cell
stops at its start when there is none
(`docs/operations/release-process.md`). After it come 15 minutes of
rounds of a person on Google Drive, with two people and seed 7.

A host that cannot run a cell does not fail it. Before provisioning,
the driver checks the needs the cell cannot do without (the daemon's
native watcher, Unix signals for the crash and freeze faults, a disk
image for the disk-full fault or a root on one) and exits with code 3 naming each
unmet one; `./scripts/soak.sh` reports the skip and exits clean, the
way the e2e harness skips a scenario by name. With `--no-skip`, an
argument of the wrapper alone, the skip is a failure and the wrapper
exits 3. The release gate passes it to its two Google Drive cells and to
`./scripts/perf.sh`, so a leg that did not run fails the gate. Exit 1
is a run that found something, exit 2 a bad invocation or a
provisioning failure.
