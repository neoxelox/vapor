# Testing strategy

Authoritative reference for how Vapor is tested. The policy summary lives
in `AGENTS.md §9`; this document is the full taxonomy, per-module
expectations, and discipline rules.

## Why testing matters here

Vapor is coded autonomously. The coding agent's feedback loop is
whatever the tests tell it, on its machine for the ones of the change
and on GitHub for all of them. If tests are slow, flaky, or
miss the invariants that matter, the agent loses signal and regresses
silently. So:

- Tests must be **fast** enough that every pull request runs them all.
- Tests must be **deterministic** so a failure means a bug, never "try
  again".
- Tests must cover **real behavior**, not trivial restatements of
  code. A thousand trivial tests are worse than a hundred well-chosen
  ones.

The bar is quality over quantity, but in this project quality also
means breadth, because the engine has complex concurrent behavior
that silently-wrong code can introduce.

## Taxonomy

### Unit tests (Tier 1; every PR)

Module-colocated tests for pure logic. One or two tests **per
invariant**, not per function. Use `tempfile::TempDir` for filesystem
work; never touch the user's `VAPOR_DIR`. Use test-injectable clocks;
never `thread::sleep` for timing.

Target modules with heavy coverage expected in `core/daemon`:

- `debounce.rs`: quiet-window behavior per extension class; coalescing
  under burst; tick cadence; a file whose writes never pause counts as
  waiting for its writer once it waited longer than the longest quiet
  window, and a removal never counts.
- `scheduler.rs`: superseding semantics; dirty-while-running;
  completion disposition.
- `throttle.rs`: input-to-state mapping; per-state caps; hysteresis
  and min-dwell; a state held by its min-dwell gives the reason it was
  entered for, in the past tense, and never the reason of the state
  that comes next.
- `workgate.rs`: permit issuance and release; permit-id allocation
  (including wrap-around); reconfigure semantics.
- `retry.rs`: backoff math; jitter bounds; rate-limit floor honoring.
- `storm.rs`: threshold detection; defer window; compaction.
- `state_migrations.rs`: a way over two made-up versions that keeps every
  row; a kill in the middle; a step that fails; no room for the copy; what
  goes aside. `tests/published.rs` opens what each published version stored
  (`tests/published/`), and is red when a stored format changes with no way
  from it.
- `state_db.rs`: schema versioning; lease recovery; retry-slowdown
  persistence; corruption guards; bounded durable fields.
- `reconcile.rs`: idle-bias; slice yielding; boundary clearing.
- `executor.rs`: stage transitions; permit handoff; admission capacity
  math; provider-job dispatch/harvest (the pool runs inline:
  synchronously at dispatch, in tests so ticks stay deterministic;
  the tests that turn the worker threads on also assert that the
  thread that drives the ticks read no file content); an upload or a
  download that meets a cloud object with an op-id of this device
  that the index row does not hold tells the provider, whatever the
  local file holds; content of another writer and a path with no base
  give no call; a save that follows a recorded upload of this install
  with no recorded outcome goes over it with no copy, every other
  writer keeps both, and a record leaves with the next outcome of its
  path and proves nothing once the row is newer; a `push-only` upload
  sends nothing that the cloud holds
  already; a row with no remote time lets the content decide, never
  the tag; the move of a folder that this device renamed waits
  for a deletion that is in work under its old name, and is given up
  for an upload that is in work under its new one; an upload whose file
  changed while it was read waits with no try spent, is due with the
  next event of its file, is read one time for each step of its
  wait while the file goes on changing, and takes its op-id out of
  the record of the uploads of the path.
- `runtime_file_moved_over_tests.rs`: another file with the size and the
  date of a synced one takes its path in eight ways, and the folder above
  moves in seven ways, at once or some seconds later. The cloud gets what
  is here then, on a volume with numbers and on one with none. Tier 1 runs
  a part, and the release gate runs every case (`scripts/perf.sh`).
- `runtime_change_time_tests.rs`: a program writes into a file and gives
  it its old size and date. Its folder got another name before, or took the
  one of another folder, and right after the write a folder above moves,
  another folder takes the path, or it leaves and comes back. The watcher
  reports the write, nobody does, or Vapor is stopped. The write goes up in
  each case. Tier 1 runs a part, and the release gate runs every case. A file
  that the user only opened is read one time, and it goes when another device
  removes it.
- `runtime_file_number_tests.rs`: another file with the size and the
  time of the synced one is an edit in each mode, a thousand equal
  copies ask the cloud nothing, a restore and a first number read no
  file, and a volume with no numbers gives the index none.
- `local_hash.rs`: which local files a worker reads (the quick check
  and the size decide); a hash is not used for a file that changed
  after it was read.
- `provider_jobs.rs`: pool modes (inline vs worker threads); probe
  shapes; transfer hold/resume; generation-based cancellation; a
  session that moves more than it said was left, or nothing step
  after step, fails instead of running on.
- `follow_ups.rs`: a record of work that a provider owes is stored
  until the provider reports its end; the stored records go back to
  the provider at a start, and the ones it does not take are
  forgotten; a provider gets its own records only, and the adoption of
  a cloud folder ends those of every other provider; the stand-in
  provider of a profile that does not run leaves them; the store is
  bounded.
- `remote_move.rs`: a file or a folder that got another name in the
  cloud is renamed with everything in it, and the index rows follow;
  a new path that is taken is never replaced; work that is queued
  under the old path stops the rename; a name that both sides changed
  stays as the sync mode says; an entry that this device removed, or
  that two entries could be, is not paired; a folder that this device
  renamed is found from the folder next to its old name and from one
  file under its new name, a folder that is out of sync is not, and
  the answer for a pair of folders is kept until it is forgotten.
- `remote_ids.rs`: a start hands the provider the id of each synced
  file and folder, and leaves out a file that syncs under another
  name.
- `path_filter.rs`: gitignore/vaporignore precedence; nested discovery;
  an ignore file is read exactly where its folder syncs, and a hidden
  folder is never listed; one table of spellings for a volume that folds
  nothing, the Unicode forms, and capitals too; equal ignore files share
  one list of rules, and a change of one file makes one list new.
- `rule_glob.rs`: each sign of a rule means what it means in git; the
  table of the test holds the answers of `git check-ignore`.
- `rule_pattern.rs`: a random glob names what it names in the `globset`
  crate.
- `event_intents.rs`: compaction; deferred markers; bounded caps.
- `fs_events.rs`: bridge discipline (platform watch events →
  normalize → filter → recorder); rejection of a path behind a link; path
  normalization invariants; one real-watcher bridge round-trip.

In `core/shared`:

- `runtime_paths.rs`: `VAPOR_DIR` resolution order; permission
  application on Unix; Windows fallback.
- `paths.rs`: the shared `canonicalize` never returns a Windows verbatim
  (`\\?\`) path; verbatim disk / UNC prefix simplification. Windows leg
  only, since no other OS produces such paths.
- `logging.rs`: log level parsing; sensitive-key redaction; inline-
  secret redaction; graceful fallback on log-file failure.

Every other crate carries the same expectation: `core/platform`,
`core/lifecycle`, `core/ipc`, and `core/cli` each ship tests with their
logic.

### Integration tests (Tier 1; every PR)

Compose multiple modules and drive them through the tick-based test
harness that already exists in `DaemonRuntime` (see `runtime.rs` test
module: it is the template).

Priority scenarios:

- Local write propagates through debounce → scheduler → durable queue
  → staged executor → provider upload against the real filesystem
  provider (the `BidirectionalFixture` manual-feed harness in
  `runtime.rs` is the template).
- Remote create/modify/delete propagates through poll → durable intent
  → download/apply, including keep-both conflict copies and the
  deletion-preservation guard.
- Restart recovery with pending intents and in-flight leases; no
  duplication, no loss.
- The work a provider owes for an upload is saved in the tick, and in
  the write, that saves the sync index row of the upload, and the
  runtime that is built next on the same database hands it back.
- Throttle transitions during real work (`Suspended` halts new
  admission; running work completes cleanly or yields at the next
  slice checkpoint; chunked transfers hold at their checkpoint), and
  sync that goes on in `Light` and `Throttled`: a scan starts, a
  compacted folder is released, and the measured CPU ceiling takes
  workers away and gives them back.
- The resource ceilings in the composed daemon
  (`core/daemon/tests/resource_ceilings.rs`): a budget (the defaults,
  `cpuPercent` 5, `memoryPercent` 5), a workload (an idle device, a
  user at the device, a burst of work), idle boost on or off, and the
  lowered value written for the daemon or in a profile. Each cell
  checks the ceilings that hold, the throttle state, the worker caps,
  and the cache trim, and that the work reaches the cloud with sync
  never stopped. More cells hold where the CPU thresholds and boost
  meet: the daemon's own load never trips the thresholds of how busy
  the device is, a daemon over even the boosted ceiling is throttled
  at it and keeps boost, and a user who comes back snaps the ceilings
  to base in the same tick. Which cells run and why the others repeat
  them: `docs/performance/acceptance-budgets-and-benchmark-harness.md`.
- Storm-scale event bursts stay bounded; compaction triggers and the
  reconcile marker takes over.
- Reconcile is interruptible at slice boundaries and on throttle
  changes.
- Retry slowdown is restored from durable state after restart.
- Self-write-cache suppresses echo uploads of our own remote writes
  (and echo downloads of our own uploads).
- Sync-mode gates: pull-only reverts local divergence instead of
  uploading; push-only restores remote divergence instead of applying.
- Multi-profile runtime preserves isolation (own DB per profile,
  shared workgate caps, blast-radius containment on a panicking
  profile).
- The reconcile boost re-polls the remote feed.
- A download that the scan of a start asks for while a program still
  writes its file in a cloud folder on a disk waits, and starts with
  the report of the changes feed, not at the end of its retry delay
  (`core/daemon/tests/slow_writer.rs`, through the public runtime).
- A cloud folder on a disk that a profile left gets the file of a
  stopped deletion back, after a change to another folder and to
  another provider, with the disk away, with another disk at its path,
  and at the removal of the profile. The comparing area is named after
  the device id of the process, which the first caller sets, so these
  tests have a process of their own
  (`core/daemon/tests/left_cloud_folders.rs`).
- The events of the daemon's own writes. The runtime fixture has a
  stand-in watcher (`watching_the_local_tree()`) that reports what a
  real watcher reports after a download, a rename, or a move to the
  trash, so a test sees the echo and not only the user's event.
- A root that was swapped: no intent is leased and no cloud deletion
  is made while the local root is not the adopted one. A root that is
  swapped after that look, while the cloud is asked or a transfer
  runs, loses nothing either: a cloud deletion, a mirror removal, a
  download that lands, a rename for a cloud rename, the conflict copy
  of an upload, a rename that a scan makes, and an answer about a path
  move nothing in the other folder, and the trash stops at each of its
  steps. The tests swap the root from inside a provider
  call or from the hook of the trash, with the in-memory mounts: a
  black-box run cannot reach that moment.
- A link that is made on the way of a path after its work was
  planned: a download does not land through it, an upload reads nothing
  behind it, and a rename takes nothing from behind it and puts nothing
  behind it.
- A link at the name of a cloud file and of a cloud folder, in each
  mode, with and without index rows, to a place in the local root and
  out of it: the folder that the link leads to never changes. On
  Windows the test of the walk uses a junction, which needs no
  privilege; the runtime tests make symbolic links and run on Unix.
- A removal acts on a look of that moment. A cloud root that goes
  file by file removes nothing on this device, with the feed that
  reports each removal and with a scan that finds a file gone. A
  deletion waits while the cloud removes and goes on when it stops,
  the bound ends the wait of a cloud that never stops, and after a
  start no queued deletion is applied before the feed answered and
  was quiet. A read after the quiet that fails is no answer, and it
  comes again at the cadence. A file that left the cloud after its
  folder got another name there leaves this device too. A cloud
  object that another device wrote after the probe
  of its deletion stays, and so does a folder that got a file after
  its listing. A local folder is not removed on an answer that is
  older than an upload into it. The rows under a folder that left
  both sides go with it, and they stay under a cloud folder that a
  mounted disk keeps.
- An install with no usable configuration syncs nothing and creates
  no folder.
- Config reload mid-work does not lose in-flight intents.
- An upload lands only the bytes that the planner hashed
  (`core/daemon/src/executor.rs`). A file that is saved between its
  hash and its upload, with the answer of that upload lost, gives one
  writer no conflict copy. The engine asks no provider for a file
  whose size or time changed since its hash. An upload whose stored
  hash is not the planned one is recorded as the cloud holds it and
  is sent again. A file that is saved while its cloud object moves
  after a rename, with the event of that save lost, goes up at the
  next reconcile.
- The Google Drive provider under the engine. A daemon test builds
  the provider on the scripted transport (`drive_fixture` in
  `core/daemon/src/executor.rs`) and runs an intent through the
  executor: an upload of a file that was saved after its hash sends
  no byte of it, and a create whose record a kill lost is told to the
  provider at the look of the engine and checked at the next poll.

The provider contract suite
(`core/providers/tests/provider_contract.rs`) runs every case against
four backends: the filesystem provider, the same provider without
extended attributes, an object-store mock with no tags and no ids, and a
mock with ids in the shape of Google Drive. A backend has ids for every
entry, for its folders only, or for none. An id is unique, the same in a
listing, a lookup, and a transfer, kept by a move and an overwrite, and
new for a name that is free again. On every backend, an upload whose
file is not what the request planned lands nothing and keeps the object
and its tag, and a completed upload reports the hash of what the backend
holds. The two mocks have a store that can hold other bytes than it was
sent, so the suite also holds that case: the outcome says what the store
holds, and the upload completes. On every backend a deletion removes
only the object that the caller saw: a file that changed since stays at
its path, a folder that holds an entry stays, and the object that was
seen goes. The filesystem provider also keeps a link that has the name
of the file that the caller saw.

Cloud-provider logic (Google Drive) is tested offline in Tier 1,
through the injectable `HttpTransport` seam: `ScriptedHttpTransport`
scripts exact HTTP responses (including rate limits, 401s,
resumable-upload `Content-Range` handshakes, and changes-feed pages)
and records requests for assertion. The tests of another crate get
it through the `scripted-transport` feature of the providers crate,
which the daemon turns on under `[dev-dependencies]`. No build that
ships has the feature: `scripts/rust/build.sh` reads the features of
the build that ships and fails when it is there. No Tier 1 test may
contact the network. The real service is the job of the Google Drive mode of Tier
E2E (below). The answer to a rate limit is tested here only: Google
gives one after a flood of requests, and the test account is shared.

Integration tests must stay fast. Each test uses its own `TempDir`,
cleans up automatically, and avoids real network. Fixtures with
thousands of files belong to Tier 2 perf runs, not Tier 1.

### Tables of what happens at one folder (Tier 1 one case of each kind; release gate all)

`core/daemon/src/runtime_same_folder_tests.rs`. Each state of the cloud (the
folder as before, moved, emptied, or removed, with and without a new entry at
its place) meets each state of this device (the old folder, a new one, a copy,
a file, nothing), with and without a move that the cloud is owed, by the feed
and by a scan, and in both mirrors. One check holds for all 406: no content
that somebody wrote is lost, the work ends or asks, and both sides are equal.
Tier 1 runs 90 of them, the same ones each time: in `two-way` each of the 56
pairs of states one time, with the other choices by turns, a quarter of the
pairs in each mirror, and each case that found a fault. No pair of two choices
is left out in `two-way`. `scripts/perf.sh` runs all in four forms: as it is, with a
cloud that gives ids for its folders only (a folder on a disk), with one that
gives none (exFAT, a share, and Windows today), and as on a volume that does not
tell two folders at one path apart. A copy counts as the old folder in the last
form, so for a copy it asks for less: each content is on a side or in a trash.
One form names its known gaps (`is_a_known_gap`): 16 of the 406 without ids. A
named gap that is none any more makes the table red.

More tables work the same way. `runtime_folder_into_itself_tests.rs` has seven
small ones of a folder that a move would put into itself, with 142 cases, 45 of
them in Tier 1. `runtime_cloud_rename_tests.rs` has two. The one of another
folder at the old place, where only the files tell the two apart, has 80 cases,
20 of them in Tier 1. The one of what the user does after both sides moved an
entry back has 72, and Tier 1 runs 20 of them too. In all of these, Tier 1 runs
each kind of each choice at least one time. A test counts the cases of each
table, and it is red when Tier 1 leaves out a kind.

### The work of real tools on Google Drive (Tier 1 a few seeds; release gate minutes)

`core/daemon/src/runtime_drive_model_tests.rs`. The daemon runs with the real
Google Drive provider and its worker threads, against a Google Drive in memory
(`HttpTransport`). A seed chooses what 17 kinds of tools do on this device and
on another one (a package tool, a switch of a branch, an archive, a backup that
comes back, a swap of two names, an edit in place that keeps the date), and
which of the waiting requests goes on next. So requests overlap as they do on a
network. In a third of the seeds requests fail, lose their answer, or are done
seconds later. The feed can be late, and the daemon can stop. With
`VAPOR_DRIVE_MODEL_AWAY` this device is away for hours in some seeds, while the
other one works on.

At the end both sides come to rest, and a whole scan runs. Then these hold:

- No content is gone that nobody removed or replaced: it is on a side, or in the
  trash of this device. With `VAPOR_DRIVE_MODEL_STRICT` the trash does not count.
- Both sides hold the same files.
- The work ends, none of it stays failed, and no thread of the daemon panicked. A run
  that takes more than two minutes has no end: it is red, with what each thread does,
  and a new thread takes its place.

The test keeps a ledger of each file, and not only of the contents. A file is gone
only when a person removed or replaced it, and never while it still stands
somewhere. An act of a person stays open until Vapor has carried it to the other
side. In that time an edit can go over a copy of the version that it began with,
and a removal can take an equal copy along. Both are what the user asked for. In the
cloud, a removal takes only an object that an index row named at that name, or that
Vapor sent: an equal one that another device puts there is a file of its own. A move is
no removal: it never excuses the loss of the file that moved.

Two equal files are two cloud objects, and the versions, the comments, and the
sharing of a file belong to its object. So the test also sees when the user only
renamed two equal files and one of them has the object of the other one. That fault is
open in Vapor. Such a run counts on its own and is not red, also when one of the two
files went to the trash of this device by it and the text of both stands on both sides.

A person sees fewer files than the ledger could count, so it follows what a person
means. A tool copies a folder, removes it, and puts the copy in its place: the copy is
the original again. Two files with one text swap their names: nothing changed at either
name. A removal explains the loss of its file until Vapor carried it, however long that
takes, and of no other file after that. A save over an equal file of another device is
a loss when Vapor itself took the old file away from that name before.
When this device has the newer file and Vapor keeps the older version of the cloud as a
conflict copy, the user has that version there from then on, also when another file has the
same text. A save at the name takes nothing from the copy. The copy is still that copy when
its folder gets another name, or comes back from a backup. When the user removes it, the
version is gone as soon as the other device saves over its object or removes it.
A removal of a folder can stop in the middle, when Vapor makes a file in it at that moment. The
user removed the files that went, and not the ones that are still there.

Next to the seeds, the file forces the orders in which a file was once lost. Tier 1
runs a part of its longer tables, and the release gate all of them.

**What it does not see.** It does not ask if a file is at the right place: a move
that takes the wrong cloud object is silent as long as each content is still
somewhere. When several files have one content, only their number counts. After a
person removed or replaced a file, an equal file at the same path counts as that
one for 30 seconds more, and as long as Vapor has work there. The hours of an
absence do not lengthen that. When another device
removes a folder, a file that Vapor put into the trash from there less than a
minute ago goes along. A file that is old until the next whole scan is told and
not red (`VAPOR_DRIVE_MODEL_LATE`).

**What the stand-in copies from the real service** (measured, see
`provider-onboarding.md`): what a folder in the trash holds reads as live for
2.5 seconds, two objects can have one name, no write is conditional, each write
gets its own time, each answer has a `Date`, and a folder does not go into itself. While the device sleeps, the
clock that measures a time stands still for the provider, as on a Mac.

**A red seed.** The threads of the daemon take part, so the same seed can have
another order the next time and be green. The run that was red prints all of it:
each step, each request, the log of the daemon, and the work in hand. How to read
it, and which causes are known: `docs/development/runbook.md` (A red run of the
random work on Google Drive).

| Variable | What it does |
|---|---|
| `VAPOR_DRIVE_MODEL_SECONDS`, `VAPOR_DRIVE_MODEL_SEEDS` | Runs seeds for that long, or that many. Without both, 8 seeds run |
| `VAPOR_DRIVE_MODEL_SEED`, `VAPOR_DRIVE_MODEL_THREADS` | The first seed, and how many runs go on at the same time |
| `VAPOR_DRIVE_MODEL_ORDERS` | In how many orders the requests of each seed run. With more than one, only seeds with work on both sides and at least 12 steps run |
| `VAPOR_DRIVE_MODEL_LIST`, `VAPOR_DRIVE_MODEL_LIST_PART` | Runs the programs of a file in place of seeds, each one in `VAPOR_DRIVE_MODEL_ORDERS` orders. `3/10` is the fourth of ten parts of that file. `core/daemon/tests/drive_model_red_runs.txt` has each program that was ever red |
| `VAPOR_DRIVE_MODEL_FAULTS` | Each seed has requests that fail, and one in this many writes loses its answer or lands late. Without it, a third of the seeds has such requests, and there one in 12 fails in some way |
| `VAPOR_DRIVE_MODEL_AWAY` | In one of this many seeds this device is away for 1, 30, or 72 hours: stopped, asleep, or with no connection. It mostly leaves with a write on its way. The other device works on, and in one of four such seeds the old place in the feed is lost |
| `VAPOR_DRIVE_MODEL_PARTS` | In one of this many seeds each upload goes in two requests, as a large file does: one opens it, and one brings the content |
| `VAPOR_DRIVE_MODEL_AGAIN` | In one of this many seeds the user also saves one file two or three times and then gives it another name, with other work, and maybe a stop or an absence, in between |
| `VAPOR_DRIVE_MODEL_STRICT` | Each file counts, also when its content is in another file or in the trash of this device |
| `VAPOR_DRIVE_MODEL_LATE` | A file that is old until the next whole scan is red too |

Tier 1 runs the same 8 seeds each time. New seeds are the work of `search.yml`. It
counts strictly, and some acts of a person look like a loss to the strict count, so
about 8 seeds in 100 000 are red with no new fault. The colour of one run says little
for that reason.

- **In each release** `prove.yml` runs about 300 000 new seeds, and
  `./scripts/search.sh` judges them. Each red program runs 2 000 times more, here and on
  the last published release. The job is red when a program is red more often here than
  there, by more than chance, and also when far fewer programs are red than usual: a
  test that sees nothing must not make a release green. For `1.0.0-alpha.3` alone a new
  loss is named and does not make it red (`docs/development/runbook.md`). A new fault in 1 of 100 000
  programs makes it red in about 85 % of the releases, one in 1 of 500 000 in about
  a third of them.
- **Between two releases** somebody starts a large search on `main` by hand and reads
  each red run (`docs/operations/release-process.md`).

When the test learns to explain more acts of a person, fewer seeds are red. Count
again then, and change `RED_IN_100_000` in `scripts/search.sh` in the same change.

### Property tests (Tier 1; every PR, bounded case count)

Via `proptest` (`core/daemon/tests/properties.rs`). High-value
invariants where random inputs catch the edge cases humans miss. Each
property runs **256 cases** by default, enough to catch bugs and fast
enough for the Tier 1 budget. `PROPTEST_CASES` raises it, and the
release gate runs each property 4 000 times (`scripts/perf.sh`).

Properties that exist:

- **Path normalization**: any generated event path (`../`, `./`,
  doubled separators, an absolute path elsewhere) is either accepted
  and lies under the watch root once normalized, or rejected; a path
  rooted elsewhere is never accepted.
- **Scheduler superseding**: any sequence of upserts collapses to one
  pending intent per path, the intent's kind matches the latest
  upsert, and draining claims each path once.
- **Retry backoff monotonicity**: the exponential base never shrinks
  between attempts (allowing for the symmetric jitter band), the delay
  is never zero, and it never exceeds `RETRY_MAX_DELAY_MILLIS` plus
  its jitter.
- **Durable-queue order**: intents of one priority are leased in the
  order they were stored, whatever their paths and the size of a
  lease batch, and each one time.
- **Conflict copy names**: the name of a copy gives back the file it
  is a copy of, the device, the time, and the sequence number of a
  name that was taken, and the copy stays next to its original.
- **Throttle monotonicity**: of two readings of the device where the
  second is at least as bad in every condition (battery, Low Power
  Mode, heat, CPU load, network errors, a user at the
  device), the second gives a state that is at least as strict, and no
  cap that is wider.
- **Ignore-rule precedence**: the rules of the configuration, of a
  `.gitignore`, and of a `.vaporignore` decide a path as one list in
  that order, so the place a rule is written changes only its place
  in the list; the last rule that names a path decides it, and nothing
  under an excluded folder comes back, as in Git.
- **Spellings of one name**: when the rules hide one spelling of a name
  and show another that a volume takes for the same name, the filter asks
  for a look at how the disk spells the path. It runs on a volume that
  folds capitals, over rules of each form and names with capitals, both
  Unicode forms, and letters that fold to others (`ß`, the sigmas, `ﬁ`).
- **IPC handshake**: the daemon serves a peer exactly when each side
  reads the other: the peer's version is one the daemon supports, the
  peer supports the daemon's version, and the two are at most one
  apart. Any other peer gets one `IncompatibleVersion` frame with both
  versions and no answer to its request. The camelCase and snake_case
  spellings of a hello give the same result.
- **Paced lanes**: whatever the throttle state, the ended jobs, and
  the rate-limit answers of the account do, the lane of small work of
  a paced provider stays between the slots of the state and six times
  the slots. A moment with an answer never widens it and takes at most
  half of it, and a halving comes only with a new moment after the first
  look.
- **Orders around an ignore rule**
  (`core/daemon/src/runtime_rule_order_tests.rs`): a rule comes and
  goes, the user removes, moves, and writes files, another device does
  the same in the cloud, the cloud is away, sync is paused, a transfer
  lands late, and the daemon stops and starts, all in any order. In
  `two-way`, the cloud then holds each file that left this device while
  a rule hid it, and the device comes to rest. Each case runs a daemon,
  so Tier 1 draws 20 cases, the same ones each time, and the release
  gate draws new ones, a quarter of the count above. An order that lost
  a file stays in the same file as a fixed test.
- **Orders in a git repository**
  (`core/daemon/src/runtime/tests/repository_orders.rs`): commits, also
  one with more objects than a burst, a `git gc`, the removal of the whole
  project, scans, lost events, a file that cannot sync, a cloud that is
  away, and a stop or a kill of the daemon, in a project, in its submodule,
  and in a linked worktree, on this device or on another one. After each
  step each branch and each index on the other side has its objects there,
  and at the end no work waits. A commit that another device makes while this one
  still takes in the one before can be here before its objects, and at the end
  it has them. Tier 1 draws 16 cases, the same ones each
  time, and the release gate a quarter of the count above. It knows one
  device and its cloud folder: two devices that commit at the same time, a
  Mac that sleeps, and a real Google Drive are the work of other tests.

### Platform trait contract tests (Tier 1; macOS CI + each shipping OS)

Every trait gets a **parameterized contract suite** run against both
the in-memory fake and the real native implementation on each shipping
OS. This catches fake-vs-native drift, the single most likely source
of "works in tests, breaks in prod".

Every trait has one. `ServiceInstaller` runs
`core/platform/src/service/contract.rs` against the fake in Tier 1, and
against the native installer and the real launchd in a fresh Tier VM
guest (scenario `V28`): its native implementation registers real jobs,
which no test does on a contributor's Mac (owner, 2026-11-29). The Linux
job of `test.yml` runs the same body against the systemd of its user
(`./scripts/service-contract.sh`).
`AppInstall` does the same for the same reason
(`core/platform/src/app_install/contract.rs`, scenario `V97`): its
native implementation removes the installed app. The guest program
`vapor-service-contract` (`tools/vm`) runs both, and refuses to run on
a machine that is not a virtual machine. `TrashBin`, `ProxySettings`,
`MountTable`, `FilesystemCapabilities` (the tags of a file),
`IdleNotifier`, `PlatformMetricsSampler`, and `ProcessSupervisor` each
have one body
next to the trait that the fake and the native implementation run.
`SecretStore` runs its body against the
in-memory fake, the login keychain on macOS, and the external-command
store on macOS and Linux (a file-backed shell script standing in for
`pass`). `FsWatcher`
runs `core/platform/src/fs_watch/contract.rs` against the fake on
every host, FSEvents on macOS, and inotify on Linux: the body performs
real filesystem actions
(create, modify, rename, remove) under a throwaway root, and asserts
every delivered event is absolute, under the root, and plausibly
timed, that each action produces the kinds the engine accepts for it,
and that dropping the watcher disconnects the channel. The fake sees
no OS events, so the harness mirrors each action through a clone of
the watcher's channel; the native watcher gets nothing mirrored and
the OS is the source. Before its first action the body waits for an
event about a probe file, which proves the backend is live; it does not
sleep. A second body takes every permission off two folders of the
tree (Unix only) and asserts that the folders next to them still
report events, and that a folder that can be read again reports
events too.

Trait-specific invariants:

- `FsWatcher`: create → modify → rename → remove for a file, as the
  kinds the engine accepts for each; absolute paths under the root;
  the channel closes with the watcher.
- `ServiceInstaller`: an install registers the job and promises no
  start; a start runs a job that is stopped, and a second start keeps
  its process; a stop returns when the process is gone, also for a
  process that ignores SIGTERM; a kill ends a process that ignores
  SIGTERM; the status follows the process; a job kept alive gets a new
  process, and none after an uninstall; a second install keeps the job
  and its process; the process gets the arguments, the variables, and
  the output files of the definition exactly; an uninstall and a stop
  of a job that is not installed succeed, and a stop after an
  uninstall ends the process.
- `AppInstall`: a look finds each thing that an install left; rights
  that are dropped remove nothing; a removal of the login item leaves
  none and the rest whole; a removal takes the record, the
  command, and the app, and a second one succeeds; the command of
  another program stays; an app that is a link goes as a link, and the
  folder that it leads to stays whole.
- `SecretStore`: get-after-set returns the value; delete removes; list
  returns the keys we wrote.
- `PlatformMetricsSampler`: returned values are within their declared
  bounds; monotonic inputs produce monotonic outputs where the trait
  documents that.
- `IdleNotifier`: `user_active` flips correlates with synthetic
  activity.
- `FilesystemCapabilities`: `supports_xattr` is consistent with the
  underlying FS; xattr round-trip works when claimed to be supported;
  side-file fallback fires when not.
- `ProcessSupervisor`: shutdown handler fires on SIGTERM (or the
  platform equivalent).

### Concurrency tests

Most of Vapor's concurrency is tick-based, not free-running. The tick
abstraction (`DaemonRuntime::tick_with_inputs`) makes concurrency
testable deterministically **without** `loom` for 90% of the interesting
cases. Use it first.

Vapor has no `loom` test. "The `loom` task is closed with no build,
because the two types that it names hold a `Mutex` each" (owner,
2026-11-29; `docs/specs/2026-11-29-core-cli-round-four.md`): the
permits of `ThrottleWorkgate` and the drop count of
`BoundedFsEventRecorder` use no atomic, so `loom` has no memory
ordering to explore there.

### Performance regression tests (Tier 2; release gate)

`scripts/perf.sh` runs three parts against the release profile. The
property tests run at 4 000 cases each. One soak cell runs, and the
SLO checks in `docs/performance/acceptance-budgets-and-benchmark-harness.md`
are asserted on its report. Then the latency suite (`vapor-soak perf`,
`tools/soak/src/perf/`) measures what a user waits for through the
real `vapor` and `vapord`: one change at a time in both directions,
bursts, large files, the catch-up after a pause and after a stop, a
restart after a kill, a daemon with open questions, a fixture of
10 000 files with ten minutes idle after it, the scaling of changes
that arrive from the cloud folder, the provider against plain writes,
and, on a GitHub-hosted runner only, a crashed daemon that the
supervisor of an install starts again. Most cases run seven
times, or three times when they are heavy, and the median is their
figure; the budgets document names the few figures that are a
percentile, a maximum, or a window. Nothing runs a second time.

Each figure is checked against a budget, and a budget is data: the
figures that runs on one class of host measured, in
`tools/soak/src/perf/budgets.json`, and a rule that makes the limit
from them. The code holds no limit. A host with no measured budgets
prints its figures and gates nothing. The same document lists the
cases, the rule, and the budgets. Release gate only; not a PR gate.

Tier 1 keeps a small number of cheap **guard-rail** timing tests,
every one named `timing_guardrail_*` (the callback burst and deep-path
budgets in `fs_events.rs`, the debounce tick, the scheduler superseding
burst, the composed runtime tick, the IPC connect timeout, and the
provider session overhead in the contract suite). These
are not SLO tests; they exist to catch "someone accidentally made the
callback 100× slower" before it reaches the release pipeline. The name
is the triage rule: a flake in a `timing_guardrail_*` test on a
saturated CI host is a timing event, not a logic failure, and is
handled by rerunning the job, never by loosening the assertion in the
same breath as a logic fix.

### Snapshot tests for CLI (Tier 1)

Every `vapor … --json` command has an explicit shape test that asserts
the serialized output field by field (`insta` snapshots are an idea in
the backlog of `docs/tasks/core.md`). Wire-format drift fails the PR; an
intentional change updates the test in the same change set.

Commands to snapshot:

- `vapor status --json`
- `vapor version --json`
- `vapor doctor --json`
- `vapor service status --json`
- `vapor timeline --json` (fixed input)
- `vapor config get <key> --json`
- `vapor ignored --json`
- Every other `--json` command that exists at the time.

### End-to-end tests (Tier E2E; runtime-affecting changes)

`./scripts/e2e.sh` runs the real `vapor` + `vapord` binaries black-box
through the CLI, one disposable sandbox per scenario under the
repo-local `.vapor/e2e/` directory: real process boundaries, real
FSEvents, real durable DB, real IPC socket, real signals. The harness
is a Rust dev crate (`tools/e2e`, `vapor-e2e`) so the same scenarios
run on every OS job once its native traits exist; scenarios declare
what they need and skip by name elsewhere. Every scenario ends with the
tree oracle and the log-hygiene check. It is how an autonomous agent
verifies "the product actually works", not just "the modules are
correct". Fully sandboxed: never `~/.vapor`, never a host service
install, never the macOS app, no network.

`./scripts/e2e.sh --provider gdrive` is the one run that uses the
network. It runs the Google Drive scenarios through the same binaries
against the dedicated test account, with the harness as the other
device. It is a leg of `./scripts/release.sh` and the check for a
change to the Drive provider. It never runs in CI.

Required for any feature or fix that changes
behavior a user would observe through the daemon or CLI: the contributor
runs the scenarios of the change by name, and the pull request runs all
of them. When a change adds e2e-observable behavior, the harness gains a
scenario for it in the same change set. Full process, scenario catalog, and extension
discipline: `docs/development/e2e-verification.md`; policy summary:
`AGENTS.md §9.8`.

### Virtual machine tests (Tier VM; changes to the Mac app or its install)

`./scripts/vm.sh` installs the packaged installer in a macOS virtual
machine made with Tart and acts on the app as a user does: a click on
the menu bar item, a look at a window, a restart of the Mac. It is the
only tier that starts the Mac app, because the app registers launchd
jobs and a login item that would replace those of a real install on a
contributor's Mac. The harness is a Rust dev crate (`tools/vm`,
`vapor-vm`) with a small Swift driver that works inside the guest
through the accessibility API. A scenario finds a control in a window
by its accessibility identifier, compares a text of the app with the
English catalog, and keeps screenshots under `.vapor/vm/`.

The tier proves how the installed app behaves. It does not judge how a
screen looks: the project owner does that from the screenshots. With
`./scripts/vm.sh --e2e` it also runs the launchd round trip of Tier E2E and
each scenario of Tier E2E that attaches a disk image. A contributor's Mac must never run either. With
`./scripts/vm.sh --drive` it runs the app against the real Google Drive,
with the dedicated test account and never in a normal run. Full process
and scenario catalog:
`docs/development/vm-verification.md`; policy summary: `AGENTS.md §9.9`.

A few unit tests need a real disk that is mounted in a folder at one
exact moment: as the trash moves a folder, before a copy to a trash on
another volume, in an item that the purge removes, and over the folder
of an upload. A hook of the test attaches a disk image there. Those
tests are named `in_a_guest`, are ignored, and refuse to run on a Mac
that is not a virtual machine. `tools/vm/workloads/disks.sh` builds them
and runs them in a manual guest. The same cases run in Tier 1 against
the fake list of mounts.

The ones whose name ends in `on_a_card` attach an exFAT and a FAT32
image, and what a card does there differs between versions of macOS. So
`./scripts/cards.sh` runs them too, in a macOS job of CI.

### Soak tests (Tier S; release gate and on demand)

`./scripts/soak.sh` runs the real binaries under hours of seeded file
churn on both sides of the sync, with faults (crash, freeze, pause,
vanished cloud root, full disk, throttle walk), and after every phase
asks a model what both trees must hold: nothing lost, nothing
invented, both trees converged, one-way reverts honoured, contested
payloads both surviving. The first violation freezes the run with the
sandbox intact; `ops.jsonl` and the daemon log carry the evidence. The
driver (`tools/soak`) reuses the e2e harness library. One of its loads,
`--load person`, asks another question: short stories of what somebody
does with files on two devices, and both sides have to be right after
each one with no scan. Tier 1 tells ten of these stories against one
folder, which is a perfect sync, and the release gate 400
(`scripts/perf.sh`), so the stories themselves are checked. The matrix in
`soak.yml` is a release gate; one bounded cell is the Tier 2 gate
next to it. Full process:
`docs/development/soak-testing.md`. Never a PR gate: a soak is
evidence for the cells it ran, and the model is never edited to make a
run green.

### Fuzz tests (Tier 1 replay; Tier 2 runs)

`tools/fuzz` (crate `vapor-fuzz`) holds one target for each parser
that reads input Vapor did not write:

| Target | Parser | Entry |
|---|---|---|
| `ignore_rules` | the ignore rules: `preIgnoreRules`, `postIgnoreRules`, `.gitignore`, a nested `.vaporignore` | `EventPathFilter::for_watch_root` |
| `git_files` | an object of a git repository, the list of a pack, a change of an object, and an index | `git_objects::loose_object_in`, `place_in`, `changed`, `commit_in`, `tree_in`, `git_index::index_in` |
| `ipc_frame` | a frame on the socket and the request in it | `read_frame`, `serve_connection` |
| `config_file` | `vapor.json` | `load_from` |
| `event_path` | the path of a filesystem event | `normalize_event_path` |

A target is a plain function over bytes. It feeds them to the parser
by the entry that the product uses, and panics when the parser panics
or when its result breaks a rule of that parser: a frame read back
must equal the frame written, a rule that is last must decide, a
document written back after an edit must load the same. A target that
returns is a pass. The same functions run in three places:

- **Tier 1**: `tools/fuzz/tests/replay.rs` runs every file of
  `tools/fuzz/corpus/<target>/` through its target, on stable, in
  under a second. It also holds each corpus to 64 inputs, each no
  longer than the `max_len` of its target in `scripts/fuzz.sh`, and
  checks that the crate, the corpus, the cargo-fuzz crate, and the
  script name the same targets.
- **The bounded run on stable**: `./scripts/fuzz.sh --stable` edits the
  corpus with `proptest` (bit flips, splices, repeats, random bytes),
  4 000 cases for each target. It runs on any host.
- **Tier 2**: the `fuzz` job of `perf.yml` runs `./scripts/fuzz.sh`,
  which drives the same functions under libFuzzer (`cargo-fuzz`,
  `tools/fuzz/libfuzzer/`) for five minutes each. That crate is outside
  the workspace and needs a pinned nightly toolchain, which only this
  job installs (`docs/development/toolchain-baseline.md`). The four
  parsers compile the same code on macOS and Linux, so a run on the
  Linux runner covers the macOS build too. A run by hand may give each
  target more time (the `fuzz_seconds` input of `perf.yml`).

A finding is the input that failed: under `.vapor/fuzz/artifacts/` for
libFuzzer, under `.vapor/fuzz/findings/` for the bounded run. It goes
into the corpus with its fix, named `found-<what it found>`, and Tier 1
replays it from then on. An input that takes seconds to replay in a
debug build stays out of the corpus; a unit test of the parser holds
its fault instead. The corpus that a libFuzzer run grows comes back
minimized (`fuzz-corpus`), and an input from it joins the corpus in
the tree when it reaches code that no input there reaches.

## What we deliberately do NOT test

This list is as important as the "do test" list. A thousand trivial
tests is worse than a hundred well-chosen ones.

- **Trivial getters / setters** that return an inner field.
- **`Default` impls** whose values are constants mirrored 1:1 from the
  struct definition. (The `Default` *behavior* may be worth testing if
  it does something (e.g., throttle default state selection) but
  not the rote mapping.)
- **`Debug` / `Display` impls** unless the output is a wire format
  (e.g., structured log lines qualify; ad-hoc `Debug` does not).
- **`serde` derive round-trips** of trivial structs. The derive is
  correct by construction; testing it tests serde, not us.
- **Generated code** from `build.rs`.
- **UI rendering** on the macOS app: SwiftUI views, menubar layout,
  Dock transitions, keyboard focus, animation timing. No unit test
  covers them. Tier VM proves how the installed Mac app behaves, and
  the project owner judges how it looks. A future GUI surface
  (Windows, Linux) gets no UI unit tests either.
- **Interactive TTY behavior** on the CLI: cursor positioning, color
  codes, terminal resize, ncurses interactions.
- **Third-party crate internals** (e.g., do not test that `rusqlite`
  actually persists rows; test that *our* schema + query code does
  what we expect).
- **Code that just restates a policy from `constants.rs`** (e.g., a
  test asserting that `LIGHT_UPLOAD_CONCURRENCY == 2` is not a test,
  it is a duplicate).

A useful question before writing a test: **"if this test fails, what
bug did I catch?"** If the honest answer is "I typo'd a default
value", the test is not worth writing.

## Discipline rules

1. **Fast.** Tier 1 must finish `./scripts/test.sh` in under **2
   minutes** on a contemporary dev machine (Apple M-series or
   equivalent) and under **5 minutes** on CI runners. If a change
   pushes Tier 1 past the budget, split the slow tests out to Tier 2
   or make them faster.
2. **Deterministic.** No `thread::sleep` for timing-dependent
   assertions. Use the test-injectable clock abstractions (the
   `ManualClock` wrapper and the `timestamp_ms`-style helpers in
   `state_db.rs` / `runtime.rs` tests). No "run 10×, pass if 9 pass"
   retry decorators.

   A test that waits for a worker thread or for a program waits for the
   condition, with a floor of 30 seconds of real time, and ends at once
   when the condition holds. A count of ticks and a limit of a few
   seconds fail on a busy runner with no fault in the product. The
   daemon has `test_wait::until` for it. A test that holds a worker
   lets it go on a panic too, or a red test hangs.

   A test clock that jumps at an event keeps moving at each later read.
   One jump can come before the code sets its deadline, and the test
   then never ends.
3. **Independent.** Tests run in any order and in parallel (`cargo
   test` default behavior). No shared mutable state. Each integration
   test uses its own `TempDir`. A daemon test makes that path canonical
   (`vapor_shared::paths::canonicalize`): the temporary folder of macOS
   is under `/var`, a link to `/private/var`, and a watcher event with
   the short path is outside the root and does nothing.
4. **Scoped.** A test hits one invariant. If the name has "and" in it,
   it is probably two tests. Keep each test under ~50 lines of body
   where possible.
5. **Clear failure.** Assertion messages identify what was expected.
   Prefer `assert_eq!(actual, expected, "context: ...")` over naked
   `assert!(x)` without a message.
6. **No network.** Never contact the real Internet from tests. Any
   HTTPS target goes through a local fixture or a mock.
7. **No real `VAPOR_DIR`.** Never touch `~/.vapor`. Tests that need a
   runtime dir use `tempfile::TempDir` and set `VAPOR_DIR`
   accordingly.
8. **Named by behavior, not by function.**
   `debounce_coalesces_events_within_quiet_window` >
   `test_debounce_1`.
9. **No blocked pool (Swift).** A test never blocks a thread of the
   Swift concurrency pool: no command, no semaphore, and no read of a
   pipe there. The pool has one thread for each core, so a few such
   tests stop the whole run on a CI runner and pass on a dev machine.
   A test that starts a command runs it through `onAThreadOfItsOwn`
   (`VaporCLIServiceControllerTests.swift`).
10. **No number of the host.** An assertion does not depend on the
    cores of the host. `throttle::idle_concurrency()` is half of them,
    from 4 to 8, so it is another number on a CI runner. Assert the
    invariant, not a count that one tier gives.
11. **Know the inline pool.** The provider jobs of a runtime test run
    inline, on the tick thread (`provider_jobs.rs`). A test that holds
    a cloud call there stops the tick with it. Change the state between
    two ticks, or give the runtime its worker threads.

## Passes on the Mac, fails on CI

The first push of a test is its first run on Windows and Linux. A test
that is red on one system only can show a fault of the product, so read
its log before you change the test. These differences come back:

| System | What differs | What the test does |
|---|---|---|
| Windows | There is no native file watcher, so `FilesystemProvider::with_root` reports no changes feed. | It takes `with_manual_feed`. |
| Windows | The op-id tag is a file next to the object (`<name>.vapor-meta.json`). | It leaves that file out of a count and moves it with its file (`OpIdTagStore::is_side_file`). |
| Windows | `join("docs/a.txt")` keeps the `/`. A compare of path texts fails, and a lookup by that key finds nothing, so a test can also pass with no proof. | It joins each name on its own, and compares `PathBuf`s. |
| Windows | A path with no drive, such as `/opt/tools/x`, is not absolute. | Code that asks "more than a bare name" uses `Path::has_root`. |
| Windows | A folder cannot get another name while a file in it is open, and `File::open` refuses a folder. | It closes its files first, and sets a time with `test_files::set_modified`. |
| Windows | `fs_ops::volume_of_metadata` and `fs_ops::node_of_metadata` give `None`. | Code asks `fs_ops::volume_of` then, or takes the value for unknown. |
| Windows | A path below a file is `NotFound`, where Unix says `NotADirectory`. | Code that sorts errors treats both the same. |
| Windows, Linux | A helper whose only users are for macOS, and a `let mut` or a cast that one system needs, are errors (`-D warnings`). On Windows the same holds for a helper whose only users are `#[cfg(unix)]`. | The helper has the gate of its users. |
| Windows, Linux | A rename with no overwrite of a file onto its own name fails with `AlreadyExists`. macOS lets it pass. | Code handles the same name before the rename. |
| Windows, Linux | It is another SQLite. The plan of a query differs, and the one of macOS keeps `-wal` and `-shm` after the last close. | It asserts the counters of a statement and not its plan, and no exact set of files. |
| Linux | The volume tells case apart. The default volume of a Mac, and Windows, do not. | It sets the rule for names itself. |
| Linux | ext4 gives the inode of a removed file to the next one. | Code knows a file by its node, size, and modification time together. |
| Linux | `read_dir` gives another order. | It sorts before it compares. |
| Linux | A script that the test process wrote does not start while a child of another test thread still holds it open ("text file busy"). | Another process writes the script (`shell_script` in `core/platform/src/secrets/command.rs`). |

## Flaky-test policy

- A test that fails intermittently on the same input is flaky.
- Flaky tests block merges until fixed or removed. Retry decorators
  are banned.
- If a test is flagged flaky twice in two weeks, it is either fixed or
  removed.
- When removing a flaky test, open an issue describing the invariant
  that is no longer covered and, if it matters, add a replacement.

## CI tier execution

- **Tier 1**: `./scripts/test.sh` in `test.yml` (and through
  `workflow_call` in a release). Runs unit + integration +
  platform-trait contract + property + shape-lock tests and the script
  tests under `scripts/tests/`. On CI the script tests run in the `lint`
  jobs (`./scripts/test.sh --scripts`) and the rest in the `test` jobs
  (`--suites`). macOS runs that rest in two jobs and four parts: the tests
  of the daemon in two steps (`--daemon`, `--daemon-rest`) and those of the other
  crates (`--others`) in one, and those of the Mac app (`--app`) in the other.
  Windows runs `--daemon` in one job, and `--daemon-rest` and `--others` in
  another one. Runs on every PR
  that changes what it covers (`docs/ci/overview.md`). Required check on
  `main`. Budget: under **5 minutes** per OS in the matrix for the run
  itself. The script builds the tests first and times only the run, so
  a cold cache cannot fail the budget and a warm one cannot hide a slow
  test. A commit compiles the tests of what it changes and runs none.
  `./scripts/test.sh --changed` runs, when a contributor asks for it, the
  tests of the changed crates, and
  not of the crates that use them, which only compile. Each test
  that reads a file outside its own crate has a rule in
  `scripts/parts.sh`, so a change of that file runs it.
- **Tier 2**: `perf.yml`. Runs the property tests at 4 000 cases each,
  the whole table of both sides at one folder, one soak cell with the SLO
  checks, and the latency suite with the budgets of the runner's class (`scripts/perf.sh`), and, in a job of
  its own, each fuzz target under libFuzzer (`scripts/fuzz.sh`). A
  release gate (`release.yml` calls it) and on demand, never a PR
  gate.
- **Tier S**: `soak.yml`, a release gate (`release.yml` calls it)
  and on demand, never a PR gate. Long soak cells across modes, loads,
  faults, and throttle walks, on macOS and Linux runners.
- **Tier E2E**: `scripts/e2e.sh` in `test.yml`, at the end of the Linux
  job and of the job `others` on Windows and macOS (every PR; part of the required `test` check on `main`).
  For a runtime-affecting change the contributor also runs the scenarios
  of the change locally, by name (`AGENTS.md §9.8`). Runs the shipped
  binaries sandboxed under `.vapor/e2e/`; scenarios run one per core,
  or six per core on a virtual Mac, in their own sandboxes. On a
  twelve-core Mac the default suite takes about the length of its
  slowest scenario, a little over a minute. The
  daemon scenarios run on macOS (FSEvents) and Linux (inotify) and
  skip by name on Windows until its native traits ship. The macOS job
  passes `--full`, which adds
  the black-box `vapor service` round-trip (install → start → status
  → crash-loop supervision → acknowledge → stop → uninstall) against
  real `launchd`. That phase installs a real LaunchAgent,
  host-mutating by design, so it is opt-in: contributors run the
  default (host-safe) suite; only disposable CI runners pass `--full`.
  The JSON report is uploaded as a workflow artifact.
- **Tier VM**: `scripts/vm.sh`, no gate in CI. A GitHub-hosted macOS
  runner is a virtual machine and cannot run a macOS guest. `vm.yml`
  runs a few scenarios on the runner itself, by hand. The tier runs on
  a contributor's Mac: required for a change to the Mac app or its
  install, and a leg of `./scripts/release.sh`. Tier 1 still
  compiles the harness and its driver on every pull request that
  changes code, and runs their own unit tests.

## Per-surface scope

### `core/*` (Rust runtime, CLI, platform layer)

**Heavy testing.** Every non-trivial module has unit tests. Every
composed behavior has an integration test. Every trait has contract
tests. Every key invariant has a property test where random inputs
add value. No UI, so nothing is excluded.

### `apps/macos` (Swift)

**Logic tests only.** Configuration parsing and normalization,
lifecycle coordinator state transitions, view-model state mapping,
localization fallback, logger redaction: all tested. The existing
suite under `apps/macos/Tests/` is the template and the correct
shape.

**No UI tests in Tier 1.** No SwiftUI view rendering tests, no menubar
layout tests, no Dock/window-state snapshot tests, no keyboard-focus
tests. What the installed app does on the screen is proven by Tier VM,
in a virtual machine. How it looks is judged by the project owner,
from the screenshots of a run.

Lifecycle policy lives in `core/lifecycle` and is tested there; the
Swift-side `DaemonLifecycleManagerTests` covers only what Swift still
owns (delegation order, outcome mapping, login-item coupling), never a
second copy of the Rust policy.

### `core/cli` (Rust, `vapor` binary)

**Logic + shape + binary tests.** Every command with `--json` output
has an explicit shape test in its module. `core/cli/tests/binary.rs`
spawns the built `vapor` on every CI OS with a throwaway `VAPOR_DIR`
and locks the shell contract: the exit codes (the table in
`core/cli/README.md`) on the commands that need no service of the
host, stdout for results and
stderr for errors (never half a document on stdout), the typed
`config set`, the empty-state shapes of `decisions` and `trash`, the
`doctor --json` shape, and death on a closed pipe.
`core/cli/tests/fake_daemon.rs` runs the commands that talk to the
daemon against a stand-in that answers on the socket with the server
half of `vapor-ipc`: what each command sends and prints, a request
that is refused, a daemon of another protocol version, and a daemon
that accepts the connection and gives no answer, where the command
must end with an error and never hang. The daemon paths
(`vapor service install` / `run` / `status`) are Tier E2E.

**No interactive TTY tests.** No color-code assertions, no
cursor-position assertions, no terminal-resize simulations.

### Future GUI apps (Windows, Linux)

Same rule: logic yes, UI no. When those surfaces land, each gets a
test section in its plan (`docs/plans/windows.md`,
`docs/plans/linux.md`) and inherits the same carve-out.

## Adding a test: checklist

Before writing a test, ask:

- [ ] What bug does a failure catch? (If the answer is trivial, skip.)
- [ ] Is the logic non-trivial enough to warrant a test?
- [ ] Is the test deterministic? (No sleeps, no network, no real
      `~/.vapor`.)
- [ ] Does the name describe the behavior?
- [ ] Does it run in under a second (Tier 1)?
- [ ] Is it a UI rendering or TTY interaction test? If yes: stop;
      we do not test those.

If you answered yes to the first five and no to the last, write the
test.
