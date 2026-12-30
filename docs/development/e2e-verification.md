# End-to-end verification (Tier E2E)

Authoritative reference for Vapor's end-to-end verification tier. The
policy summary lives in `AGENTS.md §9.8`; this document is the full
process: what Tier E2E is, when it is required, how to run it, how to
extend it, and what it deliberately does not cover.

## Why this tier exists

Vapor is coded autonomously. Tier 1 (`./scripts/test.sh`) proves that
modules and composed behaviors are correct in-process, but a coding
agent that only ever runs unit and integration tests has never watched
the product work: real binaries, real process boundaries, real
FSEvents, a real durable DB on disk, real IPC over a real socket, real
signals. Tier E2E closes that gap. It is the closest an autonomous
agent gets to "I ran the app and it worked" without touching the
machine it runs on.

## What Tier E2E is

`./scripts/e2e.sh` builds the harness (`tools/e2e`, crate `vapor-e2e`)
and the two shipping Rust binaries (`vapor`, `vapord`), then drives the
daemon black-box through the CLI only, the way a headless user would,
against disposable sandboxes. Every scenario gets its own sandbox:

```
<repo>/.vapor/e2e/run-<id>/<scenario id>/
├── home/          ← VAPOR_DIR: vapor.json, logs/, state/, vapord.sock, vapord.lock
├── local/         ← the watched local sync root (created by the daemon itself)
├── cloud/Vapor/   ← the cloud root the filesystem provider treats as the cloud side
└── primary-daemon.out   ← the daemon's stdout/stderr
```

A scenario that needs more than one daemon provisions extra homes
(`<label>-home/`, `<label>-local/`, `cloud/Vapor-<label>/`) in the same
sandbox. Nothing is shared between scenarios.

Observation channels are the product's own surfaces, never test hooks:
`vapor status --json` and the other `--json` commands (parsed with the
same types the CLI serializes), exit codes, the daemon log, and
read-only queries against the durable state DB. The harness runs on
the host it is built on: macOS and Linux today (the launchd round-trip
and the scenarios with an image that only `hdiutil` makes run on a
virtual Mac only and skip elsewhere by name), Windows once its native platform traits ship (until then its
daemon scenarios skip, by name). A Linux run over a macOS checkout
works from a container with `CARGO_TARGET_DIR` pointing outside the
host's `target/` (so the two toolchains never overwrite each other's
binaries) and a tmpfs mounted over `.vapor/`: a Docker Desktop bind
mount refuses to bind a Unix socket, so a daemon started on one never
answers `vapor status`.

## The three shared checks

Every scenario ends with the same epilogue, so a scenario that passes
its own assertions can still fail on the invariants the product must
hold everywhere:

1. **Clean shutdown.** Every daemon the scenario started is stopped
   with SIGTERM and must exit cleanly within the grace period.
2. **Tree oracle.** The local root and the cloud root of every home
   must hold the same files: same paths, sizes, content hashes, and
   (on Unix) executable bits, after removing ignored names and the
   provider's internal files. Directories are not compared on their
   own, since Vapor materializes parents when it applies children.
   A scenario whose trees cannot match by construction opts out with
   a reason that shows up in the report.
3. **Log hygiene.** No `[ERROR]` line in any daemon log, and no
   warning the scenario did not declare it expects (a keep-both
   resolution, a restart-required key). A healthy run has a warning
   budget of zero. Any `failed_intents` row fails the scenario unless
   it said otherwise.

A queue that is empty is not a converged queue. Scenarios wait for the
intents their changes produce (`mark` then `converge_from`) or for a
quiet window with nothing enqueued (`settle`), then assert on files.

## Safety contract (hard rules)

The default run must be safe to run unattended on a contributor
machine or CI:

- Everything lives under the repo-local `.vapor/e2e/` sandbox.
  `./scripts/clean.sh` removes all residue and stops any manual
  sandbox daemon first. It signals a process only when that process is
  a `vapor` or `vapord` that runs from this repository's build: a pid
  file can outlive its daemon, and the number can go to the installed
  daemon. Never touch `~/.vapor`.
- Never install host services: no `vapor service install`, no
  LaunchAgent or launchd mutation, no login items. (`vapor doctor`
  reads host state; that is fine.)
- Never launch the macOS app (`AGENTS.md §7.1`: agents do not open
  packaged apps). Runtime behavior is verified through the CLI.
- No network. The filesystem provider is the default; the Google Drive
  mode is opt-in and needs credentials (below).
- The user's home is not the real one. Every process a scenario starts
  gets `HOME` (and `USERPROFILE`) set to `<sandbox>/user`, and the
  `XDG_*_HOME` variables removed, so a `~` in a path, a default folder,
  a marker file, the user's trash, or a service unit lands inside the
  sandbox. The check of the binaries before a run is pinned the same
  way. Only the `--full` launchd scenario keeps the real home, because
  `launchd` needs it. Two things are outside `.vapor/e2e/`, both in
  the temporary directory of the user, and neither holds data: the
  socket of a daemon whose path would be too long, and the socket of
  the secret store of each home.
- No store of the person. Every home of a sandbox gets a secret store
  of its own in the memory of the harness, which the product reaches
  as an external program (`VAPOR_SECRETS_COMMAND`, set by the harness
  for that home). A sandbox never reads or writes the login keychain,
  and the variable of the person who runs the suite never reaches it.
  A daemon logs its store at each start, and the end of a scenario
  fails when a daemon of a sandbox names another store, or started and
  named none. A process that needs no secret and outlives the store of
  the harness (a manual sandbox, a soak run, the check of the binaries
  before a run) gets `VAPOR_SECRETS_COMMAND=false`, a store that holds
  nothing. The `--full` launchd scenario is the one exception, as for
  `HOME`: launchd starts its daemon with the real home, on a disposable
  runner only.
- A failed scenario preserves its sandbox and prints diagnostics for
  every daemon it started; a green run deletes its sandboxes (keep them
  with `--keep`). Any non-zero exit preserves.

The one sanctioned exception is `--full`, which adds the service
round-trip (`R01`): it installs a real LaunchAgent, so it is meant for
disposable CI runners (`test.yml` passes it on macOS), refuses when a
`sh.arn.vapor.daemon` LaunchAgent already exists, and removes the
LaunchAgent on every exit path. `./scripts/vm.sh --e2e` runs it in a guest
with the other scenarios that no contributor's Mac runs, and `--only R01`
runs it alone.

## When an agent must run it

The pull request runs the whole suite on each system. Before it opens, run
the scenarios that the change adds or changes (`./scripts/e2e.sh --only
Sxx`) when the change plausibly alters end-to-end runtime behavior:

- new features in `core/daemon`, `core/cli`, `core/ipc`, `core/shared`
  (config, paths, logging), `core/lifecycle`, `core/providers`, or
  `core/platform`;
- bug fixes whose failure mode a user would see through the daemon or
  CLI (sync stalls, wrong state reporting, startup or shutdown
  problems, config not applying);
- changes to startup order, signal handling, IPC contracts, durable
  schema, or the build of the shipping binaries.

Doc-only, UI-only (Swift view or menubar), or test-only changes do not
need an E2E run. When in doubt, run it.

Two obligations when Tier E2E applies:

1. **Feature coverage.** If the change adds e2e-observable behavior (a
   new CLI command, a new daemon state, a new convergence path), add a
   scenario for it in the same change set, and run it once against the
   base commit: it must fail before the feature and pass after. Running
   only the pre-existing scenarios proves that nothing broke, not that
   the feature works.
2. **The app.** If the change also affects the Mac app or its
   install, run Tier VM (`vm-verification.md`) and give the project
   owner its screenshots with a list of what to judge.

## Running it

```
./scripts/e2e.sh                       # build + every scenario the host can run
./scripts/e2e.sh --skip-build          # reuse target/debug binaries
./scripts/e2e.sh --only S16,S23        # a subset, by id or name
./scripts/e2e.sh --only S350 --seed 7  # the random steps of a run that said this seed
./scripts/e2e.sh --keep                # preserve the sandboxes after a green run
./scripts/e2e.sh --json out.json       # write the report here (default: in the run root)
./scripts/e2e.sh --daemon vapord       # start the shipped vapord binary instead of `vapor run`
./scripts/e2e.sh --provider gdrive     # Google Drive mode (the test account; see below)
./scripts/e2e.sh --drive-check         # can Google Drive mode run here? (asks Google, no daemon)
./scripts/e2e.sh --list                # scenario catalog with needs and known gaps
./scripts/e2e.sh --full                # add the launchd round-trip (disposable runners only)
./scripts/e2e.sh --sandbox             # manual sandbox: provision + leave a daemon running
./scripts/e2e.sh --sandbox-stop        # stop and remove every manual sandbox
./scripts/e2e.sh --jobs 1              # one scenario at a time (default: one per core, six per core on a virtual Mac, three for Google Drive)
```

Scenarios run several at a time. Each has its own sandbox, runtime
directory, and socket, so they never share state; what they share is
the host's CPU and disk, and the harness treats each sandbox as a
smaller computer for it: the daemon under test gets two concurrent
transfers per direction, and every wait deadline grows by half per
extra scenario running (a bound, so a green run costs nothing extra;
a loaded host does not read as a failure). Scenarios with a disk image
run next to the others, and only their attaches and detaches take
turns: the system gives the number of a detached disk to the next one,
so each detach first looks up the number that its image has now. The
queue starts with the launchd round-trip when `--full` asks for it
(real crash-loop backoff and the supervisor's tick, in a sandbox of its
own), then the scenarios the previous run found longest, read from the
last report, so the tail is the slowest scenario and not the sum. A run
with no earlier report, as on a CI runner, starts with the longest ones
by a list in `tools/e2e/src/runner.rs`. A long scenario that is missing in
that list starts late and keeps the run open alone, so the run names it at
its end: add it to the list. The Linux job of CI runs 32 at a time, because
no person works on that machine: measured on 2026-12-27, all 204 scenarios
took 137 seconds there, and 877 with one for each core. The macOS job has 6 for each core, which is 18: 12 runs of 2026-12-29 took 345
to 387 seconds that way.
The default suite takes about as long as its slowest scenario, a
little over a minute on a twelve-core laptop and under two in a
container, against nine and a half in sequence; the summary line
reports wall time. A scenario is mostly a daemon waiting on its own
timers, so one per core leaves the host far from saturated. On a
virtual Mac, a guest or a GitHub-hosted runner, no person works, so the
harness starts six per core there. In a guest with four cores and three
per core, 194 scenarios took 322 s, with 26% of the CPU used on average
and 82% at most.

A scenario has one line when it starts and one with its verdict when it
ends; one that is skipped has only the second. In a run that hangs, the
scenario with only the first line is the one to look at:

```
[e2e] START S03: local-ingest-converges
[e2e] PASS S03: local writes become durable intents and drain; the cloud root matches byte for byte (1.9s)
[e2e] SKIP R01: needs full: run with --full to include it
[e2e] KNOWN-GAP S99: the assertion the scenario cannot meet yet, quoted (5.0s)
[e2e] FAIL S16: timed out after 30s waiting for: .../cloud/Vapor/gone.txt to be removed (30.1s)
[e2e] OK: 49 passed, 0 failed, 2 skipped, 0 known gaps, 0 unexpected passes (93.6s)
[e2e] report: .../.vapor/e2e/run-711543-14708/e2e-result.json
```

On a failure the harness prints, for every home in the scenario,
`vapor status --json` and `vapor diagnostics --json` (if the daemon is
still up), the queue and failed-intent rows, the last 60 daemon log
lines that say something (the polling chatter left out), and the
daemon's stdout/stderr tail, then keeps the sandbox. Use the
`vapor-debug` skill on the preserved directory; on CI the preserved
sandboxes' logs ride along in the `e2e-report-<os>` artifact.

A `vapor` command of a home that does not end within 90 seconds, times the
factor of the run, is stopped. Its scenario fails and names the command,
also when the scenario only waited for an answer and asked again. Before
the end the harness looks at what the threads of the command and of the
daemon do (`sample` on macOS, `/proc` on Linux). It prints both under
`[e2e] HANG`, and keeps them in `logs/hang-<pid>.txt` of the home.

The harness and its scenarios start a process whose output they read, or
that lives long, with `spawn_in_turn` or `output_in_turn`
(`tools/e2e/src/process.rs`). On macOS two starts at the same moment can
give the pipe of one command to the daemon of another scenario, and the
reader then waits until that daemon ends. A test of the harness refuses
a plain `spawn` or `output`.

The JSON report (`e2e-result.json`, schema version 1) carries the host
facts, every scenario's verdict, reasons, seconds, notes, and preserved
sandbox path, and a summary. The run's exit code is 0 only when no
scenario failed and no known-gap scenario unexpectedly passed.

### Verdicts

| Verdict | Meaning |
|---|---|
| `PASS` | the scenario's assertions and the shared epilogue held |
| `FAIL` | something did not; sandbox preserved, diagnostics printed |
| `SKIP` | the host cannot meet a need the scenario declares; the reason names the need |
| `KNOWN-GAP` | the scenario asserts behavior the product should have and is marked as a known gap; it failed as expected. The marker names the gap in words |
| `FIXED?` | a known-gap scenario passed: remove its marker in the same change that fixed the product. Counts as red |

### Needs

A scenario declares what it needs; the runner skips it, by name, when
the host cannot provide it: `native-watcher` (the daemon can start on
this OS), `unix`, `fifo`, `posix-mode`, `xattr`, `launchd` (with
`--full`, no existing Vapor LaunchAgent, a usable `gui/<uid>` domain),
`full`, `filesystem-provider`, `gdrive-provider`,
`case-insensitive-fs`, `case-sensitive-fs`, `disk-image` (macOS
`hdiutil` on a virtual Mac, used to mount a case-sensitive or tiny
volume; see "Scenarios that run in a guest"), `disk` (a plain disk: an
image on a virtual Mac, a loop device on a virtual Linux machine),
`btrfs` (the same with btrfs, on Linux; needs `mkfs.btrfs`),
`non-utf8-names` (the sandbox filesystem accepts a file name that is
not UTF-8: ext4 and tmpfs do, APFS refuses), `secret-store` (a sandbox
has the secret store of the harness, which needs Unix sockets: macOS
and Linux).

### Scenarios that run in a guest

A disk image that is attached is a disk of the whole machine, so a
scenario with the need `disk-image` or `disk` never runs on a
contributor's Mac. The need `share` is the same: the machine serves a
folder to itself over SMB and NFS, with an account of its own, and mounts
it (`tools/e2e/src/share.rs`). The servers are the ones of the whole
machine too. Scenarios with shares run side by side, so none of them stops
a server that runs: that would take the shares of the others away. Only
the change of a server's settings takes turns.
It runs on a virtual one: a guest of Tier VM or a GitHub-hosted runner.
From a Mac:

```
./scripts/vm.sh --e2e                  # each scenario that mounts a disk or a share
./scripts/vm.sh --e2e --only S95,S96   # these, whatever they need
```

The command builds `vapor`, `vapord`, and the harness on the host, and
no installer. It starts one fresh guest, copies the binaries to the disk
of the guest, runs the harness there, and deletes the guest. The report
(`e2e-report.json`), what the harness printed (`e2e-output.txt`), and
the sandboxes of the scenarios that failed (`e2e-sandboxes.tgz`) are in
`.vapor/vm/run-<id>/`. The exit code is 0 only when each scenario passed.
A skip in the guest makes the run red.

A scenario is chosen by its need and not by a list, so a new one with
`Need::DiskImage`, `Need::Disk`, or `Need::Share` is covered with no other
change.

**How the harness knows.** A virtual Mac reads 1 for
`kern.hv_vmm_present`, and its `hw.model` starts with `VirtualMac`. A
contributor's Mac reads 0 and a model such as `Mac14,9`. On Linux,
`systemd-detect-virt` has to name a hypervisor and no container. A
container refuses, WSL too, and so does no answer. A Linux mount also needs `sudo` that asks for no
password. The check is one file (`tools/virtual-mac/src/lib.rs`), and the soak driver,
Tier VM, and the tests named `in_a_guest` use it too. No option and no
variable changes the answer. The helper that attaches an image asks as
well, so a scenario that forgets its need fails and attaches nothing.
`--full` is refused by the same check, because it installs a real
LaunchAgent. So a macOS runner of CI that ever fails the check makes its
job red.

## Manual sandbox

The scripted scenarios prove non-regression; they cannot explore. When
developing a feature or chasing a bug, run the product yourself, scoped
to the same disposable layout:

```
./scripts/e2e.sh --sandbox
```

This builds, provisions `.vapor/e2e/sbx-<id>/`, configures the scope,
starts a daemon, writes its PID to `daemon.pid`, and prints a
cheat-sheet: the `VAPOR_DIR` export, the watched local root, the cloud
root, the log and state-DB paths, the CLI commands to poke at it, and
the `verify-trees` command that runs the tree oracle by hand. The
daemon keeps running after the script exits; stop it and remove the
sandbox with `./scripts/e2e.sh --sandbox-stop` (`./scripts/clean.sh`
does the same for every sandbox).

The harness sets `VAPOR_THROTTLE_INPUTS=static` for every daemon it
starts, scripted or manual, so the throttle sits on neutral inputs
instead of tracking your keyboard: with host inputs a daemon on a
machine someone is typing on stays `Throttled`, and reconcile only
runs in `Idle`. To watch the real throttle react, start a daemon
with that variable unset.

Never run manual experiments against `~/.vapor` or with `VAPOR_DIR`
unset; that is the project owner's real runtime dir.

Deep paths: macOS caps Unix-socket paths at about 104 bytes. When
`<vapor_dir>/vapord.sock` exceeds the budget, daemon and CLI rendezvous
at a short per-`vapor_dir` socket under the OS temp dir instead (S09
covers this; `vapor doctor` explains it when active).

## Provider modes

`--provider filesystem` (default) needs nothing: the cloud root is a
directory and scenarios write to it directly to play "another device".
The harness builds `vapor` and `vapord` without a Google Drive OAuth
client and refuses a filesystem run over binaries that carry one
(`vapor doctor` reports it). A sandbox cannot reach the developer's
sign-in: secrets are scoped to the runtime directory that stored them
(`docs/operations/provider-auth-operations.md`), and each sandbox has
its own. The missing client is the second guard. S21 and S55 use
`gdrive` profiles with no client or a placeholder one, so neither
reaches the network.

No scenario contacts the network in the default mode. `./scripts/e2e.sh
--providers` lists the providers a run can target.

## Google Drive mode

`./scripts/e2e.sh --provider gdrive` runs the Google Drive scenarios
(S99 and up in the catalog) through the real `vapor` and `vapord`
against a real Google Drive: the dedicated test account, never a
personal one. The scenarios that write into a cloud folder on this
disk skip by name in this mode, and the Drive scenarios skip by name in
the default mode. It is a leg of `./scripts/release.sh`, and it is how
an agent checks a change to the Drive provider, or to how the engine
uses a provider's listing or feed, with no question to the owner
(`AGENTS.md` §9.8). It was built and measured on macOS. Linux uses the
same code and has not run it yet.

It needs three values, exported or in the gitignored `.env` of the
checkout (`.env.example` names them):

- `VAPOR_GDRIVE_CLIENT_ID` and `VAPOR_GDRIVE_CLIENT_SECRET`, the OAuth
  client. The binaries under test are built without one, so the daemon
  of a sandbox takes it from its environment.
- `VAPOR_E2E_GDRIVE_TOKEN`, the sign-in of the test account: the JSON
  document that `vapor auth login --token -` reads. The client is in
  testing, so Google ends a sign-in after 7 days
  (`docs/operations/provider-auth-operations.md`).

The sign-in ends each week. `./scripts/e2e.sh --drive-sign-in` renews
it in one step: a browser opens the Google page, a person accepts
there with the test account, and the command writes the new sign-in
into the `.env` of the checkout it runs in ("Where the sign-in goes",
below). It writes the day too (`VAPOR_E2E_GDRIVE_SIGNED_IN`). From day
5 a Drive run, `--drive-check`, and so the first step of the release
gate print when the sign-in ends and the command that renews it. On
day 7 Google refuses the sign-in, and the same step stops with that
answer and the same command.

`./scripts/e2e.sh --drive-check` says in about 100 seconds whether the
mode can run. It asks Google whether the sign-in is good, makes a
folder of its own, makes, edits, renames, moves, and removes a file and
a folder in it through the provider crate, and takes the folder out of
the account. It also checks the deletion of an object that
was compared: a file that changed after the look stays, a folder that
got a file after the look stays and brings back no file that was
removed before, and a file and an empty folder that are as the look
showed them go. Its last check is of Drive itself, with requests of
its own: a file that comes into a folder in the trash, and that Drive
then marks as in the trash too, moves out to another folder with one
request and is live there, the folder stays in the trash, and a file
that was removed before stays removed. The merge of two folders of one
name rests on that (`data-flow.md` §Conflict handling). Then a file
and a folder move out of a folder that went to the trash, with the
request of the provider's move and after Drive marked them: both are
live in their new folder, and the old folder stays in the trash. Drive
takes the file in the moved folder out of the trash a moment later,
and sometimes never. Right after the move, the step makes the look that
the engine makes before a removal, which brings that file back, and the
file must be live within 60 seconds. The step prints whether the look
found the file still in the trash. A folder that is not in the
trash gets another name with the same request, and a file that it holds
in the trash stays there for ten seconds. The look of a removal then
leaves that file in the trash, since a request put it there. Last, a
folder goes to the trash, and a new file, new content for a file, and a
move go into it right after that. Drive takes all three, and the one
list with which the provider asks for the folders above a write no
longer shows the folder. The step prints what the three answers say of
the trash. An edit of a file that went to the trash by itself must say
so in its answer. The check starts no daemon and costs about 330
requests.
`./scripts/release.sh` runs it before its first leg, so a sign-in that
is missing or over stops the gate at its start.

### One folder for each run

A run works in `/VaporE2E-<run id>` in the test account and nowhere
else. The harness makes that folder before the first scenario, and
refuses when the account has a folder of that name already. Each
scenario syncs a folder of its own inside it
(`/VaporE2E-<run id>/S99`). At the end of a green run the harness
removes the run folder for good and says how many objects went with it.
It names the folder by the id that it got when it made it, and reads the
name again before. After any other run it moves the folder to the trash
of the account, where a person can look at it: after a red run, after a
run with `--keep`, after a panic, and after a SIGINT or a SIGTERM, which
only ask every wait to end so the scenarios stop their daemons and the
run cleans up. A run that was stopped is red, so a gate that runs it
stops too. A second signal ends the process at once. A folder that could
not be removed goes to the trash too. When that fails, the run directory
keeps its record (below), and the next Drive run removes the folder.

What is in the trash of Google Drive counts as storage of the account,
and Google removes it after 30 days. On 2026-12-26 the trash held 14.8 of
the 16.1 GB of the test account, and every upload got a 403. The same
removal shows in the changes feed, with one entry for each object: that
day a flood of 904 entries came in two minutes. Each device in the
account reads such a flood, also the one of a run that starts right after
a green one. It costs a request for each 50 entries or fewer, and no
request for an entry. A scenario that counts requests must not count
these.

Other people and other runs use the same account at the same time. So
the harness never looks for folders by a pattern. It removes a folder
only by the id that the run got when it made it.

A `kill -9` leaves the folder. The run wrote its name and its id to
`drive-run.json` in its run directory, and the next Drive run of that
checkout moves the folder to the trash when the folder of that name
still has that id. `./scripts/clean.sh` removes the run directory with
that record, so run a Drive run before it after a hard stop, or remove
the folder in the account by hand.

A Google Drive soak that keeps its sandbox keeps its folder too, with a
record under `.vapor/drive-runs/` that `./scripts/clean.sh` keeps. The
next Drive run, of the e2e suite or of the soak, moves that folder to
the trash once its sandbox is gone (`docs/development/soak-testing.md`).
A run of the Mac app against Google Drive (`./scripts/vm.sh --drive`)
works in `/VaporVM-<run id>` and keeps its record in the same place
until the folder is gone.

### The other device

A scenario of the `filesystem` provider writes into the cloud folder
with `std::fs`. Google Drive has no directory, so the harness acts on
it as another device does: through the provider crate
(`tools/e2e/src/cloud.rs`, `CloudSide`). It makes a file, gives it new
content, gives a file or a folder another name or another place,
removes them, reads a file back, and lists the folder with the size,
the hash, and the id of each file. Its writes carry a device id that
is new for each run, so a daemon never takes one for an echo of its
own. Its tokens stay in the memory of the harness, and all its
providers share them, so a run asks Google for an access token one
time.

`CloudSide` takes any provider. Tier 1 tests it against the
`filesystem` provider with no network.

The tree oracle of a Drive scenario compares the local folder with a
listing of the cloud folder: paths, sizes, and MD5 hashes, with the
same ignore rules. Two files with one name in one cloud folder are a
difference, because the provider reports the second one as a name that
cannot sync.

A scenario watches the daemon on this machine (its queue, its status,
the local folder) and asks the cloud only for what it asserts. A wait
on the cloud polls each 2 seconds.

### Where the sign-in goes

The sign-in of the test account is a real credential. It is in the
`.env` of the checkout, in the memory of the harness, and on two
pipes. It is never an argument, never in a tracked file, and never in
a file under `.vapor/e2e/`.

- The harness reads `VAPOR_E2E_GDRIVE_TOKEN` itself, from the
  environment or from `.env`. `scripts/e2e.sh` does not export it. For
  a person who exported it, the harness takes the variable out of the
  environment of every `vapor`, `vapord`, and `cargo` that it starts.
- A sandbox gets a secret store of its own, in the memory of the
  harness (`tools/e2e/src/secret_agent.rs`). The product reaches it
  as an external program: the harness sets `VAPOR_SECRETS_COMMAND` for
  the sandbox to its own binary, which carries each request over a
  Unix socket to the process that runs the scenario
  (`docs/operations/provider-auth-operations.md`, "An external program
  as the store"). No keychain is read or written, so no dialog of the
  OS can open, and the store is gone when the scenario ends.
- A scenario signs in as a user does: `vapor auth login --token -`,
  with the document on the standard input of the command. Before
  that, `vapor doctor --json` must name the store of the harness
  (`vapor-e2e`), or no sign-in is written. It runs on a runtime
  directory with no profile, so the check itself asks no store.
- The socket is in a folder of its own under the temporary directory
  of the user, open to that user alone. A socket path has a limit of
  about 104 bytes, and a sandbox path is over it; the product moves
  its own socket there for the same reason. The folder holds no data.

Every Drive run proves that the sign-in went nowhere else. When a
scenario ends, the harness searches every file of its sandbox, and
every text it is about to print or to write into the report, for the
access token and the refresh token of the account, for the secret of
the OAuth client, and for anything with the shape of a Google token (a
daemon gets tokens of its own from a refresh, which the harness never
saw), each also as a URL or a form body spells it. A finding fails the scenario, names the file and the kind of
secret, never the secret, and the file is removed. At the end of the
run the same search covers what the run leaves under `.vapor/e2e/` and
the report. Tier 1 tests the search (`tools/e2e/src/secrets.rs`).

`./scripts/e2e.sh --drive-sign-in` is the one command that writes the
sign-in. It runs `vapor auth login --browser` of the build in a
sandbox with such a store, takes the new sign-in from the memory of
the store, and replaces the one `VAPOR_E2E_GDRIVE_TOKEN` line of
`.env`, and the line with the day of the sign-in. Every other line
stays byte for byte, the file keeps its mode (a new file is open to
its owner alone), no line of an old value stays, and no part of the
value is printed. It then runs the check of
`--drive-check`. It refuses in CI. A worktree takes its `.env` from
the main clone, so run it there, or copy the line. A `.env` that is a
link stays a link, and the file that it names gets the new line.

### How many at a time

Three Drive scenarios run at a time (`--jobs` changes it). The default
mode runs more because its scenarios share only the CPU. Drive
scenarios share one account, and Google limits the requests of an
account as a whole, for every run and every person that uses it at
that moment. Three keeps a run to a few requests a second, and the
suite still ends in about the time of its two longest scenarios. The
harness prints how many requests it sent itself at the end of a run.

### Wait budgets

The budgets of the Drive scenarios are measured, not assumed. One
wait of each kind below notes its time in the report (`measured: a
new file 4.4s`), so each run gives new figures. The other waits of a
scenario (a `settle`, the drain of the queue, the check of a second
fact after the first) use the budget of their kind and note no time.

The samples below are from 16 runs on a Mac with Apple silicon on
2026-11-29, three scenarios at a time, against the test account while
other runs used it too. Ten were runs of the whole mode and six ran
three scenarios each. Seconds, from the action to the proof on the
other side:

| The wait | Samples | Least | Middle | Most | Budget |
|---|---|---|---|---|---|
| A daemon starts, to a profile that syncs | 131 | 1.3 | 1.3 | 2.4 | `STARTUP`, 10 |
| A daemon starts with a refused sign-in, to the hold | 10 | 0.5 | 0.5 | 0.8 | `STARTUP` |
| A new file on this device, to the cloud | 33 | 3.3 | 4.4 | 6.5 | `TO_THE_CLOUD`, 35 |
| An edit on this device | 13 | 3.9 | 4.2 | 4.5 | `TO_THE_CLOUD` |
| A deletion on this device | 13 | 2.9 | 2.9 | 4.2 | `TO_THE_CLOUD` |
| A folder renamed on this device, as one move | 16 | 4.4 | 4.5 | 4.9 | `TO_THE_CLOUD` |
| Five new files in two new folders | 3 | 8.7 | 10.0 | 10.5 | `TO_THE_CLOUD` |
| A new file after the access token expired | 10 | 3.4 | 4.0 | 4.8 | `TO_THE_CLOUD` |
| A new file after Drive refused the access token | 10 | 3.5 | 3.7 | 4.3 | `TO_THE_CLOUD` |
| A 24 MiB file, to its upload on its way | 8 | 2.1 | 2.1 | 2.4 | `TO_THE_CLOUD` |
| A new file in the cloud, to this device | 8 | 10.4 | 11.4 | 16.8 | `FROM_THE_CLOUD`, 55 |
| An edit in the cloud | 13 | 4.5 | 9.7 | 14.0 | `FROM_THE_CLOUD` |
| A deletion in the cloud | 13 | 2.4 | 7.2 | 8.8 | `FROM_THE_CLOUD` |
| A file renamed in the cloud | 10 | 6.2 | 8.0 | 16.1 | `FROM_THE_CLOUD` |
| A folder renamed in the cloud | 13 | 2.6 | 9.6 | 16.8 | `FROM_THE_CLOUD` |
| A conflict found at the start, both versions kept | 10 | 11.7 | 13.0 | 14.0 | `FROM_THE_CLOUD` |
| A 24 MiB upload again after a kill | 13 | 11.3 | 13.4 | 18.0 | `LARGE_UPLOAD`, 55 |
| A new sign-in, to a profile that syncs | 10 | 10.2 | 10.5 | 10.6 | `SIGN_IN_TAKES_EFFECT`, 35 |

A budget is three times the slowest sample of its kind of wait,
rounded up to 5 seconds: 3 × 2.4 gives 10, 3 × 10.5 gives 35, 3 × 16.8
gives 55, 3 × 18.0 gives 55, and 3 × 10.6 gives 35. The harness doubles
a budget when three scenarios run at a time, as it does for every
scenario that shares a host, so a wait fails at six times the slowest
sample. The room is for an account that other runs use and for a host
that is busy.

A change from the cloud is slower than a change to it. The other
device makes its request (1 to 2 seconds), Google reports the change in
its feed after some seconds, the daemon reads the feed each 5 seconds,
and one download follows.

A deletion in the cloud waits for a quiet cloud since 2026-12-05
(`docs/architecture/data-flow.md` §Remote to local): 3 seconds with no
removal in the feed, and one more read of the feed. Four runs on that
day gave 6.0, 6.5, 11.4, and 11.6 seconds for it, where the row above
has 2.4 to 8.8. The slowest sample of its kind of wait is still 16.8,
so the budget stays. S139 notes two waits of its own: a deletion on
this device to its wait behind an upload (1.9 seconds in three runs),
and the rest of a 24 MiB upload when the link is free again (5.2 to
7.5 seconds).

S171 waits for 48 MiB of uploads, twice the file of `LARGE_UPLOAD`,
and for the moves behind them, with three times that budget (165
seconds), and notes the time of the wait. It has one sample: the whole
scenario took 72 seconds on 2026-12-07, so the wait has room.

S183 waits for the merge of two cloud folders of one path
(`TWO_ROOTS_MERGED`, 110 seconds): the feed reports the second folder,
the daemon holds the profile, and a check of the root 15 seconds later
lets the provider move the files. The budget is two times
`FROM_THE_CLOUD` until runs give samples.

S191 holds a 24 MiB upload at 1 % of the link while the cloud gives
its folder other capitals. It then waits for the rest of the upload
and for the walk that renames the folder after it, with three times
`LARGE_UPLOAD` (165 seconds), because that walk is due after as long
as the upload had been due. It notes the time of both waits.

S200 saves in a folder in the moment in which the cloud gives the
folder another name. The saves come first in the scenario, and they go
up some seconds later, as every save does. So they go up after the
rename, and in most runs before the feed reports it. A note of the run
says whether they met that moment; the end state is the same when they
did not. It waits for both directions at once (90 seconds) and notes
the time.

A wait that runs out says in its failure that it depends on how fast
Google Drive answers, and to run the scenario again by itself first
(`--only S100 --jobs 1`). A run of the whole mode takes 7 minutes on a
fast link and about 20 on one of 4 to 10 Mbit/s. The harness sends about
2 000 requests itself. The daemons under test send their own, which
nothing counts.

### What it does not cover

- **A rate limit.** Google answers with one only after a flood of
  requests, and a flood would hit every other user of the account. A
  proxy cannot make one either: the transport checks the certificate
  of Google. The answer to a rate limit is tested in Tier 1, on the
  scripted transport (`docs/architecture/testing-strategy.md`).
- **The scenarios of the `filesystem` provider.** They write into the
  cloud folder as a directory and stay on that provider.

### Never in CI

Three things keep the mode out of CI. The harness refuses it when the
`CI` variable is set, which GitHub Actions sets for every job. CI
holds no sign-in of the test account. And a Tier 1 test fails when a
workflow asks for the mode, for `--drive-check`, or for
`scripts/release.sh`.

## Scenario catalog

`./scripts/e2e.sh --list` is the source of truth; this table mirrors
it. A scenario marked "known gap" asserts the intended behavior and is
expected to fail until the named work lands (`docs/tasks/core.md`).

| Id | Proves |
|---|---|
| S01 | config set/get round-trips through `vapor.json`; structured keys are stored as JSON |
| S02 | daemon reaches Running, creates the missing local sync root, binds the IPC socket |
| S03 | local writes become durable intents and drain; the cloud root matches byte for byte |
| S04 | pause flips the run state over IPC, resume restores it, the paused backlog drains |
| S05 | a second daemon on the same `VAPOR_DIR` exits non-zero saying one is already running |
| S06 | `vapor doctor` reports no failures inside the sandbox, in text and `--json` |
| S07 | clean SIGTERM shutdown, restart on the same state DB, post-restart writes converge |
| S08 | a healthy run across two restarts emits no ERROR line and no warning |
| S09 | an over-budget `VAPOR_DIR` relocates the IPC socket; status and doctor still work |
| S10 | uploads land byte for byte, a cloud-born file downloads through reconcile, POSIX modes survive |
| S11 | a path that diverged on both sides while the daemon was down keeps both payloads, and the `conflict` timeline entry names the file |
| S12 | pull-only materializes cloud content locally and removes a local-only file without uploading; a link that the user makes stays, one that has the name of a cloud folder gives way to the folder, and the folder that it leads to is not touched |
| S13 | diagnostics answers over IPC; `vapor report` exports config, logs, live captures, manifest |
| S14 | ignored names never sync in either direction and never manufacture a conflict copy |
| S15 | three versions of one file are one `conflict` decision naming each device; keeping the third device's version applies at once and trashes the others; the resolution syncs; the question closes |
| S16 | a plain local rm removes the cloud copy |
| S17 | a FIFO in the watched root never becomes a remote object and never wedges the queue |
| S18 | a downstream reader that closes the pipe early does not make the CLI panic |
| S19 | a cloud-side delete of an uploaded file propagates through the live changes feed, no reconcile |
| S20 | an offline edit that keeps the byte count is found by the startup reconcile and uploaded |
| S21 | a daemon whose only profile cannot be composed stays up and names the reason in status |
| S22 | a resource ceiling reaches the running daemon live; a restart-required key (`deviceId`) is reported |
| S23 | SIGKILL mid-upload, restart: the upload completes, trees match, nothing duplicated |
| S24 | SIGKILL mid-download, restart: the download completes and the local copy matches |
| S25 | file rename, directory rename with children, and a move across subtrees converge to the same shape in the cloud |
| S26 | `rm -rf` of a tree removes it from the cloud; the name coming back as a file converges on both sides |
| S27 | a file deleted locally while the daemon was down is deleted in the cloud on restart when the cloud copy is unchanged, and restored when the cloud copy changed meanwhile |
| S28 | a file deleted in the cloud while the daemon was down is removed here into the trash on restart when the local copy is unchanged, and re-uploaded when the local copy changed meanwhile |
| S29 | push-only uploads, overwrites a divergent cloud edit, removes a cloud-only file, never downloads; a cloud folder with the name of a link here goes, and no file of where the link leads goes up |
| S30 | two profiles in one daemon sync their own roots with their own durable state and never cross |
| S32 | with the state DB deleted, a restart rebuilds the index from both trees without loss or invented conflicts |
| S33 | two cloud files differing only by case both materialize locally, the second as a conflict copy aliased to its own cloud object; an edit to the copy reaches that object and the cloud gains no third file; one question offers Rename, and that gives the copy a number on both sides |
| S34 | the cloud root disappears mid-run: sync blocks with Error; it returns: work resumes and converges |
| S35 | the shipped `vapord` binary starts, syncs, and shuts down cleanly like `vapor run` |
| S36 | nested directories flow up and down; an emptied directory's files are removed |
| S37 | push-only overwrites a same-size cloud edit with no index row for the pair |
| S38 | a cloud name that would alias a differently-cased local file never rewrites either cloud object, materializes once as a conflict copy, and a second reconcile adds nothing |
| S39 | a write reported moments before SIGTERM becomes a durable intent at shutdown and uploads right after the restart |
| S370 | a daemon on a disk that takes 1.5 seconds for each write that somebody waits for ends with no such wait and inside its limit. The next daemon knows that the stop was in order, and an edit from right before it goes to the cloud. A small library in the process of the daemon makes the calls slow (`tools/e2e/src/slow_disk.c`), so nothing else on the machine changes |
| S297 | a package folder that a tool replaced while the daemon was down, and a file that `tar` put over the old one, sync although each file has the size and the time of the one before; a new copy with the same content is not sent again |
| S299 | a tool writes into a synced file and gives it its old size and date while sync is paused, and the folder of the file moves into another one while Vapor does not run; after the next start the cloud has the new content at the new place, and the folder is still one move |
| S307 | the user has a folder with the name, in other capitals, that a cloud folder gets, so Vapor works file by file; the user makes a new file in the old folder, and the cloud folder gets one more name; the new file stays in the old folder on both sides |
| S357 | A daemon that stands still for 33 seconds right after it removed a folder that left the cloud, as on a device that sleeps, leaves an empty folder of that name alone that another device makes in the meantime; a folder that the user removes after that still leaves the cloud |
| S309 | the user lets two folders change names, and the cloud follows with moves; then another device removes a file in each of them; the files go here too and do not come back in the cloud, and the other files stay |
| S312 | `vapor stats` counts the files of both directions with a time for each that Vapor saw change, gives the same numbers while Vapor does not run, goes on after a restart, and counts one end that nobody asked for after a kill and none after a stop in order; the export and the file of the statistics hold no name of a file |
| S302 | while Vapor does not run, a tool writes into two synced files and gives them their old size and date, and the folder of one of them gets another name; the next start sends both, and the renamed folder is still one move |
| S305 | with no scan: a folder that just came down, that the user removes, and that comes back from the trash with its old dates goes up again; a file that just came down keeps its place in the cloud when the user gives it another name and takes the old one back; a file that this device just sent comes down again when another device removes it in the cloud and puts it back |
| S41 | a cloud edit made while the daemon was down that keeps the byte count is found by the startup reconcile and downloaded, with no conflict copy |
| S42 | a file removed on this device because the cloud deleted it lands in the trash; `vapor trash list` shows it and `vapor trash restore` brings it back and re-uploads it |
| S280 | a program that has a file open while a new version comes from the cloud, and writes into it after that, loses nothing: the old version with that write is in the trash with the reason `replaced`, or a conflict copy on both sides when the trash is off; the old version of a file that nobody has open goes to neither, and no temporary name stays in the folder |
| S43 | an empty folder appearing where the adopted local root was opens a `root-replaced` decision and syncs nothing; `reattach` merges the cloud into it with no deletion anywhere |
| S44 | a daemon started while the adopted local root is missing parks the profile with a `root-missing` decision, never re-creates the folder, and resumes on its own when the volume returns |
| S45 | a deleted cloud root is never re-created on Vapor's own; the `root-missing` decision answered `recreate` re-creates it and re-uploads this device's files |
| S46 | a name that is a file here and a folder in the cloud opens a `type-mismatch` decision and touches nothing; `keep-both` moves the file to a conflict name and brings the folder down |
| S47 | renaming a synced file locally moves the cloud object in place (same inode, no re-upload) and re-keys the index |
| S48 | renaming a synced file in the cloud renames the local file in place (same inode, no download) and leaves nothing in the trash |
| S49 | a sync root that is a whole volume of its own gets its trash in the folder of this install at `<volume>/.vapor/volume-trash/<install>/`: a cloud deletion is a rename on that volume (same inode, no copy onto the runtime directory's volume), `vapor trash list` shows it, restore puts it back, and the `.vapor` directory inside the root never syncs (needs a disk image) |
| S50 | local files whose names are not valid UTF-8 are one `folder-names` question for each folder and never reach the cloud; `rename` gives each one a name that both sides hold, and `skip` leaves the other ones here with no question after a restart (Linux only: macOS refuses such a name) |
| S51 | with a user at the keyboard, on battery, and Low Power Mode on, the startup scan runs with no request and an offline divergence resolves as a keep-both copy; under critical thermal pressure a new file waits and status says why; it uploads when the pressure clears |
| S52 | push-only removes a cloud-only folder and everything under it, one entry at a time, and never leaves the delete retrying |
| S53 | pull-only restores a synced folder removed on this device without leaving the folder's own event as a download that never completes, and removes a local-only folder file by file |
| S54 | an append made in place on the cloud object, which keeps Vapor's op-id tag, reaches this device as the canonical file and is neither dropped as an echo nor turned into a conflict copy |
| S55 | a `gdrive` profile with no stored sign-in holds its queue instead of failing it, and `vapor status` names the profile and the command that ends the hold (needs a secret store) |
| S56 | renaming a synced file on this device so that only the case of its name changes moves the cloud object to the new spelling (same inode), with no conflict copy, no deletion, and nothing in the trash (needs a volume that folds case) |
| S57 | renaming a synced file in the cloud so that only the case of its name changes renames the local file to the new spelling (same inode), with no conflict copy, no deletion, and nothing in the trash (needs a volume that folds case) |
| S278 | a synced folder that gets the name `Straße` in the place of `Strasse`, which the disk takes for one name, is one rename of the folder and no copy: renamed on this device, the cloud folder is the same one under the new name (same inode), and back to `Strasse` in the cloud, the folder on this device is the same one too; the files are as they were on both sides, with no conflict copy, no question, and nothing in a trash (needs a volume that folds case) |
| S58 | a synced file moved out of the folder and moved back a few seconds later stays in the cloud |
| S59 | an upload that waits for bandwidth leaves the daemon near idle: well under half a core while the transfer is held |
| S60 | after a keep-both conflict whose download outlasts the debounce window, the version that won stays in the cloud and both versions end on both sides |
| S61 | a home with no sync scope starts a daemon that syncs nothing and creates no folder, and status says unconfigured and names the command; setting the two roots, one config set each, starts the profile with no restart |
| S62 | setting pull-only prints what the mode does; the daemon then syncs nothing, in either direction, and status says the mode needs a confirmation; after the decision is answered enable the mirror runs |
| S320 | after `vapor pause`, a change of `vapor.json` that comes right before `vapor resume` holds for all the work of the resume: a `pull-only` mirror that the user set to `two-way` does not run one more time over an edit of this device, which comes to both sides, for `vapor resume` and for `vapor resume --profile`; and a file that a new ignore rule hides does not go to the cloud |
| S63 | vapor profiles add sets a fresh install up with one command and no restart, under the name it is given, and refuses when no terminal can ask and a folder is left out; it refuses a cloud folder inside the local folder, a local folder inside the one of another profile, and a pull-only profile on the folder of another profile; remove with no daemon forgets the sync state and leaves the files on both sides |
| S64 | a folder rule hides a folder and not a file of that name; a negation under an excluded folder stays excluded for the watcher as it does for the walk; a file that a rule change frees syncs with no restart and no reconcile request |
| S65 | vapor report replaces every folder path and file name by a code in the config, the logs, and the live state, and says so; --keep-paths keeps them and says that the report is not for a public issue |
| S66 | vapor status counts the paths that the ignore rules keep out of sync, and vapor ignored lists each one with its rule, a folder one time and never a file that only shares a folder rule's name |
| S67 | in push-only, a file whose name the cloud respells so that only the case changes gets this device's spelling back in the cloud, with no restart and no reconcile request (needs a volume that folds case) |
| S68 | a file that left both folders while the daemon was down, and that is put back on this device with the same bytes, is uploaded and never moved to the trash |
| S69 | a folder that moves into the sync root with a .gitignore of its own syncs by those rules: the files the rules hide never reach the cloud |
| S70 | vapor init takes a fresh install to a running sync with one command and no terminal, refuses when a folder is left out, and a second run changes nothing and says initialized |
| S71 | `vapor pause --profile` stops one profile while the other keeps syncing, `resume --profile` lets its file through, `reconcile --profile` is accepted, and a name with no profile behind it is refused with the names there are |
| S72 | an upload that finds the cloud folder's volume full is not failed: the profile reports that uploads wait; once there is room, `vapor reconcile` tries the waiting upload at once, with no wait for the next automatic try (needs a disk image) |
| S73 | a synced folder that is renamed in the cloud while Vapor does not run: after the next start this device has it under the new name with its files, and no empty folder is left under the old one |
| S74 | a profile in `vapor.json` whose local folder is inside the one of an earlier profile does not run: `vapor status` lists it as suspended with the reason, neither of its folders is created, and the earlier profile syncs |
| S290 | a sync folder that comes back in two steps, as a disk does (an empty folder at its path, and a few seconds later the folder itself), is asked about as missing only: in the seconds between, `vapor status` says that Vapor looks again, and no question asks which folder to sync; the same holds for the cloud folder, and what the user saved meanwhile syncs after that |
| S75 | an empty folder where the adopted cloud root was never becomes deletions on this device, also when a sync is asked for before the next check of the root: no local file goes to the trash, a `root-replaced` decision opens, and `reattach` sends the local files to the new folder |
| S272 | another folder takes the path of the cloud folder of a profile that runs, and a sync is asked for before the next check of the root: in `two-way`, `pull-only`, and `push-only` that folder keeps each file as it was, this device takes nothing from it and puts nothing in its trash, and when the cloud folder is back, an edit and a new file that the user made meanwhile sync with it as the mode says |
| S76 | a `chmod`, a `touch`, or a rewrite with the same bytes of a cloud object never turns a local edit that waits for its upload into a conflict copy: the edit reaches the cloud under its name |
| S77 | a copy made in the cloud that keeps the modification time (`cp -p`, a Finder duplicate) arrives as a second file, and the original stays on this device |
| S78 | a synced file that changes on this device while an ignore rule hides it uploads when the rule goes, with no conflict copy |
| S289 | an ignore rule that names a file hides its conflict copies too: a copy that is on both sides when the rule comes and changes on this device stays as it is in the cloud, a copy that is made after the rule never goes to the cloud, `vapor ignored` names the rule for both, and both sync when the rule goes |
| S292 | a file that a crash left under a temporary name with no room for its own name comes back as `recovered-file~conflict-...`, stays out of the cloud over a scan and a restart, is in `vapor ignored` with the reason, and syncs when the user gives it a name |
| S79 | a version that an upload replaced unseen, left by the provider as a `~conflict-replaced` copy, is one conflict decision whose option says what the copy is, and the answer keeps it on both sides |
| S80 | two profiles on one cloud folder that both change one file before either upload lands keep both edits on both devices and in the cloud |
| S81 | a burst of new files that the watcher folds into one scan of their folder starts to reach the cloud a few seconds after the burst ends, not after the 30 s the scan may be put off for |
| S82 | a profile that `vapor profiles` adds, disables, enables, or renames while the daemon runs is started, stopped, or renamed within seconds; the other profile keeps syncing, and status asks for no restart |
| S83 | names with a backslash, here and in the cloud folder, are one `folder-names` question for each folder that shows each old and new name; one answer renames all of them on their own side, one that is taken gets a number and replaces nothing, both sides are equal after it, and no question is left; a file that gets a good name by hand ends its question |
| S266 | a file here whose name a cloud folder has that an ignore rule hides opens an `unsyncable-name` decision, and the daemon comes to rest: a new file, and one that synced before the folder came; the hidden folder stays as it is, and under another name the file syncs and the question is withdrawn |
| S273 | a synced folder that the user hides and removes on this device in the same moment, before any scan saw the rule, stays in the cloud, also when it left with the folder above it, whose other files leave the cloud; it comes back here when the rule goes, also when the rule goes before the removal was looked at |
| S84 | a state database that a newer build wrote, as after the install of an older one, is set aside next to itself at the start, the index is built again from both folders, and a file that left this device while the daemon was down comes back from the cloud: nothing is deleted on either side |
| S301 | another device removes a synced folder while the user saves one of its files and puts a new one in it: the other files leave this device and are in the trash, and the two saved files stay and are in the cloud again |
| S85 | 40 files that are removed one by one on this device leave the cloud, and 40 that are removed in the cloud leave this device: half of what the profile syncs each time, with no question to the user |
| S362 | another device takes a synced folder out of the cloud folder and makes one of its name at once, with one new file and one of the old ones. With no scan of everything the other old files leave this device, and the two that are there stay |
| S86 | a folder whose files another device moved into a new cloud folder, one by one, while Vapor did not run, is removed when everything left in it is a file that an OS wrote there by itself (`.DS_Store`, `Thumbs.db`), and those files are in the trash; a folder that holds anything else (an ignored build tree) stays as it is |
| S277 | a folder that is removed on this device, and that holds more than 10 000 entries in the cloud that a rule hides here, loses its synced file in the cloud and keeps what is hidden, and the daemon comes to rest: with the hidden entries in the folders of a `node_modules`, and with hidden files in front of the synced one |
| S87 | a synced file and a synced folder whose names both sides respelled in two ways while Vapor does not run end under the spelling of this device on both sides, with no conflict copy, no deletion, and nothing in the trash (needs a volume that folds case) |
| S88 | a disk mounted at a folder of the local root syncs in no direction: its files are not sent, a cloud file of that folder is not written onto it, the synced file that it hides is not removed from the cloud, and when the disk leaves nothing is deleted and the folder syncs again |
| S89 | `vapor profiles set` changes the mode of one profile in `vapor.json`, and the daemon that runs starts the profile again in that mode with no restart: it holds until the user confirms the mirror, then removes a file that only the cloud has; it then refuses a local folder that is not there, and the same change by an edit of `vapor.json` holds the profile and deletes nothing |
| S90 | a file that is deleted on this device leaves the cloud folder and waits in the trash of that folder (`.vapor/cloud-trash`, under its day and its path); the trash never syncs to the device, and a scan of everything neither brings the file back nor removes it from the trash |
| S91 | a synced folder with nested folders, empty folders, and more than sixteen files that is renamed on this device is one move of the cloud folder: the folder, a folder in it, and each file are the same ones under the new name (same inode), no file is moved or sent one by one, and nothing goes to a trash |
| S92 | a synced folder that is renamed on this device while Vapor does not run, with one file changed and one file added in it, is one move of the cloud folder at the next start (same inode); the changed file and the new file are sent, and each other file is the same object as before |
| S93 | a cloud folder path that `vapor profiles set` or an edit of `vapor.json` gives a running profile, and that names no folder, is made, adopted, and filled from the device with no question and no deletion on either side; a path that names a folder that exists holds the profile behind a question |
| S94 | a profile whose local folder changes keeps its sync index and its queue until the user answers: a path that is set back loses nothing, and after `reattach` no intent of the folder before is tried, no index row names it, the two sides merge, and nothing is deleted |
| S95 | a disk mounted at a folder of a cloud folder on a disk syncs in no direction: its files do not come down, no file of this device is written onto it, the synced files that it hides are not removed from this device, no scan fails, and when the disk leaves nothing is deleted, an edit made meanwhile goes up, and no conflict copy is made; a folder that this device removes while a disk is mounted two folders down in its cloud folder, over a synced file, loses its other files in the cloud, the folders on the way to the disk stay, the removal ends and no scan asks for it again, and the file that the disk hid leaves the cloud when the disk is away |
| S96 | a pull-only mirror removes no folder while a disk is mounted somewhere inside it, by the list of the mounts of the host: the folder that the cloud removed stays with the disk and its files, a folder with no disk in it is removed at once, and when the disk leaves the first folder is removed and no file of the disk is in the trash |
| S97 | a synced folder that a disk is mounted at on this device, and that gets another name in the cloud: its files come down under the new name next to the mount point, nothing on the disk moves or is added, and when the disk leaves the copies under the old name go to the trash and nothing is lost. The `filesystem` provider gives an entry no id, so this run goes file by file from the start: the pairing by id and its check of the volume are covered in Tier 1 and by a run with Google Drive |
| S98 | after `recreate` for the cloud root, a scan that runs while the uploads still wait for room in the cloud moves no file of this device to the trash: the sync index of the folder before is no evidence of a deletion in the new one (needs a disk image) |
| S99 | with Google Drive, a new file, an edit of it, and its deletion on this device each reach the cloud folder |
| S100 | with Google Drive, a new file, an edit of it, and its deletion in the cloud each reach this device through the changes feed, and the deleted file waits in the trash |
| S101 | with Google Drive, a file that gets another name in the cloud is the same file under the new name on this device (same inode), with no download and nothing in the trash |
| S102 | with Google Drive, a folder that gets another name in the cloud is one rename of the same folder on this device (same inode for the folder and its files), with its ignored file still in it and nothing in the trash |
| S103 | with Google Drive, a file that changed on this device and in the cloud while Vapor did not run keeps both versions on both sides, and the timeline names the file |
| S104 | with Google Drive, a daemon that is killed while a large upload is on its way sends the file again after the restart: the cloud holds it one time, byte for byte |
| S105 | a sign-in that Google refuses holds the profile with its queue intact and names the command; a new sign-in ends the hold with no restart, and the file that waited reaches the cloud (Google Drive mode) |
| S265 | `vapor auth logout` in the middle of an upload stops it: the status right after the command asks for a sign-in, the cloud gets no whole file, and nothing fails; `vapor auth login` ends the hold within seconds, and the file arrives (Google Drive mode) |
| S106 | a daemon whose access token is past its time gets a new one from Google and syncs, with no question to the user and no write into the secret store (Google Drive mode) |
| S107 | a daemon whose access token Google Drive refuses, before its time is over, gets a new one and sends the request again: sync goes on with no question to the user and no write into the secret store (Google Drive mode) |
| S108 | with Google Drive, a synced folder that is renamed on this device is one move of the cloud folder: the folder and each file in it keep their ids, so nothing is sent again and nothing is removed; of two files with the same text, one that gets another name while the folder of the other one does, also right after a save that changed nothing, each keeps its own object |
| S113 | `vapor profiles set` changes the limits of one profile in `vapor.json`, and the daemon that runs takes them with no restart and without starting the profile again: a lower CPU ceiling and a boost turned off show in status, a value outside its range changes nothing, and `null` gives the profile the global values back |
| S116 | an upload that reached the cloud in a daemon that stopped before it recorded the outcome, followed by one more save while the daemon is down, ends with the newest save under the name on both sides and no conflict copy (a state database put back from before the upload stands in for the kill) |
| S117 | in `push-only`, renaming a synced file on this device moves its cloud object (same inode): the file is not sent again, and nothing goes to the trash of the cloud folder |
| S118 | `push-only` sends no file whose bytes the cloud folder holds already: a first sync onto a folder that holds the same files and a save of the same bytes keep each cloud object (same inode), and a file that differs is replaced |
| S119 | in `pull-only`, a cloud folder that goes missing holds the profile behind a `root-missing` question with no answer to choose: `vapor decisions` says that Vapor waits and how to change the path or the mode, a `recreate` answer is refused and makes no folder, the device keeps every file, and the folder that is put back lifts the hold and the question |
| S120 | another folder at the path of the cloud root holds the profile behind a `root-replaced` question and deletes nothing; when the adopted folder is put back the hold lifts with no answer, the question goes, and the profile syncs again |
| S121 | in `push-only`, a device folder that goes missing holds the profile behind a `root-missing` question with no answer to choose: a `recreate` answer is refused and makes no folder, the cloud folder keeps every file, and the folder that is put back lifts the hold and the question |
| S122 | a file that another program writes slowly into the cloud folder arrives on this device complete, with no conflict copy, a bounded time after the writer ends, and the daemon uses under a second of CPU while the writer writes |
| S123 | a file on this device that grows while its upload runs reaches the cloud complete, with no conflict copy, a bounded time after the writer ends |
| S124 | `vapor config set` refuses a limit outside its range with the words and the range of `vapor profiles set`, for a dotted key, a whole group, and a group inside `profiles`; `vapor.json` stays as it was, and a value inside the range still applies live to the running daemon, with no warning for a pair of limits that a documented rule settles |
| S125 | the command that moves the first profile into the `profiles` list takes the top-level `provider` and `syncMode` out of `vapor.json` with the roots, so the entry is the one place for them; `vapor config get syncMode` says that no profile uses its value; the running daemon keeps the profile running with no new one-way question, and the mirror goes on syncing |
| S126 | `userActivity` takes `auto`, `always`, and `never` and refuses another value; a daemon on the host's own throttle inputs applies a change with no restart and logs what it does on this host; where the host gives no input signal, `always` holds sync at `throttled` and `never` never gives `suspended` |
| S127 | `vapor profiles list` gives the limits in effect after the merge of the top-level groups with those of the enabled profiles, each with the profile that it comes from, and the running daemon applies the same CPU ceiling and boost state; `vapor profiles set` says which limit that it wrote the daemon does not use as written; a disabled profile counts for nothing |
| S130 | a `push-only` first sync onto a cloud folder that holds the same files sends nothing and counts no mirror revert in `vapor status`; an edit in the cloud that the mirror puts back counts one |
| S131 | in `pull-only`, `reattach` of an empty folder at the path of the cloud root holds the profile behind the `one-way-mode` question, also after a restart, and removes nothing on this device; a yes to that question, which does not say that the new folder is empty, is refused and only gives it the text that says so; the mirror runs over the new folder only after the user confirms `pull-only` with that text |
| S132 | a file that a program saves in place while its upload runs, with the size and the modification time that it had, reaches the cloud as the whole last save: no version that was never on this device lands, and no conflict copy is made |
| S135 | the files that a disk hid in a folder of this device are in sync again when it leaves, with no `vapor reconcile`, after a scan that ran while the disk was there: an edit made in the cloud meanwhile comes down, nothing lands on the disk, and a file that the user removes after the disk left leaves the cloud and stays gone (needs a disk) |
| S136 | a disk that leaves a folder of the cloud folder asks for a walk of that folder: an edit made on this device while the disk hid the cloud copy reaches the cloud with no `vapor reconcile`, and nothing lands on the disk (needs a disk) |
| S137 | an upload whose cloud folder gets a disk mounted over it while the bytes are sent writes nothing on the disk and leaves no staged file behind when the disk leaves; the file lands after that (needs a disk) |
| S138 | a cloud root that is removed file by file, its marker and the folder last, removes nothing on this device: each deletion waits for the cloud to stop removing, the root counts as missing first, and the trash stays empty |
| S139 | with Google Drive, a file that is deleted on this device, and that another device writes again while the deletion waits for a place to run, stays in the cloud with the content of the other device and comes back to this device: the deletion removes only the object that it compared |
| S140 | a folder that left this device and the cloud leaves no index row under it: a file that comes back in it with the content it had is sent to the cloud, and does not go to the trash as a file that the cloud deleted |
| S141 | a disk mounted inside the local folder or inside the cloud folder is counted and named by `vapor status`, the one in the cloud folder by its path there, and listed by `vapor ignored` with its cause and no rule; with no daemon `vapor ignored` lists the one of this device and says that the cloud ones need the daemon; a disk mounted in the local folder while the daemon runs is counted with no scan asked for, and when the disks leave while it runs the count is zero with no scan asked for (needs a disk image) |
| S142 | a file whose writes never pause, on this device or in the cloud folder, is counted by `vapor status` as waiting for its writer and is not sent; when its writes stop it syncs whole and the count is zero |
| S143 | while the daemon holds a throttle state after its cause ended, `vapor status` gives the reason for which the state was entered and says that it is held, never the reason of the state that comes next |
| S144 | an ignore file with a byte that is not UTF-8 still hides what its rules name, at the start and for a live write, and the daemon log names the file |
| S145 | a synced folder that gets a name in other capitals on this device while a large file in it uploads ends with one copy of every file under the new name on both sides: the cloud folder is the same one moved, with no conflict copy, no warning, no deletion, nothing in a trash, and no index row under the old name (needs a volume that folds case) |
| S146 | with Google Drive, a synced folder that gets a name in other capitals on this device while a large file in it uploads is one move of the cloud folder: the folder and the files that it held keep their ids, the large file is in the cloud one time under the new name, no index row stays under the old name, and nothing is kept twice or removed (needs a volume that folds case) |
| S147 | 160 folders that each hold the common Node `.gitignore` keep every rule: a `.env` in the first and in the last folder stays on this device, and a plain file in each folder syncs |
| S325 | in a project that ignores `logs/`, `build/`, and `local_*`, every file of `.git` is in the cloud, with the reflogs, the branches `build/first` and `local_try`, and the submodule `deps/library`, at the start and for a commit made meanwhile; `git fsck` is clean there; the files that the rules hide in the project stay on this device, and so do a folder of `.git` that a rule names and a `.git` that a `.vaporignore` leaves out; `/*` in the `.gitignore` of a project hides its files and not its repository |
| S326 | the update from a version whose rules hid parts of `.git`: at the next start the reflogs and the branch `build/first` go up as new files, with the commits made while Vapor was stopped; no conflict copy is made, nothing goes to a trash, no question is asked, and the copy is a whole repository |
| S327 | the same update while the cloud holds an older version of the hidden parts, which another program left there, and git packed the branch here: the branch `build/first` on this device stays at its last commit, the cloud gets it and its reflog, and no conflict copy is made |
| S376 | two devices update one after the other from a version whose rules hid the reflogs, and each had stashes of its own: `git stash list` names all of them on both devices, the last one first, no conflict copy is made, and nobody is asked; a `git stash pop` on one device and a `git stash drop` on the other one take the right entry, and nothing that was dropped comes back |
| S377 | two devices update one after the other from a version whose rules hid the whole `.git`, and each had a clone with a commit and a stash of its own, in a file for each ref and with packed refs: on both devices a ref or a reflog names each commit, `git log --all`, `git fsck`, and `git gc --prune=now` find no fault, and each commit is there after that |
| S347 | two full folders meet for the first time, and three files differ: the newer version of each keeps the name on both sides, whichever side it comes from, the older one stays next to it on both sides, and of two versions with one time the one of the cloud keeps the name; Vapor asks for each of the three which version stays, and where this device kept the name the answers say which one is newer and which one is older; the answer for the older one gives that one the name |
| S328 | a new install syncs a folder `vendor`, and leaves out at each depth what the tools make: the packages of Python and Yarn, the lock of an open document, the worktree of a coding agent, what Crush, Aider, and the Playwright server keep in a project, and the index of a checkpoint in `.git`, at the start and for a turn of the agent made meanwhile; the checkpoints themselves are refs, and they sync; `git fsck` is clean in the copy |
| S344 | a `git repack` puts a new pack of 20 MB in the place of the old one and of the loose objects, and macOS does not report that these are gone: they leave the cloud long before the next scan of everything, the old pack not before the new one is there, and the copy is a whole repository |
| S334 | while five commits of fifteen files go up and come down on a second device, the copy in the cloud and the one of that device are repositories that `git fsck` takes at each look: no branch, reflog, or index is there before its objects |
| S335 | the daemon is killed at the moment in which the cloud took no object of a commit yet, and could take everything else: the copy is a repository that `git fsck` takes, and a second device that gets that state can commit in it |
| S336 | in the first sync of a repository with a large pack, and after a `git repack`, no branch is in the cloud before the pack that holds its objects |
| S350 | in three repositories with a submodule and a linked worktree each, 450 random steps of git (150 in the whole suite), such as commits, rebases, merges, stashes, and `git gc`, while other files change and the daemon is stopped and killed: the copies are whole at each look and in the end the same, no conflict copy is made, no question is asked, Vapor writes nothing into a `.git` of this device, and the same steps outside of the synced folder give the same commits. a run that names it draws other steps and says its seed, and `--seed` repeats them; in a quarter of these a second device gets everything, and its copies are whole at each look too; in half of them another program put an old copy of each `.git` into the cloud before the first start, and nothing of this device goes back |
| S373 | in a repository whose branches git packed, the user merges a branch and removes it: at each moment the copy is on a branch that is there |
| S337 | another device sends a commit of the branch while `git rebase` runs here: Vapor writes nothing that git works with until the rebase ended, and the rebase ends with no error |
| S345 | a rebase stops at a conflict on this device, and its files come to a second device; when this device ends the rebase, the second one follows and has the same `.git`, also when it was off from the open rebase until after its end and a commit on top: a copy of an open rebase holds nothing there |
| S341 | after a `git gc` that left `.git/refs` with no file, and for a repository with no commit, git takes the copy as a repository |
| S342 | somebody removes `.git/worktrees` in the cloud while Vapor is stopped: the linked worktree on this device goes on working |
| S343 | an object that only a hidden ref names leaves the cloud, as after a `git gc` on another device: it stays on this device |
| S148 | with Google Drive, an idle profile sends no request about its cloud folder between two polls of the changes feed, and the feed polls each 5 s |
| S149 | with Google Drive, a cloud folder that gets another name, another place, or goes to the trash holds the profile behind a root-missing question at the report of the changes feed, the device keeps its files, a folder that is put back lifts the hold, and recreate makes a new folder with the files of the device |
| S150 | a scan goes on past a cloud folder that cannot be listed (mode 000): the other folder syncs both ways, `vapor status` names the folder in `blockedFiles` with "Permission denied", nothing under it changes on this device, the log names it in one INFO line and has no WARNING (the fault can pass), and once it can be read again a `vapor reconcile` syncs the file that waited (needs file modes) |
| S321 | with a user at the device, a long scan of everything runs and 100 scans of single folders (cloud folders with mode 000, which the scan set aside) wait for it: each of five files that are saved meanwhile is in the cloud within 15 seconds, while the scans still wait, and each scan ends once its folder can be listed (needs file modes) |
| S333 | `vapor status --json` has the numbers of a first sync of 38 files on a slow link: the files that are done and all of them, which never go back, also not over a kill of the daemon in the middle, and the bytes that are left; they are gone when the profile rests, and a later change has numbers of its own that are not those of a first sync |
| S353 | On a Mac, `vapor status --json` says `keepsAwake` while files move. A pause and `keepAwake` off each end that at once while files are left, and so does the end of the sync. On another system it is always `false` |
| S354 | A program changes a file of 40 MB during each of its uploads, so its bytes go up again and again and the file never arrives. On a Mac `keepsAwake` is `true` for the other files of the first sync. When only that file is left, it ends about 50 seconds after the first try that found the file changed. The file arrives once the program stops |
| S355 | With a user at the device a first sync runs at the ceilings of the idle boost, also after a kill of the daemon in the middle, and the memory ceiling stays as it was. The battery slows it down, and it comes back. After it the usual limits hold, also for a later change. The first sync of a second profile, added with `--fast-first-sync off`, keeps the usual pace, also after a kill of the daemon |
| S352 | 300 projects, each with an ignore file of its own, sync while the daemon holds less than 150 MiB of memory, and the rules of each one hide its files |
| S151 | an edit of a synced file that another device puts in the cloud with the same bytes, while this device still sends it, ends with one file on both sides: no conflict copy, no warning, and nothing sent a second time |
| S152 | a save in a folder next to one where a tool rewrites 300 files twice a second reaches the cloud in seconds, and does not wait for the scan that the storm put off |
| S286 | a burst of new files in a folder whose scan is under way, after that scan passed the folder and went on in the 8,000 folders under it, reaches the cloud with no other change and no scan of everything |
| S295 | while Vapor does not run, another device moves one cloud folder away and removes another one, and makes a new folder with new files at each of the two places; this device has a copy from a backup at both. After the start the old folder is at its new place, each copy and each new folder has all its files, both sides are equal, and nobody is asked. A cloud folder that got another place in that time is the same folder on this device (same inode) |
| S153 | a `pull-only` first sync onto a local folder that holds the same files counts no mirror revert in `vapor status`; a touch of a file (the same bytes at a new time) brings no download and counts none; an edit that the mirror puts back counts one |
| S154 | a synced folder with nested folders, empty files, and more than sixteen files that gets another name in a cloud folder on a disk while Vapor runs is one rename on this device: the folder, a folder in it, and each file are the same ones under the new name (same inode), no file comes down or moves one by one, and nothing goes to a trash |
| S155 | a synced folder that gets another name in a cloud folder on a disk while Vapor runs, and that holds a file an ignore rule keeps on this device only: one folder stays on this device, under the new name, with that file in it, and no folder is left under the old name |
| S157 | a local root that is a link, and that gets another target while Vapor runs, is a folder that the profile did not adopt: a `root-replaced` question opens, nothing of the new folder syncs and nothing is deleted, and `reattach` merges the two folders |
| S158 | a local root that gets other capitals while Vapor runs, on a volume that folds case, stays the adopted folder and is watched under its new spelling: after the one scan that the new spelling starts, a file written in it reaches the cloud through the watch, with no question, and nothing is copied twice |
| S159 | a missing cloud root that the user writes another way (through a link to the folder above it) is the adopted root: the profile waits behind a `root-missing` question and makes no folder, the device keeps every file, and the folder that is put back lifts the hold |
| S160 | with Google Drive, of two profiles on one local folder whose cloud folders are one inside the other, the later one is held; after a restart it is held again before it looks at its cloud folder, and a file written while the daemon was stopped reaches the cloud folder of the first profile and never the one of the second |
| S161 | a synced folder that this device gives a name in other capitals, with an edit in it and a copy of it next to it, while the cloud folder on a disk gives it another name: the same cloud folder moves to the spelling of this device (same inode), the copy goes up as a new folder, the edit reaches the cloud, and nothing goes to a trash (needs a volume that folds case) |
| S162 | a synced folder that this device moves into another folder while the cloud folder on a disk gives it another name, with both changes made while Vapor is paused: the same cloud folder moves to the place of this device (same inode, and a file in it keeps its inode, so none is sent again), no second folder is left in the cloud, and nothing goes to a trash |
| S296 | while sync is paused, another device takes a synced folder out of the folder that it is in, and the user gives that one the name of the first folder: Vapor comes to rest, both sides hold the same files with the two folders at the places of this device, and no content is lost |
| S293 | with Google Drive, another device takes a folder out of the folder that it is in, while the user gives that one the name of the first folder: Vapor comes to rest, both sides hold the same files with the two folders at the places of this device, and no content is lost; and the cloud refuses a move of a folder into itself for good |
| S163 | with Google Drive, a take of the path of a cloud folder that went away, as the daemon takes the root that it adopted, finds no folder and makes none; the profile waits behind a `root-missing` question with every file on the device, and the folder that is put back is taken again and lifts the hold |
| S165 | a download that its volume cannot hold takes the room of the oldest day of Vapor's trash on that volume and lands with no wait, and the daemon log and `vapor timeline --json` say how many days and bytes went (needs a disk image) |
| S166 | an upload that the volume of a cloud folder on a disk cannot hold takes the room of the oldest day of the trash of that cloud folder and lands with no wait, and the daemon log and `vapor timeline --json` say how many days and bytes went (needs a disk image) |
| S167 | with Google Drive, a folder that this device sent up has its id in the index with no scan; when this device moves it into another folder while the cloud gives it another name, both while Vapor is paused, it ends as the same cloud folder moved to the place of this device: the folder and each file in it keep their ids and their content, no second folder is left in the cloud, and nothing goes to the trash of this device |
| S287 | with Google Drive, a file and a folder that this device moved, and that both sides then moved back while Vapor was paused, keep the removals that the user made after that: the file, and one file of the folder, leave the cloud, and neither one comes back to this device |
| S168 | a synced folder that is renamed on this device while Vapor does not run, after an edit in two of the sixteen files that tell the folder by its index, is one move of the cloud folder at the next start (same inode); the two edits are sent after it, each other file is the same object as before, and nothing goes to a trash |
| S169 | a copy of a synced folder that keeps the times of its files, with an edit in two of them, made while Vapor does not run and with the folder itself removed, is a new folder in the cloud at the next start and not the old one under another name: it holds each file one time and the two edits, on both sides, the old cloud folder goes, and there is no conflict copy and no question |
| S170 | twenty synced files that this device moves into another folder while large uploads hold every place for an upload, for longer than the nine seconds that a deletion waited before, are twenty moves of the same cloud objects: nothing is removed from the cloud, sent again, or put in a trash |
| S171 | with Google Drive, synced files that this device moves into another folder while large uploads hold every place for an upload, for longer than the nine seconds that a deletion waited before, are moves of the same cloud objects: the deletion of each old name could take a place in the paced lane of small work at once, and it waits while the upload of its size waits; each file keeps its id, nothing is removed from the cloud, and nothing goes to the trash of this device |
| S172 | `vapor trash` lists what a deletion put in the trash of a cloud folder on a disk next to the trash of this device, each with its place; `restore` puts a file of the cloud trash back while the daemon runs the profile and with no daemon, and the file comes down again; `empty --yes` removes both places and counts each |
| S173 | the trash of a cloud folder on a disk loses its days past the retention also while its profile is disabled, with the cloud folder written with `~` in `vapor.json`: at the start of the daemon the old day goes, a day inside the retention stays, and the daemon log counts the day |
| S174 | a disabled profile whose local folder is on a disk loses the entries of its trash on that disk that are past the retention, at the next start of the daemon, and so does a profile that left `vapor.json`, in the folder of this install there; the folder of another install on that disk, with the same profile id, and the trash folder that the disk had before installs had a folder each keep their entries (needs a disk image) |
| S175 | with Google Drive, a folder that another device made and filled outside the synced folder before this daemon first started, and then moves in, reaches this device with every file and subfolder in it |
| S176 | a synced folder of 400 files in 20 folders, removed at once on this device so that its burst is compacted into a scan of the folder, leaves the cloud with the folder too, and a later scan of everything does not bring it back |
| S177 | a folder removed on this device whose cloud folder holds a file and a folder that do not sync stays in the cloud with them and comes back here empty, with one cloud-only-files decision that names the file, and the folder as a folder that goes with all it holds; a second removal opens no second question, and neither does a scan for the names; a removal that finds one more such file opens a new question with every file, and an answer to the old one fails and moves nothing; remove moves all to the trash of the cloud folder and the folder leaves both sides |
| S178 | with Google Drive, a folder removed on this device whose cloud folder holds a Google Docs file stays in the cloud with that file and comes back here empty, with one cloud-only-files decision that names the file; remove moves the file to the trash of Google Drive and the folder leaves both sides |
| S288 | with Google Drive, this device has another folder at the place of one that was moved in the cloud: a new folder, one with a file of an old name, one that came back from a backup, and one that the user makes while Vapor runs. Each keeps its files at its place on both sides, and the moved folder is on both sides with all that it held. A folder that a program saved as a whole, and that went up since, follows the cloud as one folder. Nothing goes to the trash of this device |
| S294 | with Google Drive, five packages whose files all have the date that npm gives them, the same names and sizes, and two of three files with the same text: a tool gives four of them another name and puts new ones at the places of the first two, and a new version comes next to an old one that goes. Each file is there on both sides with its own content, none has that of another package, and no file loses its cloud object to another one with the same text |
| S300 | with Google Drive, another device removes a synced folder while a large file that the user saved in it goes up: its other files leave this device and are in the trash, and the saved file stays and is in the cloud again, byte for byte |
| S303 | with Google Drive, saves of synced files whose uploads a kill cut off reach the cloud after the restart; and while Vapor waits to hear whether Drive still makes one of the lost uploads, it asks for the versions of no file and looks up no name |
| S282 | with Google Drive, a file takes the name of a synced folder here, and a folder in it holds a Google Docs file in the cloud: one question names the document, the daemon comes to rest while it waits, `remove` takes the document and the folders out of the cloud and sends the file up in their place, `keep` leaves them and asks at once whether the file or the folder stays, and when the user removes the document in Google Drive with no answer, a scan ends the question and sends the file up |
| S179 | a synced folder that this device replaces with a file, while another device puts a new file in the cloud folder, opens one type-mismatch question that names the new file; both sides keep what they hold, nothing waits, and keep-both brings the cloud folder down and sends the file under a conflict name |
| S180 | with Google Drive, a folder that the changes feed brought to this device, and that then gets another name in the cloud, is one rename of the same folder on this device (same inode for the folder and its files), with its ignored file still in it and nothing in the trash |
| S182 | with Google Drive, two synced folders that each hold a file sent from this device and a file that came down, replaced here with files while Vapor is paused: the cloud folder that holds only what the index saw goes with no question and the file takes its name; the one where another device put a new file opens one type-mismatch question that names that file, and both sides keep what they hold |
| S183 | with Google Drive, a cloud folder that this device made at its first contact and filled, while another device made the same folder and Drive made that one first, is merged into the first one with no question: the profile holds while it runs and syncs with the first folder after, the files of this device move there, a file that both sent is there one time, the file of the other device comes down, the later folder is in the trash of Drive, and nothing goes to the trash of this device |
| S184 | a synced folder that is moved into another synced folder on this device while Vapor does not run, with a new file in it that is the first of the folder by name, is one move of the cloud folder at the next start (same inode); the new file is sent after it, each other file is the same object as before, and nothing goes to a trash |
| S185 | a synced folder that is renamed on this device while three files that another device put in its cloud folder come down, one in transfer and two that wait for their turn, is one move of the cloud folder (same inode); each file lands whole in the folder under its new name, the old name is made again on neither side, no staged file and no conflict copy is left, and nothing goes to a trash |
| S186 | while a synced folder that this device replaced with a file waits for the answer about it, another device removes a file from the cloud folder: the removal finds nothing under the file here and ends, nothing fails and nothing loops, and keep this device's removes the cloud folder and sends the file |
| S187 | a synced file that this device replaces with a folder, while another device changes the file in the cloud, opens one type-mismatch question that says the cloud file changed since the last sync; nothing goes up under the folder and nothing loops while it is open, and keep this device's removes the cloud file and sends the folder |
| S188 | a type-mismatch question about a file here over a synced cloud folder closes by itself seconds after the user removes the file, with no reconcile asked for, and the file that the cloud folder holds and this device never synced comes down |
| S189 | eight files of one size and one modification time that get other names in the cloud folder, one at a time, are each renamed on this device (same inode): none comes down again, and none goes to the trash |
| S190 | a type-mismatch question about a file here over a synced cloud folder, answered keep this device's after another device put one more file in the cloud folder: nothing moves, the answer is applied, and a new question names that file; keep this device's on the new question removes the cloud folder and sends the file |
| S191 | with Google Drive, a synced folder that gets a name in other capitals in the cloud while a large file in it uploads from this device keeps its name here until the upload ends; a file saved in it with no change, a file removed, and a new file wait for the rename with no try spent, and end under the new name: the unchanged file keeps its cloud object, the removed file is gone on both sides, the cloud holds one folder, and nothing goes to the trash of this device (needs a volume that folds case) |
| S192 | a first local folder that the system refuses to make holds the profile with no question: the status names the folder and the cause, the log gets one line, and the profile starts and syncs with no restart when the permission is there; when that folder goes away later and the system refuses the new one that recreate orders, the status gives the cause in place of the answered question, and the folder is made and filled when the permission is there |
| S193 | a folder that the cloud removed, and that holds only a file that the OS wrote (`.DS_Store`), goes with that file when the volume of the sync root refuses a trash folder: a worker copies each file to the trash of the runtime directory, `vapor trash list` shows both, and nothing is made at the top of the volume (needs a disk image) |
| S194 | a synced folder that another device renames in the cloud while a large file in it uploads from this device, right after a save, a new file, a deletion, and a rename of the user in it, is one folder under its new name on both sides (same cloud folder); each act of the user is in it, the old name is made again on neither side, and no staged file and no conflict copy is left |
| S195 | a save, a new file, and a deletion in a synced folder while sync is paused, and a rename of that folder by another device in the same pause, end in one folder under its new name on both sides after the resume (same cloud folder): the save and the new file are in it, the deleted file is on neither side, and the old name is made again on neither side |
| S196 | a synced folder that the user moves out of the local folder, with a link left in its place, stays in the cloud with every file and opens one `type-mismatch` decision with two answers; no file is read, sent, changed, or written where the link leads, also when the cloud folder changes; `prefer-cloud` moves the link alone to the trash and brings the folder down |
| S197 | a synced folder that this device replaces with a file, while another device puts a new file two levels down in the cloud folder, opens one type-mismatch question about the folder; no intent fails, nothing waits, and prefer-cloud brings the cloud folder down with the new file |
| S198 | a file that is saved, and whose folder is then replaced with a file before the save goes to the cloud, holds nothing back: the queue drains, and the new file takes the place of the folder in the cloud |
| S199 | each option in `vapor decisions list` and `show` says what it loses, by the settings of that moment: for a folder here against a cloud file, keep-both loses nothing, and an answer that removes a side says trash, permanent as soon as the trash is off, and trash again when it is back on, for questions that were asked before; an answer that comes right after a change of the trash runs under the new setting: the cloud file is in no trash after the one, and in the trash of the cloud folder after the other; the confirmation of a mirror says permanent with the trash on |
| S200 | with Google Drive, a save, a new file, and a deletion in a synced folder in the moment in which another device gives the folder another name, before the changes feed reports it, end in the same cloud folder under its new name: the cloud holds one folder, a file with no change keeps its object, the saved file keeps its object with the new bytes, the deleted file is gone on both sides, and nothing goes to the trash of this device |
| S201 | `vapor trash list --json` gives a count, a size, and a mark for each profile and place, and the same mark for the same items after their disk was connected again; `empty --yes --mark` removes the set that has the mark, and refuses with the code `trash-changed` and removes nothing when an item came since; with the disk away, the list names both places as away with exit code 0, and its text does not say that the trash is empty; a refused `restore --json` gives a code |
| S202 | `vapor uninstall` with a runtime directory of its own is refused while a daemon runs on it (`daemon-by-hand`, nothing removed); after the stop it removes the settings, the state, the logs, and the sign-ins of that directory; the local folder, the cloud folder with the trash in it, the trash of this device, and the sign-in of another runtime directory stay, and the report names them; a second run finds nothing to remove and ends with exit code 0 |
| S203 | `vapor uninstall --dry-run` names each step and what stays, and changes no file and no sign-in; with no answer to its question the command is refused (`needs-confirmation`), and with a secret store that does not answer too (`look-failed`), each with exit code 1 and nothing changed |
| S204 | `vapor uninstall --empty-trash` removes the trash of this install on the disk of the local folder, and then the whole runtime directory; the trash of another install on that disk, the trash of the cloud folder, and both synced folders stay; with the disk away the command names the trash that it cannot read (needs a disk image) |
| S205 | each question of `vapor decisions list --json` has a mark; after a version of a conflict changed and the daemon rewrote the question under its number, `resolve --mark` with the old mark is refused with the code `versions-changed` on stdout alone, and each version stays; the new mark is taken, and the chosen version syncs |
| S378 | a file with a conflict copy gets other capitals, first in the cloud folder and then on this device, and then the copy does: the question about the two versions keeps its number and offers both, nobody asks about a second file, also after a scan, and the version that the user chose syncs under the name of now (on a disk that takes two such names for one) |
| S206 | with the trash turned off after the list, an answer with the mark of the option that said `trash` is refused with the code `versions-changed`; an answer that was taken, and that waits in a pause while the trash goes off, is not applied: the question opens again under its number and says `permanent`, the timeline says why, and the file stays; the answer with the new mark is applied |
| S207 | a conflict about a name with an accent is answered, and an item of the trash of a cloud folder is restored, with the accent in the other Unicode form, as an argument from a Mac app has it; with a `vapor.json` that cannot be read, `decisions list --json` fails with the code `configuration-unreadable` and the reason, and `trash list --json` names that reason in `problems`; both are as before when the file is back |
| S208 | with no profile, `vapor auth login --provider` stores the sign-in under the id that the first profile gets and writes nothing else; `vapor auth status --json` lists it as `pending`, `vapor auth logout` removes one that is for no profile, and a refused `login --json` gives a code on stdout alone; `vapor init` takes the stored sign-in; the question of a one-way mode comes with the report of `vapor init`, the daemon that takes the profile in the same moment asks no second one, and the answer with its mark starts the mirror |
| S209 | with no profile and no daemon, `vapor folders list --json` gives one level of a cloud folder on a disk: each folder with its path, files and hidden folders left out, and `truncated` when there are more than the list holds; a path on stdin keeps its letters, and one on the command line takes the letters that are stored; a folder that is gone, a file, a folder with no access, a build with no Google client, and an account with no sign-in each give a code on stdout alone; nothing is written |
| S210 | `vapor profiles check --json` says what is at each of the two folders (`exists`, `new`, `not-a-folder`, `refused`, `unchecked`) and what would stop the profile, with the code of each problem and exit code 0; a profile that has the local folder already is named; the same folders given to `vapor profiles add` are refused with the same code, but a folder that the command may not read; the top of a cloud account is unusable, and an id that no profile can have is refused; the check writes nothing |
| S211 | with Google Drive and a sign-in for no profile, `vapor folders list --json` gives one level of the account: files left out, two folders of one name as one row, a folder with a slash in its name with no path, and a path on the command line with the letters that Drive stores, or refused when Drive has the name in both Unicode forms; `vapor auth account` names the account and keeps its picture; `vapor profiles check` says that the cloud folder is new and makes nothing; after the start of `vapor init` the daemon makes that folder and syncs into it |
| S212 | vapor profiles remove with a running daemon deletes the sync state and the sign-in of that profile alone, puts back the file that a stopped deletion left in the trash of its cloud folder, and names the trash that stays; every file on both sides stays, and the upload that another profile has in flight goes on and ends |
| S213 | a removal that the daemon does not end in time answers, shows in vapor profiles list with what it waits for, and keeps its id taken, also from the id that vapor profiles check gives for a name; the next start of the daemon ends it after a SIGKILL, also when vapor.json names the id again, and the new profile starts with no sync index of the old one; when the daemon dies while the command waits, the command ends the removal itself |
| S214 | the last profile is removed while the daemon runs, and the install has no profile then; a profile with the same id on the same folders starts with no sync index: what left one side meanwhile comes back from the other, and nothing is deleted or put in the trash |
| S215 | a file that is added, changed, renamed, and removed on this device, and one that comes from the cloud and goes there, each have a row in `vapor timeline` with the name, the side, and what happened; `--files` gives only those rows and `--events` none of them |
| S216 | a sync of more files than `timelineLimit` pushes neither a conflict nor the file of another profile out of `vapor timeline`: each profile keeps its newest files, and the answer counts the ones it dropped |
| S217 | with Google Drive, a file that another device makes, renames, and removes has a row in `vapor timeline` for each of the three, and so has a file that this device sent when the daemon was killed before it read the answer of Drive: after the restart it has one row, and the object keeps its id and its time. It needs the sign-in of the test account, so the default run and CI skip it by name |
| S218 | an adopted local folder that the system does not show, under a running daemon and at a start, holds the profile with no question: the status names the folder and the cause and never says that it is missing, no file is deleted on either side, and when the permission is back the profile syncs with no restart what changed on each side in the meantime |
| S219 | a `root-replaced` question names the folder that is there: when a third folder takes the place of the second one, the question is written again under its number with another mark, and the answer with the old mark is refused with the code `versions-changed`; an answer that was taken, and that waits while the daemon is stopped and a fourth folder takes the place, is not applied: the timeline says why, and a new question is about that folder; no file of a folder that the user did not answer for reaches the cloud, and the answer for the folder that is there merges the two sides |
| S221 | in `push-only`, `vapor trash list` says that an item of the cloud folder goes back to the local folder, and `vapor trash restore` puts it there: the mirror sends it, and it stays in both folders; in `pull-only`, the list gives no path and the code `trash-pull-only` for each item, a restore of an item of either place and an empty of the cloud folder refuse with that code and change nothing, and a plain `empty` removes what is on this device only and names the place that it passed over |
| S222 | a local folder whose root marker does not fit on a full disk syncs and is known by its folder: another folder at its path asks `root-replaced` and no file leaves the cloud, the folder that comes back syncs on with no question, and the marker lands once the disk has room (needs a disk image) |
| S223 | `vapor timeline` counts, for each profile, the events and the synced files that it no longer lists: a quiet profile whose events the others pushed out has their exact number, a busy profile the number of its files that fell off, and a profile that lost nothing is not counted |
| S332 | `vapor timeline --after` the cursor of an earlier answer gives only what came later, and nothing when nothing did; after a restart of the daemon, whose entries count from 1 again, it says that it does not continue and gives everything |
| S224 | a file that the daemon cannot read is listed by `vapor blocked`, as text and as JSON, with its profile, the reason, its tries, and the time of the next try, also with the daemon stopped and with `--profile`; it counts one time, also after a scan found it too; an unknown profile is refused; when the file can be read again a scan syncs it and the list is empty; while an ignore file at the top that cannot be read holds the whole profile, `vapor blocked` gives that reason and does not say that every file can sync |
| S225 | an answer to make the local root again that the system refuses is tried again at the pace of the root check: once the permission is there, the folder is made and the profile syncs within the check, not minutes later |
| S226 | a file that the cloud folder refuses for good counts as failed in the status; when the user removes the cause and asks for a sync, the file syncs and the failure ends with it, with no restart |
| S227 | `vapor profiles check --stdin --json` with a name and no id gives the id that the new profile gets: the name in the letters of an id, or a numbered one when a profile has that id; `vapor profiles add` takes that id with the name; the check writes nothing |
| S229 | `vapor profiles set --stdin --json`, as the Settings of an app run it, gives the one-way question in its answer; the daemon that runs asks that same question, with the same id and mark, and removes nothing until it has the answer; the answer by that mark makes the mirror run, and what it removes is in the trash; a change back to `two-way` gives no question |
| S230 | a cloud folder path that names no folder, given to `vapor profiles set` on stdin as an app gives it, is written in `vapor.json` and made with the letters that were given, then adopted and filled from the device with no question |
| S231 | a synced folder that gets a spelling on this device that a .vaporignore rule with a wildcard hides, and that did not hide the one it had, is a removal and not a move, for the rule `[!A-Z]rchive/` and other capitals and for the rule `Cafe*/` and a name with an accent: each file that the index vouches for leaves the cloud folder for the trash of that folder, a folder in it leaves the cloud with its file, a file that changed in the cloud and one that this device never had stay in the cloud and do not come down, the folder stays on this device with its files, and nothing under the hidden spelling reaches the cloud (needs a volume that folds case) |
| S279 | a synced folder that is removed on this device, and that comes back at once with other capitals and one new file, ends in the cloud with the new capitals and that file only: the files that were removed leave the cloud with no scan of everything |
| S232 | a synced folder that the cloud renames while this device gives it a name that a .vaporignore rule hides is no move in the cloud: the cloud keeps its name and its files, which come down as a new folder, the folder of this device stays as it is, nothing under the hidden name reaches the cloud, and nothing goes to a trash |
| S254 | on a device whose disk keeps capitals apart, a folder here whose name the cloud folder holds under other capitals, as a folder that an ignore rule hides, opens one unsyncable-name decision that names both, whatever it holds; nothing lands in the hidden folder and no upload is tried again; when the folder in the cloud gets another name, the question closes and both folders sync, with no restart (needs a disk image) |
| S255 | a case-sensitive local folder that holds `a.txt` and `A.txt`, and two folders whose names differ only in capitals, with a cloud folder that folds case: the first of each two syncs and goes on syncing, the second opens one `unsyncable-name` decision and no upload is tried again; another name that the user gives the file on this device closes its question, and the answer `rename` gives the folder a number: both sync, with no restart (needs a disk image) |
| S268 | with a case-sensitive local folder and a cloud folder that folds case, a synced file and a synced folder that move into `photos` here give the cloud folder `Photos`, which an ignore rule hides, no other name: it keeps its capitals and its files, and the hidden file does not come to this device; a synced file and a synced folder that move from `Docs` to `docs`, with both here, do not rename `Docs` in the cloud, and the file that stays in `Docs` stays on both sides; a folder renamed from `Work` to `work` gives the cloud folder its new name, also with a file from outside in it; a file of `Notes` that goes to `notes`, as `Notes` becomes `Archive`, renames nothing, and a file that is removed with `Plans`, as another one goes to `plans`, does not come back; none of the three asks anything; one `unsyncable-name` decision for each of `photos` and `docs` names both spellings, and what moved syncs once one of the two has another name, with no restart; a folder that gets other capitals and new content while Vapor is off, whose cloud folder a hidden file keeps, asks too, and does not wait without end |
| S233 | a local folder that is the top folder of a read-only exFAT card, which takes no root marker and keeps no creation time, syncs and is known by its volume: another card at its path asks `root-replaced` and no file leaves the cloud, and the card that comes back syncs on with no question (needs a disk image) |
| S234 | a local folder that is the top folder of a full FAT32 card syncs at once, with no wait for room, and is known by its volume: another card at its path asks `root-replaced` and no file leaves the cloud, the card that comes back syncs on with no question, and the marker lands once the card has room (needs a disk image) |
| S260 | a synced file and a synced folder that another device removes from the cloud while an ignore rule hides them here stay on this device, and go up again when the rule goes |
| S261 | with Google Drive, a synced file and a synced folder that leave the cloud while an ignore rule hides them on this device stay here, and go up again when the rule goes |
| S291 | `A.txt` and `a.txt` sync between two disks that keep capitals apart, and the user copies the folder of one side, with its root marker, to a disk that takes the two for one name, at the same path: both contents stay on both sides, nothing goes to the trash of this device, and no question opens about the folder; once with the folder of this device and once with the cloud folder |
| S274 | with the local folder on an exFAT card, the `._` file in which macOS keeps the extended attributes of a file does not reach the cloud, for a file of this device and for one that came down; the removal of the file leaves no `._` file on the card; a file that the cloud renames, and one that comes back from the trash, keeps its attributes and leaves no `._` file at the old name; and a folder that the cloud removed goes from the card although only a `._` file was left in it |
| S267 | with Google Drive, a synced file stays on this device when an older folder gets its name in the cloud, whether an ignore rule hides that folder or not, and it syncs again when the folder goes |
| S358 | with Google Drive, a folder with a slash, a backslash, two dots, a NUL, a name of 300 letters, and a letter that the disk does not know is one question that shows each old and new name; one answer renames each object by its id, so it is the same object in the cloud, one that is taken gets a number, everything comes down, also a folder with what is in it, and no question is left |
| S359 | with Google Drive, two files of one name with two texts are a question that lists both. `keep-both` gives the second one a number by its id and brings it down. `keep-1` and `keep-2` keep the one that they name on both sides, and the other one is in the trash of Google Drive |
| S360 | with Google Drive, a second file with the name and the text of a synced one stands for ten minutes and then goes to the trash of Google Drive with no question. The first one stays, and so does the file here. The scenario takes about twelve minutes |
| S361 | with Google Drive, a second file whose name differs from the one of a synced file only in capitals, and one with the other form of an accent, come down as copies and are one question with the answer Rename. It gives each a number on both sides, each object keeps its id, and no question is left (on a disk that takes two such names for one) |
| S310 | with Google Drive, a file that this device just sent stays when another file with the same content, one from years ago and one from a minute ago, gets its name in the cloud: neither object goes to the trash as a double of the other, and when the older one goes, the new one is still on both sides |
| S375 | with Google Drive and no scan, another device gives an older file the name of a file with the same content that this device sent a moment ago: the older file is not on this device under its old name any more, and the new file stays (known gap: the old name stays until the next whole scan) |
| S313 | with Google Drive, a save of a large file that is on its way when another device puts the old file aside as a backup and writes a new one is not lost when that device removes the backup: it is one conflict copy of the file that the user saved, on both sides, with an open question, and no file has the name of the backup |
| S316 | with Google Drive, two devices make one new folder at the same moment, and while Vapor joins the two somebody removes the first one: every file of the later folder stays on both sides, in one live folder of that name, with no question, and no file that the join moved is in the trash of this device; also when Vapor stops after some of the moves and starts again after the removal |
| S371 | with Google Drive, somebody puts a folder in the trash while a large file of it comes down: the other file of the folder leaves this device at once, while the large one still comes down, and the folder and the large file leave it after the end of the download, with no scan |
| S374 | with Google Drive, somebody puts a synced folder in the trash and gives a synced file its name, while this device has a new file in the folder: the file stays here under its old name, one type-mismatch question asks about the new one, and keep this device's removes the file at that name and sends the folder. The file is on both sides under its old name after it, also after a scan of everything |
| S281 | with Google Drive, two cloud folders that this device can hold only as one (`Strasse` and `Straße`, `Photos` and `photos`, `Music` and `music`) are not mixed: the files of one of the two come down, the other one stays in the cloud with its files, also a file with the same name and other content, and a file that another device adds to it moves nowhere; the timeline says so one time for the folder, and the folder comes down when it or the one here gets another name, or when the one here is removed, which takes only its own files out of the cloud; and a folder that gets other capitals while Vapor is off, when another device made a folder of that name, ends as one folder with the files of both |
| S308 | with Google Drive, two folders or two files that get one name in one place take no file from this device, whether one of them gets the name, moves in from another place, or is new: the one that Drive made first has the name, what this device had of the other one stays here from the first moment, also after a whole scan and also when both have a file of one name, the scan asks one question about each pair, and when each has a name of its own again the next scan leaves the same files on both sides and no question |
| S318 | with Google Drive and no scan, the end of a name that two files in one folder have: when the first file goes, the second one comes under the name; when an older file that took the name gets another one, each file is here under its own name; and when one of two files gets another name after a scan asked about the pair, both are here and the question about the name is gone |
| S235 | a `pull-only` mirror compares a file that this device reports as changed before it downloads it: the same bytes written in place and a change of mode bring no download, and the file keeps its inode; other bytes of the same size bring the content of the cloud back |
| S236 | with Google Drive, a `pull-only` mirror compares a file before it downloads it: the same bytes written in place, a change of mode, a new version in Drive with the same bytes, and the same bytes in place again bring no download, no request for content, and no new inode; after the new version, the md5 that the stat of Drive gives answers for it; other bytes of the same size bring the content of the cloud back with a download |
| S249 | in `push-only`, a local path that leads to no folder at the first contact holds the profile behind a `root-missing` question with no answer to choose: Vapor makes no folder there, also after a restart, and the cloud folder keeps every file; when a folder is there, the mirror asks for its confirmation before it runs, and no question is left |
| S250 | in `pull-only`, a cloud path that leads to no folder at the first contact holds the profile the same way: Vapor makes no folder there, the device keeps every file, and the mirror asks for its confirmation when a folder is there |
| S251 | with Google Drive, a `pull-only` profile whose cloud path leads to no folder at its first contact makes none and waits behind a `root-missing` question, and the device keeps its file; the folder that somebody makes there is adopted, and the mirror runs after its confirmation |
| S237 | `vapor profiles add --json` of a `pull-only` profile with no terminal opens the question of the mode and gives it: `vapor decisions list` has that question, with the same id and mark, and no other; the daemon holds the profile on it and asks no second one; the answer `enable` with that mark lets the mirror run |
| S238 | a folder that was the local root before the profile moved to its parent is a folder of the profile: other capitals of its name, given on this device while the daemon runs, reach the cloud folder as a move of the same object, with nothing in a trash and no question (needs a volume that folds case) |
| S252 | while another folder with versions of its own is at the path of the local folder, a conflict question stays in `vapor decisions list` with its number and its mark, also with the daemon stopped and after a restart; an answer to it is refused with the reason, and no file moves in either folder; when the folder is back, the question is the same one, and the answer with the first mark is taken and syncs |
| S239 | `vapor auth login --profile <id> --provider gdrive` for a profile on a disk folder stores a sign-in that waits: `vapor auth status` lists it under `switching`, `vapor.json` stays as it is, and the profile syncs on with its folder; with no id the sign-in is refused; `vapor auth logout --provider` takes it away; with no sign-in, `vapor profiles set --provider gdrive` is refused with the code `sign-in-required` and writes nothing |
| S240 | `vapor profiles set --provider filesystem --cloud <folder>` moves a Google Drive profile to a folder on a disk: the sign-in to Google Drive leaves the store, and the daemon makes the folder and fills it with no question and no deletion; a daemon that runs, whose profile waits for a sign-in with a change in its queue, takes the change of the provider with no restart, sends that change to the new folder, and leaves the folder before as it is |
| S253 | on a case-sensitive APFS volume, which takes the two Unicode forms of a name for one name, a file that the cloud holds under the other form of a folder that a rule hides does not land in that folder, and stays in the cloud; a folder with other capitals is another folder there, and syncs (needs a disk image) |
| S241 | a profile that syncs a folder on a disk signs in to Google Drive while it syncs on, and `vapor folders list`, `vapor auth account`, and `vapor profiles check` answer for that sign-in; `vapor profiles set` then moves it to a new folder in Google Drive, which the daemon makes and fills; it moves back to a disk folder and leaves no sign-in; at a second change to Google Drive, to a folder that holds other files, the daemon asks, and the answer `reattach` merges the two sides; each folder that the profile left keeps every file, and nothing goes to the trash. It needs the sign-in of the test account, so the default run and CI skip it by name |
| S259 | a file that a stopped deletion took out in a cloud folder on a disk goes back to its name, or next to the file that has the name, after `vapor profiles set --cloud` gave the profile another folder: while the daemon runs, and at a later start when the disk was away at the change, with no folder made at its path meanwhile |
| S244 | a local folder that is the top folder of a read-only FAT32 card with no serial number, which nothing tells from another card, holds its profile: nothing syncs, and `vapor status --json` says why; connected writable one time, it syncs both ways, and read-only again it syncs on with no question; another such card at its path asks `root-replaced` and no file leaves the cloud (needs a disk image) |
| S262 | with the rule `!build/`, a folder build syncs by the ignore file in it: a file that it hides stays on this device, at the start and for a live write, and so do a log that a built-in rule hides and a file under a folder whose name has braces, which a rule names; while the ignore file cannot be read the folder waits; when the rule goes, both copies stay as they are, and when it is back an edit made meanwhile goes up |
| S270 | on a disk that ignores capitals, the rule `*.KEY` hides `id.key`, a rule with an accent hides the file in the other Unicode form, and the ignore file can be named `.GitIgnore`; in the three sync modes, synced folders `Build` and `Target` that the built-in rules hide from now on stay on both sides, with no removal and no trash, and `!Build/` brings `Build` back with the edit made in between (needs a volume that folds case) |
| S245 | a confirmed `push-only` profile that holds for a full card with no serial number makes no folder when the card is ejected, asks `root-missing`, and leaves the cloud folder as it is; when the card is back and has room, the mirror asks for its confirmation again before it runs (needs a disk image) |
| S271 | with the cloud folder on an exFAT and on a FAT32 card, and with the local folder on each, all in one daemon: a new, a changed, a renamed, and a removed file, and a folder renamed on either side, reach the other side; a restore puts a removed file back from the trash of either side; the version that a new one from the cloud replaced is in the trash of the card; an edit on both sides keeps both versions; no file is blocked. The `._` files that macOS writes on a card are not compared (needs a disk image) |
| S257 | a `pull-only` mirror whose local folder is on btrfs removes no folder while a subvolume is somewhere inside it, though no list of mounts names it: the folder that the cloud removed stays with the subvolume and its file, its removal waits with the reason in the queue, no attempt spent, and one line in the daemon log, and when the subvolume is gone the folder is removed (needs btrfs) |
| S258 | the folder under a disk that was mounted before the daemon started is watched when the disk leaves: an edit made in the cloud meanwhile comes down, and after that a new file, an edit two folders down, and a removal on this device reach the cloud, with no `vapor reconcile`, and nothing of the disk is sent (needs a disk) |
| S247 | a removal that cannot delete the sync state stays open, and `vapor profiles list --json` shows it with the name of the profile; each later `vapor profiles remove` names both folders as the first one did, in the JSON, which has the name too, and in the text, and ends the removal once nothing is in its way; no file on either side is touched |
| S263 | in `push-only`, a local folder that is empty at the first contact ends a confirmation that the user gave before: a yes that does not name the question is not enough for it, so the daemon asks one more time and says that nothing is in the folder and that all files of the cloud folder are deleted, which keeps its files, also after a restart; a yes to that question runs the mirror |
| S264 | in `pull-only`, a cloud folder that is empty at the first contact, but for a file that the system writes, ends the confirmation the same way, and the device keeps its files until the user says yes to the question about the empty folder |
| S269 | a yes to a `push-only` mirror that comes before the first start is for the folder that is there then: another folder with files at the path asks one more time, says so, and removes nothing in the cloud, also after a restart; a folder that is away at the start and comes back runs the mirror with no question; a `pull-only` mirror of a cloud folder whose one file a rule of this device hides asks, and the device keeps its files; a yes for the folder that the profile has now counts only while a file in it syncs, or when the question said that it is empty; a yes by the number of a text that is gone does nothing |
| S314 | a `pull-only` profile on an empty cloud folder, set up before the daemon starts, and a `push-only` one on an empty local folder, set up while it runs, ask one time each: the question that the setup gives says that nothing is in the folder, one yes to it is enough, also when the daemon took the folder before the yes, the mirror makes the other side a copy, and nothing asks again, also after a restart; a `push-only` profile on an empty folder that an edit of `vapor.json` adds asks one time too, with the same words; when another empty folder is at the path at the first start, the daemon asks and removes nothing |
| S329 | this build starts on the state that each published version left in the middle of its work (`core/daemon/tests/published/`), sets no database aside, makes no conflict copy and no deletion of its own, sends no file again that was synced, ends the work that waited, carries over a removal that the user made while no daemon ran, asks the same questions under the same numbers, but for the one about a file with a backslash in its name, whose place the question of its folder takes, and which an answered `skip` keeps away, does what an answer says, gives a file back from the trash, and ends the removal of a profile that was not over; macOS only, because the published versions are |
| S242 | an ignore file that loses its permissions while the daemon runs holds its folder: the file that it hides and a new file of the folder stay on this device, another folder syncs, status, `vapor blocked`, and `vapor ignored` name the ignore file, a restart changes nothing, and when the file can be read again the folder syncs by its rules |
| S243 | a `pull-only` mirror removes nothing in a folder whose ignore file it cannot read: a file on this device alone stays, also when the cloud removes the folder above and the file next to the folder leaves this device, and when the ignore file can be read again the mirror removes the file that no rule hides and keeps the one that a rule hides |
| S246 | with Google Drive, a file that the cloud moves out of a folder whose ignore file this device cannot read comes down at its new place as a new file with the content of the cloud: the edit that the rules hide stays at the old place on this device and never reaches the cloud, also when the file can be read again |
| S248 | while a `vapor.json` does not parse, or `autoLaunch` has a value of the wrong type, `vapor service status` still answers, counts `autoLaunch` as true, and says in its note why. The daemon goes on, and `vapor status` follows its pause. After the repair the note is gone. |
| S275 | two devices with a daemon each on one network share, over SMB and over NFS, with no vapor reconcile. Each of the two does all of this, and it reaches the other one within two rounds of looks and a minute: a new file, a save, a save that keeps the old file under another name, a file with another name, a folder with another name in which a file is saved right after, a removed file, and a removed folder. So does a write into a file by a program on the server, in a folder in which nothing else changes. So do two saves of a program on the other device that keeps the file open to write, one of them with the same size. An edit of one file on both devices, before either hears of the other, keeps both versions on both, and nothing of it asks a question. Each device has a mount of its own |
| S276 | with the cloud folder on a network share, over SMB and over NFS: a new, a changed, a moved, and a removed file, and a renamed folder, reach the server, and a restore puts the removed one back from the trash there; of a name that this device and another one take at the same moment both files stay, for each of 40 names; a save of another device that keeps the old file as a backup, in the middle of the upload of a save of this device, stays, 3 times; an upload to a name that another device is putting a file at waits with that reason, spends no try, and keeps both files in the end; that wait is no error in the status; over SMB an upload over a file that a program on another device has locked waits with that reason, spends no try, and lands after the close; the claim that a stopped daemon left goes to the upload that comes next, with no conflict copy, and so does one of another device that is a day old by the server; without an upload it goes at the first look after a start; a file that is made while the share is away lands when it is back; and the look that decides what an upload replaces sees at once an edit, a new file over the old one, and a new file after a backup of the old one, and the one that decides what is gone sees a file at a name that was free, also in a folder that took the place of another one, 12 times each |
| S298 | two devices with a daemon each keep their cloud folder on one network share, over SMB and over NFS, with 100 files in it. The folder is listed again and again while the daemons check their roots three times, because a Mac then forgets a name in it on SMB. Then each device edits files. Each edit reaches the other device, no daemon takes the cloud folder for lost, and both keep their sync index (needs a share, in a guest or on a GitHub runner) |
| S283 | with the local folder on a network share, over SMB and over NFS, and the trash on: a file that the cloud removed goes to the trash of the share, and `vapor trash restore` brings it back to its name and to the cloud; a new version from the cloud lands and leaves no conflict copy; a file and a folder that get another name in the cloud get it on the share; an answer to a conflict puts the chosen version under the name on both sides; and a file that another device saves on the share under the name of a file that comes down at the same moment stays, 10 times, and so does the one that came down; and a file that another device saves under the name of a removed one, while this device remembers that the name is free, stays when `vapor trash restore` puts the removed one back, which gets a name beside it (needs a share, in a guest or on a GitHub runner) |
| S306 | when `vapord.log` is full, the daemon goes on in a new one with the lines of all its parts: after that, `vapor logs` shows a changed setting and the event of a new cloud file |
| S364 | a pause holds at the next start of the daemon, after a stop and after a kill: a file saved meanwhile stays here until resume; after a resume the next start syncs |
| R01 | install registers the daemon and its supervisor with real launchd; then, with the supervisor set aside, start → status → crash-loop supervision through backoff and pause → acknowledge → stop → uninstall; then the supervisor of a new install restarting a killed daemon on its own (`--full`, disposable runners only) |

## Extending the harness

Scenarios are Rust functions in `tools/e2e/src/scenarios/<group>.rs`,
registered in that file's `scenarios()` list with a stable id, a
kebab-case name, a one-line `proves`, the `needs`, and an `expect`
(`Pass`, or `KnownGap("what is missing, in words")`). The context
(`Ctx`) provides homes, daemon control (start, stop, kill, signals),
the CLI bound to a home, read-only DB access, marks and converge or
settle waits, and the epilogue knobs (`allow_warning`, `allow_error`,
`tolerate_failed_intents`, `skip_oracle`, `oracle_ignore`).

A Google Drive scenario goes into `scenarios/drive.rs` and declares
`gdrive-provider`. It gets its profile and its other device from
`ctx.drive_home`, signs in with `ctx.drive_sign_in`, waits on the
daemon of this machine first, and asks the cloud (`CloudSide`) only
for what it asserts. It notes how long each wait took (`measured:` in
the report), so a budget stays a figure and not a guess.

Discipline rules:

- **Observe through product surfaces.** CLI exit codes and `--json`
  output, the daemon log, the trees, and read-only state-DB queries.
  Never add a test-only hook to the daemon for the harness's benefit.
  A scenario may prepare a state database while no daemon runs, as
  the one for a database of another build does; what it asserts, it
  reads.
- **Bounded waits, never bare sleeps.** Every wait has a deadline on
  the clock and a named condition. To prove something stays true, use
  `hold_for`, which polls the condition for the window.
- **Wait for the intents, then for the drain.** Take a `mark` before
  the change and `converge_from(mark, n)` after it, or `settle` when
  the number of intents is not predictable (renames, directories,
  reconciles). A queue that is empty because the debounce window has
  not elapsed proves nothing.
- **One scenario, one behavior.** If the name needs "and", split it.
- **Own the setup.** Every scenario provisions its own files; nothing
  chains on another scenario's leftovers.
- **Name the gap.** A scenario that documents behavior the product
  does not have yet is a `KnownGap` with a plain-words reason and a
  task in `docs/tasks/core.md`, never a skipped or weakened assertion.
- **Agent-friendly failures.** The failure message says what was
  expected; the epilogue and diagnostics do the rest.
- **Budget.** The default suite runs in about the time of its slowest
  scenario, a little over a minute;
  each known-gap scenario costs its timeout until the product catches
  up, and a scenario that waits out a product timer sets the floor for
  the whole run, so keep such waits to what the proof needs. Long or
  load-shaped runs belong to the soak tier, not here.

## What Tier E2E deliberately does not cover (today)

- **Load and duration.** Hours of churn, fault injection at random
  points, and the model-checked no-loss oracle belong to the soak
  driver (`tools/soak`, `docs/development/soak-testing.md`).
- **A rate limit of Google Drive**, and the `filesystem` scenarios on
  Google Drive ("Google Drive mode" above).
- **macOS app UI.** Tier E2E never starts the app. Tier VM
  (`vm-verification.md`) tests the installed app in a virtual machine,
  and the project owner judges the look.
- **The Windows daemon.** Its scenarios skip until the native
  platform traits ship; the harness itself builds and runs `S01` there
  on every PR that changes code. Linux runs the daemon scenarios; what it skips is the
  launchd round-trip and the scenarios with an image that only
  `hdiutil` makes; a systemd round-trip of its own is still to be
  written.

## Relationship to the other tiers

| Tier | Entry point | Gate | Proves |
|---|---|---|---|
| Tier 1 | `./scripts/test.sh` | every PR | module + composed correctness, in-process |
| Tier E2E | `./scripts/e2e.sh` | every PR (all three OS jobs; `--full` on macOS) + locally the scenarios of a runtime-affecting change, by name | the shipped binaries work black-box, end to end |
| Tier 2 | `./scripts/perf.sh` | release pipeline + on demand | the property tests at 4 000 cases each, one soak cell with the SLO checks asserted on its report, and what a user waits for, each figure against a measured budget |
| Tier S | `./scripts/soak.sh` | release pipeline + on demand | six cells of 45 minutes, five of churn with faults and the rounds of a person, and many short ones with other seeds; nothing lost, both trees converged (`soak-testing.md`) |

Tier E2E complements Tier 1; it never replaces the Tier 1 tests that
`AGENTS.md §9.2` requires.
