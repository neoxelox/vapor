# LaunchAgent Policy and Crash-Loop Interaction (macOS)

This document defines the concrete `launchd` plist policy for the `vapord`
per-user LaunchAgent, the expected interaction between the LaunchAgent and
the Rust-backed crash-loop protection in `core/lifecycle`, and the
validation scenarios.

Cross-platform lifecycle logic (including `CrashLoopGuard`) lives in
`core/lifecycle`; this document covers only the macOS-native integration
surface produced by `core/platform/service::macos`.

## Policy

### Label and identity

- `Label`: `sh.arn.vapor.daemon` (fixed; reverse-DNS scoped under
  `sh.arn.vapor.*` per `AGENTS.md §2.2`).
- `ProgramArguments`: absolute path to the bundled sibling daemon resolved
  at install-time via `Vapor.app/Contents/MacOS/vapord` (never a global
  install path; see `AGENTS.md §7`).
- `AssociatedBundleIdentifiers`: `sh.arn.vapor`, in both job files. It
  names the app that the job belongs to, so Login Items & Extensions
  can list the two jobs under Vapor and not as items of an unknown
  developer. macOS honours it when the app and the job's program carry
  a signature of one team. An unsigned build carries the key and shows
  no difference. A job file of an older version gets the key at the
  next install, which the app runs at each of its starts but the one
  after an update; a daemon that runs is restarted one time for it.

### Execution policy

- `RunAtLoad = true`: the LaunchAgent starts the daemon on user login and
  when an install loads the job (`launchctl bootstrap`).
- `KeepAlive = false`: `launchd` does NOT auto-restart the daemon on exit.
  Restart decisions are owned by (a) the app's lifecycle coordinator
  (reopen + deliberate restart) and (b) the Rust-backed crash-loop guard
  in `core/lifecycle`. This avoids collision between `launchd`'s default
  ~10s restart cadence and the guard's exponential backoff.
- No `SuccessfulExit` conditional: `KeepAlive = false` is unconditional.

### I/O redirection and environment

- `StandardOutPath` and `StandardErrorPath`: redirected to
  `<vapor_dir>/logs/vapord.stdout.log` and
  `<vapor_dir>/logs/vapord.stderr.log` respectively, created with `0o600`
  if absent.
- `EnvironmentVariables`: pass-through of `VAPOR_DIR`, plus `VAPOR_ENV`
  and `VAPOR_THROTTLE_INPUTS` when the installing shell has them set
  (the latter is how the e2e harness keeps a launchd-managed daemon on
  neutral throttle inputs; an ordinary install never carries it). All
  other runtime behavior is code-defined or read from `vapor.json`
  (the daemon loads it at startup and reloads it live). No environment
  variable overrides a `vapor.json` key.
- The plist has a single writer: the Rust `NativeServiceInstaller` in
  `core/platform`, driven through `core/lifecycle` by `vapor service
  install`. Every surface goes through it: the macOS app shells out
  to the bundled `vapor` CLI instead of writing the plist itself, so
  the definition cannot diverge between surfaces.
- Uninstall semantics: removing the agent (`vapor service uninstall`,
  `vapor config set autoLaunch false`, the app's autolaunch-off toggle)
  boots the job out of launchd, and launchd terminates the running
  daemon as part of bootout. So off stops sync now, and no option keeps
  that daemon up. A daemon that a person started with `vapor run` is no
  job, and it keeps running.
- Install is idempotent: when the plist on disk is the one the
  installer would write and the job is loaded, install changes
  nothing, so a running daemon is not restarted by a second install.
- Start never kills: `launchctl kickstart` runs without `-k`, so a
  start request for a daemon that already runs leaves it running.
- A daemon of another build is replaced: an update puts a new `vapord`
  where the old one runs, and neither rule above would restart it.
  After `vapor service install` or `bootstrap`, the CLI asks the
  running daemon for its build (`vapord/<version>` in the status) and
  restarts it when the build is not the CLI's own, or when the daemon
  speaks another IPC version. A daemon of the same build is left alone.
- Stop waits: after the stop signal the installer waits up to 10
  seconds for the daemon to exit, so its shutdown flush completes
  before the caller goes on. The intent to stop is written to
  `lifecycle.json` (`stopRequestedAtMs`) before the signal. A daemon
  that takes longer to exit (a worker inside a network call) is "on
  its way out" for 180 seconds: a supervision tick in that time does
  not count a crash and does not restart it.
- `ProcessType`: `Background` so the daemon participates in background
  resource-management policy. This has a price that was measured on an
  idle Apple silicon Mac with `taskpolicy -b`, which applies the same
  policy: a SHA-256 over 768 MiB took 6.5 to 7.0 s against 2.4 to
  2.5 s, about 2.7 times slower, and a file copy took 0.55 s against
  0.30 s. The policy also keeps the daemon off the performance cores
  and lowers its I/O priority, which is the point for a background
  sync. Whether `Standard` serves users better is an open decision
  (`docs/specs/2026-11-14-full-review.md`).

### Limits and scheduling

- `Nice`: unset (default 0). CPU de-prioritization is handled in-process by
  the throttle controller and user resource ceilings; setting Nice
  externally would double-dip.
- No `StartInterval`/`StartCalendarInterval`: the daemon is a long-lived
  service, not a scheduled task.
- No `WatchPaths`: watch paths are owned by the in-process `FsWatcher`, not
  `launchd`.

## Crash-loop interaction

The Rust-backed `CrashLoopGuard` in `core/lifecycle` owns crash-loop
protection. `launchd` is intentionally passive (`KeepAlive = false`):

1. On a stop that a person asked for (Quit in the menubar, `vapor
   service stop`), `launchd` and the supervisor do nothing, and the
   daemon stays stopped until the next user trigger (app launch, login,
   Turn On Sync in the menubar, Restart on the page Help).
   With auto-launch off there is no job and nothing starts sync:
   `vapor service restart` answers `not-installed`, Turn On Sync turns
   the setting on again, and the app disables Restart with a hint that
   start at login is what runs sync in the background.
2. On any other exit (panic, SIGSEGV, SIGKILL from external signal, OOM,
   an error that ends the daemon), the lifecycle owner registers the
   crash with the shared
   `CrashLoopGuard` and applies exponential backoff before attempting
   restart. The canonical schedule (locked in by
   `core/lifecycle/tests/crash_loop_parity.rs` and mirrored by the Swift
   tests) with the default policy: `delayStartsAfterFailures = 1`,
   `baseDelay = 2s`, `maxDelay = 120s`,
   `maxConsecutiveFailuresBeforePause = 5`: is:
   `crash 1 → restart immediately, crash 2 → 2s, crash 3 → 4s,
   crash 4 → 8s, paused on the 5th crash`. The longer theoretical
   sequence (`16s, 32s, …, 120s`) is only reachable if a deployment
   raises `maxConsecutiveFailuresBeforePause`; the default never reaches
   it. Crashes age out of the sliding `failureWindow = 600s`, so a run
   that stays healthy for the window length resets the schedule. The
   delays are shorter than the 30-second supervision tick, so what a
   user sees is a restart on the next tick or the one after it; the
   schedule decides which tick, not the second.
   Detection belongs to the supervisor job (next section): every 30
   seconds it runs `vapor service check`, one supervision tick that
   detects an unexpected daemon exit, registers the crash, and restarts
   or defers per the schedule above. Between two ticks it asks the
   daemon's socket twice a second, so it runs the tick within a second
   of an exit and at the end of a backoff, not up to 30 seconds later.
   It is the one caller of that check, so one exit is counted once. The macOS app restarts nothing:
   its `DaemonHealthMonitor` runs `vapor service status` at the start
   of the app, after each action of the user, and 30 seconds after its last read
   (`VaporConstants.Daemon.healthTickIntervalSeconds`). That command
   reports the `health` a check would find and changes nothing, and
   the app shows it. Expected stops are never
   counted, and the `awaitingRestart` marker prevents the same exit
   from being counted twice. A start that the guard holds is not
   lost: after a `vapor service restart`, a `vapor service start`, or
   the start of the app with auto-launch on, the daemon is meant to
   run. The command answers `relaunch-deferred`, and the supervisor
   starts the daemon at its next check after the backoff, within 30
   seconds. In the pause the command answers
   `crash-loop-paused`, and the supervisor starts the daemon after the
   acknowledgement. Crash-loop bookkeeping
   (`consecutiveCrashes`, `lastCrashAtMs`, `pausedIndefinitely`,
   `awaitingRestart`) persists durably in
   `<vapor_dir>/state/lifecycle.json` (owned by `core/lifecycle`), so
   backoff and pause survive process restarts and are shared across
   surfaces. A command reads the file when it starts, and the
   supervisor before each tick. A restart writes that the daemon is
   meant to run and when it asked for the stop, and it reads the file
   again once the old daemon is gone: a `vapor service stop` that came
   in between wins. Until then the supervisor starts nothing. It does
   the start itself when the restart did not, 40 seconds after the stop.
3. After 5 consecutive crashes within the `failureWindow` (default 10
   minutes), the guard enters a durable `CrashLoopPaused` state, stops
   attempting auto-restart (`vapor service status` reports
   `crash-loop-paused`), and the app says "Vapor stopped. It ended by
   itself several times." The user must explicitly acknowledge (via `vapor
   service acknowledge`, which Start Again in the app invokes)
   before restarts resume.
4. `launchd` is NEVER expected to be the source of a daemon restart. If
   a contributor finds code or scripts that set `KeepAlive = true` on the
   daemon's job, that is a policy violation and must be reverted.

## The supervisor

Every install registers a second LaunchAgent next to the daemon's,
`sh.arn.vapor.supervisor`: `vapor service install`, `vapor service
bootstrap` (what the app runs at its start), and `vapor init` all do
it. It starts `vapor service check --loop`, which becomes the program
`vapors` (below): one supervision tick every 30 seconds (`--interval` to change
it), and one as soon as the daemon stops answering its socket,
printing an outcome only when it changes. A crashed daemon so comes
back within about a second, with the app open, with the app closed,
and on a device that never opens the app.

The daemon runs when launchd names a process for its job
(`launchctl list sh.arn.vapor.daemon`). So a `vapord` that a person
started in a terminal and left does not count, although launchd is its
parent too. Over SSH that command does not know the job. There
`vapor service status` looks for a process of launchd with the path of
the daemon, and takes one that was started by hand for the job. The
supervisor always runs in the login session.

A daemon started by hand, or `vapor run`, can also serve the runtime
directory of the job. It has the lock, so a daemon of the job would end at
once. The supervisor asks the socket: while the job has no process and a
daemon answers, it starts nothing and counts no crash. When that one goes,
it starts the job if the job is meant to run, and counts that end as one
crash. `vapor service status` says "stopped" meanwhile, because it is about
the job. A daemon that has the lock and does not answer yet is not seen: when
its start takes longer than about 25 seconds, the supervisor can pause, and
`vapor service acknowledge` ends that.

A daemon that answered and then gives no answer on its socket for 30
seconds hangs. The supervisor ends that process (`SIGKILL`), which the
next tick counts as a crash and restarts under the same budget. A
daemon that has not answered since it started gets 5 minutes: a start
can be slow (a large state database to check, a volume that wakes up),
and a slow start is not a hang. When the daemon that takes its place
does not answer either, the supervisor leaves it alone until it does:
a daemon whose socket cannot open still syncs. With `autoLaunch` off it
ends no silent daemon, because no new one would follow.
`vapor service stop` and `restart` have the same last step: a
daemon that does not exit 10 seconds after `SIGTERM` is ended, so no
second daemon ever starts beside a first one that still holds the
runtime directory.

This job is the one job launchd keeps alive (`KeepAlive = true`): it is
the supervisor, not the daemon, so the crash-loop guard still owns
every daemon restart and its budget. Its output lands in
`<vapor_dir>/logs/vapor-supervisor.log`. `vapor service status` reports
`supervisorInstalled`, and `vapor service uninstall` removes both jobs.
The daemon job also carries `VAPOR_SECRETS_COMMAND` when the install
had it (`docs/operations/provider-auth-operations.md`), and
`vapor service status` names that store as `secretStore`.
The same command reads the state of the job from launchd and from the
process table, not from the daemon, and says in words when the process
runs and gives no answer (`answers: false` with `--json`).
A daemon that the user stopped (`vapor service stop`, Quit Vapor) reads
as stopped on purpose, and the supervisor leaves it stopped.

The supervisor is also what carries an update through. An installer
replaces the binaries and starts nothing. At its next tick the
supervisor sees that its own binary was replaced and ends itself;
launchd starts the new one, which stops a daemon of the old build and
starts the new daemon. So the CLI, the daemon, and the supervisor run
the same version within about a minute of an install, with no step by
the user. Tier VM `V143` installs a build over an older one and rolls
back, with the app open, and checks after each install that the two job
files, the two jobs, and the login item are one set
(`docs/development/vm-verification.md`, "An update and its rollback").

The app that runs starts itself again after an install. It restarts
nothing else:

- macOS tells the app when a file of its bundle changes (one FSEvents
  stream on the path of the bundle, no timer). The app then compares
  the code hash of the bundle with the one it read at its start.
- Another hash with a valid seal is another build that is complete: the
  seal names every file, so a bundle that the Installer still writes
  does not pass. The app also asks for the identifier `sh.arn.vapor`.
  This is no trust check. Whoever can write the bundle already runs at
  the next login.
- The app waits while a window or its menu is open, a sign-in waits for
  the browser, "Uninstall Vapor…" asks or runs, or the start of the
  daemon waits for the repair of `vapor.json`, which the new app would
  not do. A window counts from the click that asks for it. An action that was clicked ends first,
  also a restore that goes on after its window closed.
- Quit Vapor wins over an update that waits. In the tenths of a second
  in which the new app already starts, Quit Vapor does nothing: it would
  stop the daemon and leave the new app.
- It opens the bundle as a new instance with the argument
  `--after-update <process id>`, and ends when macOS has started it.
  The new app waits for that process to end, up to 10 seconds, before
  it reads or shows anything. When the start fails, the old app goes on
  and tries again at the next change of the bundle.
- It is not Quit, so no daemon stops. The new app also runs no `vapor
  service bootstrap`, which every other start of the app does: the
  supervisor brings the new daemon, and a daemon that the user stopped
  stays stopped. The price: the two job files get the definition of
  the new build at the next ordinary start of the app, at login or
  after Quit. Until then the new daemon and the new supervisor run
  under the old definition, so a build that changes a job definition
  must still work under the one before.

With no profile yet, the app starts the daemon when a terminal adds the
first one, as after every other start.

A bundle that is moved away, removed, or replaced by the same build
starts nothing.

The `--full` e2e run installs both jobs, kills the daemon, and asserts
the supervisor alone brings it back.

### Its program is `vapors`

A list of processes shows `Vapor` (the app), `vapord` (the daemon), and
`vapors` (the supervisor). `vapors` is in `Contents/Helpers`, next to the
CLI.

The job file does not name it. `ProgramArguments` of the supervisor stays
`Contents/Helpers/vapor service check --loop`, for good (coordinator,
2026-12-29), and the CLI becomes `vapors` in the same process. The reason
is the update. A job file is on the disk of a user, and the app that it
points into changes under it, in both directions:

- A newer app comes over an older one: the job file of the older version
  is right as it is.
- An older app comes back: it has no `vapors`, and the job starts its CLI,
  which does the work itself as before.
- An install stops in the middle: with no `vapors` next to it, or one of
  another build, the CLI does the work itself, and ends when the right
  program comes. The supervisor watches both files.
- `vapors` does not start, for a damaged signature or a missing part: macOS
  would end it after the CLI became it, again and again. So
  the CLI first asks it for its version, and does the work itself when it
  gets no answer. The supervisor log says so.

launchd starts the job again some seconds after each such end (`KeepAlive`),
so at most one supervisor runs at each moment.

`vapors` takes only the arguments that the CLI gives it. Started by hand
with others it prints one line, ends with status 2, and touches nothing.

### One change of the jobs at a time

An app that starts registers the jobs, and so does a command in a terminal.
Each of them writes the file of the job, unloads the job, and loads it again,
and launchd refuses a second load with "Bootstrap failed: 5". So a command that
registers or removes a job holds
`<vapor_dir>/state/service.lock` from its first look at the jobs to its last
change. The second one waits, up to 10 seconds, and then finds the work
done. It asks only then which build of the daemon runs, so it restarts no
daemon that the first one just started. After 10 seconds it ends and says
why, because the app gives a command 30 seconds in all.

Each start of the daemon takes the same turn: `vapor service start`,
`restart`, and `check`, and the supervisor, at its own start and at each tick.
A start loads a job that launchd does not have, and an install would take it
for the old one that it waits for. The supervisor waits for a command for 60
seconds. After that it goes on: such a command hangs, and the daemon needs its
supervisor. A daemon that a command started has the time of a start to answer.

## Start at login and the key

The key `autoLaunch` and the two jobs agree, whatever changes them:

- `vapor config set autoLaunch false`, `vapor service uninstall`, and
  the switch of the app remove the daemon job and the supervisor job,
  and stop the daemon. `vapor init --auto-launch off` does the same
  when a job is registered.
- `vapor config set autoLaunch true`, `vapor service install`, and the
  switch register both jobs and start the daemon.
- The CLI writes the key once the jobs are as it says. A step that
  fails before that leaves the key as it was. `true` then removes the
  jobs that it registered. `false` first writes the key with the value
  in effect (`true` when the file does not say), so a `vapor.json` that
  cannot be written stops it before it removes a job. When only the
  daemon job cannot be removed, it registers the supervisor job again.
- One state can stay: the jobs are removed and the key is still `true`,
  when the stop of the daemon or the last write of `false` fails, or
  the command is killed before that write. The command registers
  nothing, because a registration starts the
  daemon. The same command again ends the state, and so does the next
  start of the app, which registers the jobs because the key is on.
- `vapor service bootstrap`, which the app runs at its start, registers
  the jobs when the key is on and removes nothing when it is off. On an
  install whose `vapor.json` names no profile it registers nothing and
  answers `not-set-up`: a first start of the app makes no job, and
  `vapor init` registers them with the first profile. An empty file is
  not such an install: the daemon starts and says what is wrong with
  it. With a file that does not parse, or an `autoLaunch` of the wrong
  type, it registers nothing and gives the reason: the user can have
  switched the key off before. A
  hand edit of `vapor.json` changes no job; `vapor service status` and
  the `auto-launch` row of `vapor doctor` say when the key and the jobs
  disagree.
- `vapor service status` answers also with a file that does not parse
  or a key of the wrong type, because it only reports and the Mac app
  follows the daemon by it. The key then counts as `true`,
  `autoLaunchAgrees` is `null`, and `note` says why the key cannot be
  read. The app then keeps the setting that it read last, and the
  `auto-launch` row of `vapor doctor` says that the key cannot be read.
  `vapor service install` writes the key itself, so it refuses only a
  file that does not parse.
- With the key off and the jobs still there, the supervisor restarts no
  daemon that crashed, also not after the acknowledgement of a pause.
  It counts no crash then, and `vapor service status` gives the health
  `stopped-expected`. With the key on again, the next check does the
  start that the key held: it counts an exit that it did not count
  yet, and the backoff says when the start comes. After an
  acknowledged pause the start comes at once. Starts that somebody
  asked for go on with the key off: the end of a `vapor service
  restart` or `start` whose old daemon exits late, and the replacement
  of a running daemon of another build after an update. A key that is
  missing or cannot be read is not off. `vapor service acknowledge`,
  and a start that the backoff holds, say on stderr when the key is
  why no start follows.
- The login item of the app is an `SMAppService` item, and only the app
  can remove it. After `false` from a terminal, the app opens one more
  time at the next login, removes its login item, and starts no daemon.
  After `true`, the app registers its login item again at its next
  start.
- A user can switch Vapor off under Background App Activity, on the
  page Login Items of System Settings. macOS then does not open the app
  at login, and it ends an app that is in the menu bar only; one with a
  window open goes on. Both jobs and the setting stay as they are, so
  sync goes on. The app shows the hint with the way back at a read of
  the daemon or at its next start, and the hint goes once Vapor is on
  again. Tier VM `V151` sees what happens at the switch on macOS 27. No
  scenario logs in with Vapor switched off.

Every install of the account uses the same two labels, so a command
first checks whose job it is. The definition names its runtime
directory in `VAPOR_DIR`; one with no `VAPOR_DIR` serves `~/.vapor`.

- A job of another install is never changed. `install`, `uninstall`,
  and `config set autoLaunch true` refuse, and name the command that
  removes it there (`VAPOR_DIR=<dir> vapor service uninstall`). `config
  set autoLaunch false` writes the key and says that the job stays.
- With a `HOME` that is not the home of the account, the CLI does not
  reach launchd: launchd would never read a plist written there.
  `false` writes the key and says so; `true`, `install`, and
  `uninstall` refuse.
- A job that launchd holds with no plist on disk can belong to any
  install. `true`, `install`, and `uninstall` refuse it, and `false`
  writes the key and leaves it. Each names the command that removes it
  by hand (`launchctl bootout gui/<uid>/<label>`).

Scenarios `V31` and `V32` of Tier VM check these rules against the
launchd of a guest.

## Validation

The exponential relaunch delay is implemented in `core/lifecycle`. The
scenarios below are the acceptance checks for the policy; the plist
audit and the crash-loop sequence run automatically in the `--full`
phase of `./scripts/e2e.sh`, the rest are checked by hand on a release
candidate:

- **Plist audit**: assert the installed plist at
  `~/Library/LaunchAgents/sh.arn.vapor.daemon.plist` contains exactly
  `Label`, `AssociatedBundleIdentifiers` (`sh.arn.vapor`),
  `ProgramArguments`, `RunAtLoad=true`, `KeepAlive=false`,
  `StandardOutPath`, `StandardErrorPath`, `EnvironmentVariables`,
  `ProcessType=Background`, and no other keys; the supervisor's plist
  is the same shape with `KeepAlive=true`.
- **SIGKILL scenario**: with no app running, start the daemon, `kill
  -9` its pid, and assert the supervisor restarts it within one or two
  ticks. The restart comes from the supervisor, never from `launchd`:
  with the supervisor job taken off launchd by hand, the daemon stays
  down.
- **Crash-loop pause scenario**: force 5 crashes within 10 minutes, assert
  the coordinator reaches `CrashLoopPaused` and stops restart attempts, and
  that the menubar surfaces the paused state with the documented reason.
- **Clean shutdown scenario**: menubar-quit the app, assert both app and
  daemon exit cleanly, assert neither `launchd` nor the supervisor
  relaunches the daemon until the next login or explicit app launch.

The service lifecycle path (install of both jobs → start → status →
crash-loop supervision through backoff and pause → acknowledge → stop →
uninstall) is exercised against real `launchd` in CI by the `--full`
phase of `./scripts/e2e.sh` (`test.yml`'s macOS job runs the e2e step
with `--full`). The steps that walk the guard run `service check` by
hand, so the scenario sets the supervisor aside for them and installs
it again for the restart check. That phase installs real LaunchAgents,
so it is opt-in and runs only on disposable CI runners.
