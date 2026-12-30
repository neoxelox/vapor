# Platform abstractions

Authoritative reference for every trait in `core/platform` and its per-OS
native implementations. This document is what a contributor adding a new
platform reads to understand exactly what they must implement.

Governing plan: `docs/plans/core.md`
Tasks: `docs/tasks/core.md` (the traits, and the macOS, Windows, and
Linux implementations).

Status: every trait below ships with a Rust trait definition, an
in-memory fake usable on every OS, and native macOS and Linux
implementations the runtime consumes end to end (fs watch, service
install, secret store, metrics sampling, idle detection, filesystem
capabilities, process supervision, trash, the mounts of the host). The
Linux ones are verified
in a container by the same Tier 1 tests and the e2e harness; Linux
becomes a shipping surface when its app and release lane land. Windows
implementations are stubs that compile and return `Unsupported` or
neutral defaults until that surface ships. The per-trait tables name
what each native implementation reads.

## Design rules

1. **One trait per platform-sensitive capability.** The engine code
   (`core/daemon`, `core/providers`, `core/shared`) consumes traits, never
   platform APIs directly.
2. **Native-optimal implementations.** A portable library is fine as a
   starting point, but when benchmarks show it leaving performance on the
   table we write a direct native implementation behind the same trait.
3. **In-memory fake per trait.** Every trait has a test fake so unit tests
   run on any host.
4. **Selection via `#[cfg(target_os = "...")]`.** `core/platform` does not
   use runtime dispatch; the right implementation is selected at compile
   time.
5. **No behavior drift.** Parity tests verify that every platform
   implementation obeys the same contract. Performance numbers may differ
   per OS; semantics must not.

## Trait catalog

### `FsWatcher`

Recursively watch a canonical root; emit normalized events
(`Created`/`Modified`/`Removed`/`Renamed`, and `Attributes` when only
a time, the permissions, or a tag changed) on a Send channel. Rename
directionality is resolved in the per-OS mapping: a rename-away maps to
`Removed` at the old path, a rename-in to `Created` at the new path, and
paired rename events are split into that pair; `Renamed` survives only
for ambiguous OS reports (consumers re-stat to disambiguate). Backend
errors reach an optional error handler instead of being dropped.

Both watch consumers go through this one trait: the daemon's local
watch (`core/daemon::fs_events` bridges the event channel through path
normalization, ignore filtering, and the recorder on a dedicated
thread) and the filesystem provider's changes feed, so there is exactly
one OS-event→kind mapping to test and fix per OS.

A watcher that is dropped ends its watch. In a process that ends it keeps
the watch (`keep_watches`), because macOS can be late with its answer to
that end, and the watch goes with the process anyway.

macOS and Linux share one `notify`-backed watcher
(`fs_watch/notify_backend.rs`): FSEvents on macOS, inotify on Linux.
When the kernel drops events (an inotify queue overflow, an FSEvents
"must rescan" flag) the watcher emits an `Other` event on the watch
root and the runtime answers with a whole-scope reconcile, so a burst
too large for the queue is picked up by the walk instead of being
lost. One limit stays on macOS: while other programs write very many
files, FSEvents can lose the events of single files for every program
that listens, with no flag. Such a change syncs when the file is touched
again, or with the next whole-scope scan, 24 hours later at most.
`vapor reconcile`, or Sync Now in the app, reads the whole folder at
once. A Linux host whose `fs.inotify.max_user_watches` is too small
for the tree fails to start the watcher with a message naming that
sysctl. inotify refuses a watch on a folder that the user may not read.
The watcher leaves that folder out, watches the rest of the tree, and
logs one INFO line with the count. The scans tell the user about the
folder. When a change of its permissions makes it readable, the
watcher adds its watch.

Another program can remove folders while the watcher starts on Linux, as
git does all the time. `notify` ends its walk at such a folder, and when
the folder goes right after it got its watch, the error names none. The
watcher then goes on one level down with the folders that are left, so
each of them has its watch, and it reports the root as `Other`, which
brings a whole-scope reconcile. The start still fails for a root that the
user may not read, a host with no watches left, and any other error of the
system. When the root itself goes during the start, the profile waits for
it, as for any root that is missing.

A disk that leaves a folder inside the root is reported as `Created` at
that folder, on both systems, and what happens in the folder after that
is reported too. FSEvents does both by itself. inotify does neither: it
gives no event in the parent, and it watches the folder that is at a
path when the watch is added, so a disk that was there before the
watcher holds the watches of its folder. On Linux the watcher waits for
a change of the mounts of the host (`poll` on `/proc/self/mountinfo`),
on a thread that sleeps until the kernel wakes it and ends with the
watcher. A change costs one read of that list. Only a mount inside the
root that is gone from it counts: the folder gets its watches again,
and then the event. The runtime looks at the disks at the pace of the
root checks as well, so a change that the watcher misses is found
later.

Nothing on such a disk syncs, so on Linux its folders get no watch: a
disk with many folders would use up the watches of the user, and then
the watcher does not start. `notify` takes no folder out of a recursive
watch. So the watcher gives each folder on the way to a disk a watch of
its own only, and every folder next to that way a recursive one. It adds
the watch of a folder that is made on the way itself, on the thread that
also brings back the folders that can be read again. What this does not
cover: a btrfs subvolume, which no list of mounts names, and a folder
that gets another name while a disk is mounted in it. When that disk
leaves, a scan compares the folder under it one time, and later changes
there wait for the next scan.

Hosts whose native watcher is still a stub
(Windows today) report `native_watcher_available() == false`, and the
stub constructor fails with an `Unsupported` backend error. Consumers degrade rather than
fail: the filesystem provider stops advertising its changes feed, and the
daemon runtime starts without a live watcher and surfaces an `Error` run
state whose reason says local changes are not detected (the multi-profile
runtime suspends the affected profile the same way). Reconcile is the
only source of local changes on those hosts until the native watcher
ships.

Callback discipline: the OS callback only normalizes the kind and pushes
onto the channel. A change of permissions of a folder that the watcher
left out goes to the thread that adds its watch; the callback makes no
watch call and walks no folder. No DB / hash / network work in the
callback path. A folder behind a link gets no watch; the root itself is
watched where its links lead.
Per-component symlink resolution runs on the runtime thread, not in the
callback. See `docs/architecture/data-flow.md` §"Local to remote".

| OS | Native API | MVP |
|---|---|---|
| macOS | FSEvents (`FSEventStreamCreate`) | `notify` (wraps FSEvents) |
| Windows | `ReadDirectoryChangesW` + IOCP | `notify` (wraps it) |
| Linux | `inotify` (user) / `fanotify` (system) | `notify` (wraps inotify) |

When to go direct (past MVP): macOS `since_when` historical events for delta
reconcile; Windows buffer sizing + rename-pair determinism on big trees;
Linux `fanotify` for whole-system scenarios with `CAP_SYS_ADMIN`.

### `ServiceInstaller`

Install / uninstall / start / stop the daemon as a platform-native
background service. This is how "autolaunch at login" ports.

| OS | Mechanism |
|---|---|
| macOS (per-user) | `~/Library/LaunchAgents/sh.arn.vapor.daemon.plist` + `launchctl bootstrap / kickstart / bootout` |
| Linux (per-user) | `~/.config/systemd/user/sh.arn.vapor.daemon.service` (`$XDG_CONFIG_HOME` honoured) + `systemctl --user daemon-reload / enable / start / stop / disable` |
| Linux (system) | `/etc/systemd/system/vapord.service` + `systemctl` (not implemented; the per-user unit is the product) |
| Windows (per-user) | Task Scheduler `AtLogOn` trigger via `ITaskService` |
| Windows (system) | SCM (`CreateServiceW`) via `windows-service` |

An install registers the job and promises no start: a caller that
needs the job to run starts it, as the lifecycle manager and the
install of the supervisor do. Today both native installers start the
job at an install all the same: launchd loads it with `RunAtLoad`, and
the Linux install runs `systemctl start`. A start of a job that runs
keeps its process, and a second install of the same definition keeps
the job and its process: an app installs at each of its starts. An
uninstall and a stop of a job that is not installed succeed, because
the engine stops the daemon after the uninstall that turns auto-launch
off. `systemctl stop` fails for a unit that is not there, so on Linux
the installer asks systemd (`systemctl show`) after a stop that failed.
Only an answer that the unit is not found and runs nothing makes the
stop a success. With no answer, or no user manager, it stays an error.

A job has one label for every install of the account, so two guards
keep a command from reaching a job that is not its own. The native
installer of macOS and Linux is made only when `HOME` is the home of
the account (`getpwuid_r`). Otherwise `for_current_user` answers
`NotReached`, and nothing asks the service manager: a test or a
sandbox that pins `HOME` never reaches the jobs of the real install.
`held_without_definition` says when the service manager holds the job
while its definition is not on disk; such a job can belong to any
install. `core/lifecycle::OwnedInstaller` wraps an installer with the
runtime directory of its install. A job whose definition names another
`VAPOR_DIR`, or one that the definition cannot prove, refuses every
write with `NotThisInstall` before any command of the service manager
runs. A definition with no `VAPOR_DIR` serves the default directory.
The fake models both cases, and the contract has a point for the job
with no definition. The Windows stub answers `false`.

`stop_daemon` asks the daemon to end and waits: a daemon that is still
there after 10 seconds is ended with `kill_daemon` (`SIGKILL`), which
the supervisor also calls for a daemon that hangs. `status` reads
whether the job is loaded from the service manager and whether its
process runs from the process table, so it is right for a daemon that
no longer answers. `installed_environment` reads the environment of the
installed definition back from its file (the plist, the unit), with
no call to the service manager: an install that sets no
`VAPOR_SECRETS_COMMAND` keeps the one of the job, and `vapor doctor`
compares it with the store of the shell. An install of a definition
that changed restarts the job on both systems, so a process that runs
gets it: launchd by its boot-out and boot-in, systemd by `restart`. The
unit doubles every `%` (and every `$` of an argument), so systemd
reads a value as it was written and never as a specifier.

The contract body, `core/platform/src/service/contract.rs`, is outside
`cfg(test)`, as the one of `AppInstall` is. The tests of the crate run
it against the fake, and the Tier VM program `vapor-service-contract`
runs it against the native installer and the real launchd of a guest
(scenario `V28`), and on Linux against the systemd of the user of a CI
runner (`./scripts/service-contract.sh`): the native installer registers
real jobs, which no test may do on a contributor's machine. So the module is public and always
compiled, as the in-memory fakes are, and no shipping code calls it. A
crate feature would be the other way to expose it, and `vapor-platform`
would then be one crate in the tests and another one in the build that
ships.

Each installer configures the OS restart policy so the OS respects the
backoff computed by `core/lifecycle::CrashLoopGuard`:

- launchd: `KeepAlive=false` (daemon owns restart decisions).
- systemd: `Restart=no` (same reason).
- Task Scheduler: `RestartOnFailure` matching the guard.

The one service that is kept alive by the OS is the supervisor
(`vapor service check --loop`, which becomes the program `vapors`;
descriptor `keep_alive: true`):
`KeepAlive=true` on launchd, `Restart=always` with `RestartSec=5` on
systemd. Every install registers it next to the daemon. It is the
supervisor that applies the guard's backoff to the daemon, and the one
caller of the check that restarts it; an app only reads the state.

On Linux the daemon is a unit of the user's own systemd, which stops
with the user's last session. A host with no desktop session has no
session that lasts, so the install of the service turns lingering on
there (`loginctl enable-linger`, which systemd's default policy lets a
user do for the own account). macOS and Windows have no such setting:
a LaunchAgent and a logon task run while the user is logged in.

### `SecretStore`

Per-provider OAuth tokens and other credentials. `get`, `set`,
`delete`, `list`, plus `is_persistent` so a surface can tell the user
when a value will not outlive the process, and `ready_for_write`,
which a sign-in asks before it opens the browser or reads a token, so
a person never gives a consent that the store then refuses. The macOS
store answers it with the state of the login keychain (none, or
locked). The other stores answer yes, and their `set` gives the reason
when it fails.

A read has three failures, and a caller must keep them apart.
`NotFound`: the store answered, and the secret is not there.
`Unavailable`: the store could not be asked, and the secret may be
there (a locked login keychain on macOS; on Linux a keyring that is
locked or a keyring service that fails; on both a secrets command that
is missing or fails). `Backend`:
the store answered and refused (an item that names another binary).
For a sign-in the first is a sign-out, the second is a wait, and the
third is a new sign-in.

| OS | Native API | Status |
|---|---|---|
| macOS | Keychain Services (`SecItem*` through `security-framework-sys` and `core-foundation`) | Shipped. One generic-password item per secret under the `sh.arn.vapor` service, created by `vapord` (`vapor auth login` hands it the value on standard input), so the daemon reads a token with no dialog. No process opens a keychain dialog: a call that would need one fails with a reason. A write with no login keychain, or a locked one, is refused before anything is removed. Chosen when `VAPOR_SECRETS_COMMAND` is not set. Details: `docs/operations/provider-auth-operations.md`. |
| Windows | Credential Manager | Stub. `for_current_user` returns `Unsupported`. |
| Linux (desktop) | Secret Service through libsecret's `secret-tool` CLI (`lookup` / `store` / `clear` / `search`), items filed under the attribute `service = sh.arn.vapor` | Shipped. Chosen when `DBUS_SESSION_BUS_ADDRESS` is set, `secret-tool` is on `PATH`, and `VAPOR_SECRETS_COMMAND` is not. |
| macOS and Linux, with `VAPOR_SECRETS_COMMAND` | The external program that the variable names (a `pass`, vault, or `age` wrapper): `<command> get <name>` prints the secret, `<command> set <name>` reads it on stdin, `<command> delete <name>`, `<command> list` prints one name per line; exit 1 means not found | Shipped (`core/platform/src/secrets/command.rs`). When the variable is set, the program is the store, and the keychain or the Secret Service is not read. A program that is missing or fails is a store that cannot be asked, never a reason to use the other store; so is one that does not answer the daemon within 30 s, which the daemon then ends. Never a plaintext file. Windows does not read the variable yet (`docs/tasks/core.md`). |

A Linux host with neither backend gets `Unsupported` from
`for_current_user`, with a message naming the variable to set; the CLI
then falls back to the in-memory store and prints that reason on every
`auth` command, as it does on Windows. `vapor doctor` names the backend
in use.

Every consumer opens the store through `open_store(SecretAccess)`:

- `SecretAccess::Interactive` is for a process a person runs (`vapor
  auth login`): on macOS the daemon binary next to it writes and
  removes the items, so that the daemon can read them.
  `SecretAccess::Background` is the daemon's: it reads and writes in
  its own process, and a secrets program gets a time limit. Neither
  opens a dialog: a call that would need one fails, and its error says
  what to do.
- A runtime directory other than the default one gets its own scope
  (`ScopedSecretStore`): every name carries the prefix
  `dir-<hash of the directory>.`, and the store lists and removes only
  names with that prefix. A dev checkout, an e2e sandbox, and the real
  install on one device therefore never read or remove each other's
  sign-in. The directory counts with its links followed. `1.0.0-alpha.2`
  took the path as it was spelled, so with a home folder behind a link a
  shell had another name than the service. Every process has the name of the
  service now. Where that one holds nothing, the store reads the other one,
  and a write or a removal takes it away.

### `PlatformMetricsSampler`

Returns a `ThrottleInputs` (`on_battery`, `low_power_mode`,
`thermal_pressure`, `system_cpu_load_percent`, `vapor_cpu_load_percent`,
`network_error_rate_percent`, `link_speed_kbps`, `user_active`,
`vapor_memory_bytes`, `device_memory_bytes`). CPU percentages are
shares of the whole device, so a single busy core on an eight-core
machine reads as 13%. The free room of a disk is not an input: it
makes no slower pace, and a download that does not fit waits on its
own (`VolumeSpace`).

| OS | Status |
|---|---|
| macOS | Shipped. `host_statistics64` (system CPU), `getrusage` (daemon CPU), `IOPSGetTimeRemainingEstimate` (battery), `NSProcessInfo.thermalState` and `isLowPowerModeEnabled` through the Objective-C runtime, `proc_pidinfo` and `hw.memsize` (memory), and the HID idle clock for `user_active` (input within the last 30 s). One read per throttle interval; calls inside the interval return the cached reading. `link_speed_kbps` is the speed of the fastest active interface (`if_data.ifi_baudrate`; tunnels, bridges, and peer-to-peer interfaces are left out). It is an upper bound and only the first estimate of the link capacity: the daemon measures the capacity from its own transfers after that (`data-flow.md` §User resource budgets). |
| Windows | Planned. `GetSystemTimes` + `GetProcessTimes`; `GetSystemPowerStatus`; `CallNtPowerInformation`; `NotifyNetworkConnectivityHintChange` (metered means auto-throttle). Today the native sampler returns the static defaults and `has_native_sampling()` is `false`. |
| Linux | Shipped. `/proc/stat` (system CPU), `/proc/self/stat` (daemon CPU), `/proc/self/statm` and `/proc/meminfo` (memory), `/sys/class/power_supply/*` (`on_battery` when no mains or USB supply is online and a battery is discharging), the hottest `/sys/class/thermal` zone against its trip points (`thermal_pressure`), and the idle notifier for `user_active`. Anything the host does not expose (a container, a VM without thermal zones) keeps the neutral default for that input. `low_power_mode`, `link_speed_kbps`, and the network fields keep their defaults; the interface speed, PSI under `/proc/pressure/`, and NetworkManager's metered flag are open work (`docs/tasks/core.md`). Without an interface speed a direction of the link has no bandwidth limit until its first measured transfer. |

`StaticPlatformMetricsSampler` (config-driven) is the headless/CLI
fallback and the test fake. `VAPOR_THROTTLE_INPUTS=static` makes the
daemon use it (with zero idle time) on any host, and pins the link
capacity at 100 Mbit/s so the bandwidth ceiling is the same on every
run; `scripts/e2e.sh` sets it so a run is not shaped by whoever is
typing on the machine.
`VAPOR_THROTTLE_INPUTS=file:<path>` selects the daemon's
`FileMetricsSampler` and `FileIdleNotifier`, which re-read a JSON
document (`{"inputs": <ThrottleInputs>, "idle_seconds": N}`) on every
sample and fall back to the static defaults while the file is missing
or half-written. A `link_speed_kbps` that is there at the start pins the
link capacity; the soak driver uses it to walk the daemon through
every throttle state.

### `IdleNotifier`

User-idle duration, polled on the throttle cadence.

| OS | Source | Status |
|---|---|---|
| macOS | `CGEventSourceSecondsSinceLastEventType` on the HID system state | Shipped. Without a window-server session (SSH, CI agents) the host gives no input signal, decided once at construction, and `userActivity` gives the reading. |
| Windows | `GetLastInputInfo` | Planned. Reports zero idle time today so idle boost stays off, and reads no `userActivity` until it reads input. |
| Linux | `DISPLAY` / `WAYLAND_DISPLAY` presence | Shipped as far as it goes. No input signal, so `userActivity` gives the reading. With `auto`, a host without a graphical session is always idle (idle boost may run on a server or in a container), and a desktop reports zero idle time so idle boost stays off while someone may be typing. |
| Linux (X11) | `XScreenSaverQueryInfo` | Planned. |
| Linux (Wayland) | `org.freedesktop.ScreenSaver` / `ext-idle-notify-v1` | Planned. |
| Headless | Always-idle | CLI and server default. |

Where the host gives no input signal (a Mac with no window-server
session, every Linux host), the `userActivity` key of `vapor.json`
decides: `always` reads zero idle time (a user at the device), `never`
reads the always-idle time, and `auto` keeps the reading of the host
above. The daemon shares the setting with the native notifier and the
native metrics sampler of macOS and Linux through one
`SharedUserActivity`, which a live change of the key sets, so the next
reading follows it. The sampler's `user_active` is the same reading
against the 30 s input window. A host that reads its input ignores the
key, and so does the Windows stub. The daemon of the installed service
on macOS runs in the login session, so the key applies there only to a
daemon started with no session (`vapor run` over SSH).
`docs/product/configuration.md` describes the key.

### `FilesystemCapabilities`

Metadata tagging + case-sensitivity discovery.

| OS | Metadata store | Case-sensitivity default | Unicode forms of a name |
|---|---|---|---|
| macOS | xattr | case-insensitive (APFS/HFS+ default) | one name (each APFS and HFS+ volume, a case-sensitive one too) |
| Linux | xattr (ext4/xfs/btrfs); side-file fallback elsewhere | case-sensitive | kept apart |
| Windows | NTFS ADS (`CreateFileW` with `filename:streamname`); side-file on ReFS/FAT | case-insensitive by default (per-dir case-sensitivity possible on Win10+) | kept apart (NTFS) |

Loop-prevention and conflict-path derivation consult this trait so
comparisons respect local filesystem semantics. The table gives the
default of each OS; the engine asks about the volume a root is on
(`case_sensitivity_at(path)`, `pathconf(_PC_CASE_SENSITIVE)` on macOS),
because a case-sensitive APFS volume and an exFAT drive on one Mac give
two different answers. Whether a volume takes the composed and the
decomposed form of a name for one name is a question of its own
(`folds_unicode_forms_at(path)`): a case-sensitive APFS volume keeps
capitals apart and folds the forms. No call of macOS says it, so macOS
answers yes for each volume, and the disk then says it for each name.

`refuses_name(folder, name)` says whether the volume can hold a name at
all, before anything is written under it. A name can be too long: on a Mac
each volume takes 255 UTF-16 units, and ext4 takes 255 bytes. One look at
the name says that. APFS also refuses a letter that the system does not
know, as an emoji of a newer Unicode, and says so only for a new entry. So
a letter that can be unknown is tried with an empty file in a folder of
Vapor's own that goes again, one time for each run of the daemon: 10,000
names with one emoji cost one file. A letter in the basic plane of Unicode
that the table of Vapor has is in no doubt, so a name with accents costs
one look.

Tag API: `read_tag` / `write_tag` / `remove_tag` carry the
engine's op-id (`sh.arn.vapor.op-id`) on files. The Unix native impl
uses the `xattr` crate; `supports_xattr()` reports whether the store is
real, and `OpIdTagStore` in `core/providers` layers the atomic
`{path}.vapor-meta.json` side-file fallback (xattr wins on read when
both exist; side-files are hidden from provider enumeration).

A file or a folder gets its name with a rename that refuses a taken one
(`fs_ops::atomic_noclobber_rename`): the last step of an upload into a
cloud folder on a disk, the trash, a conflict copy, a rename that comes
from the cloud. macOS has the flag `RENAME_EXCL` for it, and
`RENAME_SWAP` for the exchange of two files. Not every filesystem knows
them. Vapor asks the volume first (`getattrlistat`,
`VOL_CAP_INT_RENAME_EXCL` and `VOL_CAP_INT_RENAME_SWAP`), because the
answer of the call is no proof: on macOS 26, FAT32 answers an exchange
with OK and makes a plain rename, so one of the two files is gone. It
says no to both questions there, as exFAT does, and refuses a taken name
all the same. Measured in a guest with macOS 27.2:

| Volume | Exchange | Refuses a taken name | What Vapor does for a new name |
|---|---|---|---|
| APFS | yes | yes | one call |
| HFS+ | no | yes | one call |
| exFAT, FAT32 | no | no | a look at the name, then a plain rename |
| SMB, NFS | no | no | in the cloud folder a claim of the name, then a plain rename; in the folder on this device a question to the server, then a plain rename |

A share on which nothing gets a new name could take no download and give
nothing back from the trash. So each rename of the folder on this device uses
`fs_ops::noclobber_rename_on_this_device`: a look at the name, and then a
plain rename. A Mac remembers what a folder of a share holds for some
seconds, up to a minute, so the look asks the server (`OpenFolder::look_at`).
What another device saves between the look and the rename is replaced
(`data-flow.md`, §A save in the middle of a step). `fs_ops::node_now_at` says
which file has a name now, also with a question to the server. A name of
Vapor needs no look (`rename_to_a_name_of_vapor`): a temporary name, and a
name in an entry of the trash.

On a disk of this device a plain rename follows at once. Two moves
through this function do not replace each other there, from two threads
or from the CLI and the daemon: a move locks the folder (`flock`), makes
sure that it is still the one at its path, asks for the name again, and
then renames. When the folder stays locked, the move fails with
`WouldBlock` after one second. An upload and a move into the trash of a
cloud folder wait 30 seconds, because they run on workers with many
others next to them. No caller loses a file then: it tries again,
downloads the file in place of a rename, waits for the next start, or
tells the user that the command failed.

One gap stays: a file that another program makes under that name in that
instant is replaced. The same holds for two moves of Vapor when another
program replaces the folder between their steps. It matters most when
Vapor puts a file back at its name (a deletion that stopped, a restore
from the trash): the file that is replaced is then the newer one. It
does not matter for the trash and for conflict copies, whose names Vapor
picks. A folder that holds something is never replaced, because no
rename takes the place of one.

On a disk of this device an empty file that claims the name first would
not close the gap. The claim and the rename over it are two steps as
well, exFAT and FAT32 give an empty file no number that stays, and a stop
between the steps leaves an empty file under a name of the user.

A move into another folder first puts an empty hidden file there
(`.vapor-tmp-hold-`), and removes it after the move. It keeps the folder
in place, because no call removes a folder that holds something. Without
it exFAT loses files. When a folder is removed in the moment of a rename
into it, exFAT answers that the rename worked, and the file is nowhere.
In a guest that happened in 38 of the 48 moves that said so, while
another thread made and removed the folder. A rename into an open folder
that was removed does the same each time, so the move goes by path. APFS
and FAT32 refuse both.

A move inside one folder needs no such file, because the file that moves
holds the folder. Only a cleanup that removes temp files and then the
folder can take both, so the removal of a cloud folder locks the folder
first, as a move does (`fs_ops::while_no_move_goes_into`).

A stop in that moment leaves the hidden file. It is a temp file like
each other one of Vapor: no walk, no watcher, and no listing of any
device takes it for a file of the user. A walk or a listing that meets
it after 24 hours removes it, the removal of its cloud folder takes it
at once, and one in the trash goes with its day. A folder on this device
that the cloud removed stays as an empty folder when such a file was in
it at that time.

One case stays: a removal of the folder with all that it holds. A
program can do that (`rm -rf`, the Finder), and so can Vapor when it
takes room from the cloud trash, or when a `pull-only` mirror with the
trash off removes a folder. The hidden file goes too then, and the file
that goes into that folder in the same moment can go with it. In the two
cases of Vapor it is a file that was deleted already, or one that the
cloud still has.

A network share gives the caller the error
`fs_ops::volume_has_no_noclobber_rename`, and so does a disk of this
device that takes no lock. Another device can write there, and what the
client knows of a name can be old: on NFS a file that did not change for
a year read as unchanged for 58.7 seconds after another device had
changed it, by `stat`, by an open, and by a read. On SMB an old answer
lasted up to 30 seconds. `OpenFolder::look_at` asks the server
whether something has a name: it looks at a name that nothing has in
each folder on the way, then opens the file and flushes it. A row of
looks asks each folder one time (`Asked`). `OpenFolder::look_at_file`
says which file has the name. On SMB it opens the file with a shared
lock, because macOS gives an open to read the handle that it kept of the
file before. When another device has the file open to write, that look is
refused, and `OpenFolder::listed` says which version the folder lists.
The numbers for the three are in `data-flow.md` (§What another device
changes on a network share). NFS also said that it made a hard link under
a taken name, and a folder that another device had just made, so neither
tells who was first. The exclusive create of a file does. The cloud
folder on a share uses it to claim a name (`data-flow.md`, §A new name on
a network share).
`OpenFolder::look_at_folder` asks the server for the time of a folder in
the same way.

The number of a file on its volume (`fs_ops::node_of_metadata`) does not
name the file. A volume can give the number of a removed file to a new
one, as ext4 does, and Windows gives none. Compare the size and the
modification time with it. `fs_ops::FileStamp` holds all that a `stat`
says of the state of a file, the volume and the change time included.
On a network share that answer can be seconds old:
`fs_ops::is_on_a_shared_volume` says whether a file is on one, by
`MNT_LOCAL` on macOS and by the type of the filesystem on Linux. A volume
that is not known counts as shared, and on Windows every volume does.

`fs_ops::OpenFolder` holds a folder open for one step: a read, a new
folder, a rename, or a removal below it. The step acts in the folder that was opened, also
when another one takes the path in between. Each name is a path below the
open folder. A rename is the one of `atomic_noclobber_rename` with
that folder as its start in place of the working folder. The system looks
up the folder that gets the file at the rename. A rename into a folder
that is itself held open loses the file on exFAT when that folder was
removed; the open folder there holds the source, so nobody can remove it.
`take_in` is the exception: a plain rename of a path in any folder into the
open one. Only a volume with no rename that refuses a taken name gets it, a
network share, so exFAT never does.
A folder is listed right before its removal: macOS takes one that holds
nothing but `._` files for an empty one, and removes it with them.
Windows goes by the path.

`fs_ops::change_time` gives the time at which anything of an entry
changed last. macOS and Linux keep that time themselves, so no program
can set it back. Windows gives the later one of the modification time
and the creation time, which misses a time that a program set back.
exFAT and FAT32 keep no such time and give the modification time. HFS+
counts whole seconds, and a rename does not set it there. A share gives the
time of its server. `fs_ops::volume_keeps_change_times` says whether the
time counts: on a Mac on APFS only. Seen in a guest with macOS 27: a copy
that keeps the date of a file has that date as its change time on exFAT and
FAT32, and a renamed folder keeps its change time on all three.

`fs_ops::volume_mark` gives the UUID of a volume only when it is on the
disk. macOS makes the one of a FAT or exFAT volume from its serial number
(a UUID of version 3). A card with no serial number has none. When two
FAT cards with no number, or with the same one, are mounted at one time,
macOS makes up a random UUID (version 4) for the second one, for that
mount only: the next mount has another one or none. `volume_mark` reads
the kind of the file system in the same `getattrlist` call and gives
`None` for such a UUID. The random UUID of an APFS volume is on the disk
and counts. Seen in a guest with macOS 27: 24 cards of each kind with a
serial number had version 3, and each made-up one had version 4. An exact
copy of a disk has the mark of its original.

### `ProcessSupervisor`

Graceful shutdown handler registration.

| OS | Sources |
|---|---|
| macOS / Linux | `SIGTERM` (from launchd / systemd), `SIGINT` (from terminal) via `signal-hook` |
| Windows | `SetConsoleCtrlHandler` (interactive); `SERVICE_STOP` via `windows-service` (service runs); `WM_ENDSESSION` (logout) |

The unified handler sets the existing `SHUTDOWN_REQUESTED` atomic in
`core/daemon/src/runtime.rs`. The tick loop observes it and exits cleanly
at the next tick boundary.

### `TrashBin`

The user's own trash, for a file Vapor removes on this device. The
daemon's managed trash under `vapor_dir/trash/<profile>/`
(`core/daemon/src/trash.rs`) is the safety net that works on every OS;
this trait is the opt-in (`trash.useSystem`) discoverable
alternative, and the managed trash catches whatever the native bin
refuses (another volume, no session), so a discard never degrades to an
unlink.

| OS | Mechanism | Status |
|---|---|---|
| macOS | `NSFileManager trashItemAtURL`, which moves the file to the trash of its own volume and picks the name | Shipped. A file on another volume goes to the trash of that volume; a volume with no trash is refused, and the managed trash takes over. |
| Windows | `SHFileOperation` / `IFileOperation` with `FOF_ALLOWUNDO` (Recycle Bin) | Planned. Refuses with `Unsupported` today. |
| Linux | freedesktop trash spec: `$XDG_DATA_HOME/Trash` (default `~/.local/share/Trash`) for files on the home volume, `<mount>/.Trash-<uid>` for other volumes; `info/<name>.trashinfo` written before the rename, numbered duplicates like a file manager | Shipped. A volume without a usable `.Trash-<uid>` is refused, and the managed trash takes over. |

The fake (`InMemoryTrashBin`) moves into a directory the test owns and
can be told to refuse, which is how the fallback is tested. The fake
and the native bin run the same contract test.

### `OpenFiles`

Which program can still write into a file: one that has it open to write,
or that has it mapped so that a write reaches the file. A program that
only reads does not count. `holds()` takes any number of files and looks
at each process of the user one time, which takes about 0.1 seconds of CPU
on a Mac with 700 processes. So it runs on a worker, and the caller
collects its files first. An answer is one of four: nobody, a program
(with its name when the system gives one), no answer this time, or nobody
can be asked about this file. What Vapor does with each one is in
`data-flow.md` (§A file that a program has open).

| OS | Mechanism | Status |
|---|---|---|
| macOS | `libproc`: the open files of each process, and the regions of its memory that a file is behind | Shipped. It finds a file by the number of its volume and its own number. That holds on APFS, HFS+, exFAT, and FAT32, also after a rename. |
| Linux | `/proc/<pid>/fd`, `fdinfo`, and `maps` | Shipped, for ext2 to ext4, XFS, Btrfs, F2FS, tmpfs, ZFS, and overlayfs |
| Windows | the Restart Manager (`RmGetList`) | Planned. Nobody can be asked today. |

Nobody can be asked about a file on a network share, because its numbers
are the ones of the server. The system shows a user the processes of that
user only. The fake (`InMemoryOpenFiles`) answers as the test says, and
runs the same contract test as the native one.

### `ProxySettings`

The HTTPS proxy that the network settings of the system name, for the
HTTP transport of the providers. `https_proxy()` gives none, a proxy
with a host and a port, or a proxy auto-configuration script (its
address or its text), each with the hosts that go around it. An address
that automatic proxy discovery gave is a source of its own, because it
can name a script that is not there. The
transport asks again each 30 seconds, so a device that moves to
another network follows. `run_script()` starts a script for one host
and gives a channel for its answer: the routes that the script names,
or a failure in words. The run stays open until the system answers,
late too, and the system ends a script that runs too long with a
failure. A run that the system never answers ends after 10 minutes
with a failure. The transport reads the script itself, waits a bounded time
for the answer, and bounds how often a script runs, because the system
cannot be told to stop one (`docs/product/configuration.md`, Network).

| OS | Mechanism | Status |
|---|---|---|
| macOS | `SCDynamicStoreCopyProxies` (System Configuration): the proxies of the current network, as System Settings shows them. `CFNetworkExecuteProxyAutoConfigurationScript` (CFNetwork) runs a script in a process of the system. A thread of its own for each run waits in a run loop mode of its own until the system answers | Shipped. With automatic proxy discovery on (WPAD) and no script set, macOS itself finds the address and reports it as any other one, with `ProxyAutoDiscoveryEnable` at 1 next to it. |
| Windows | WinHTTP proxy settings | Planned. Reports none today, and runs no script. |
| Linux | none in one place: a desktop keeps it in its own settings store | Reports none. The environment of the service carries the proxy, and the transport reads `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY` on every OS before it asks this trait. |

The fake (`FixedProxySettings`) names the setting that a test sets, and
answers each script run with a function that the test gives, or holds
the run open for the test to answer late. The fake
and the native settings run the same contract test. On macOS it runs a
script of straight code, which answers at once: no test runs a script
that loops or waits, on a host or on a CI runner.

### `MountTable`

The mounts of the host: the folders that a volume is mounted at.
`mount_points()` gives them as absolute paths, in the spelling the OS
holds, with no link on the way. One call answers for a whole tree, and
it reads no folder and opens no file, so it is safe on the tick
thread. An error means that the list could not be read, never that
the host has no mount. `covers_every_volume()` says whether each
place where one volume ends is a mount point of the list. Where it is
not, a folder with no mount point in it can still hold another volume.
The trash then looks at the device of each folder under it, on its
worker, before it moves the folder and after.

A disk mounted inside a sync folder does not sync (`data-flow.md`
§Directory and symlink semantics), and two questions go to this
trait:

- Does a folder that a `pull-only` mirror removes as a whole hold a
  disk, at any depth? (`holds_a_mount`, from `core/daemon`'s volume
  boundary.) A wrong "no" removes the folder with the disk in it, so
  the caller asks with the canonical path of the folder and takes "the
  list cannot be read" for a yes.
- Is a path of the cloud folder of the `filesystem` provider at or
  under a disk that is mounted inside that folder? (`mount_inside`,
  for `Provider::leaves_out`.) The mount that the root is on, and the
  mounts above it, do not count.

Both compare path by path component, so `disk` holds no mount at
`disk-two`. A caller passes the name rule of the volume (`NameRule`):
on a volume that folds names, a mount point that the OS holds as
`Sync/Disk` is inside `sync`. On macOS the two spellings of a folder
of the data volume (`/Users/sam` and `/System/Volumes/Data/Users/sam`)
are one folder: the mounts carry the short one, and a path that comes
in the long one is compared in the short one.

| OS | Mechanism | Status |
|---|---|---|
| macOS | `getfsstat` with `MNT_NOWAIT`, which gives what the kernel holds in memory and asks no filesystem, so a network volume whose server is away cannot hold the call | Shipped. Covers every volume. The path of a mount point follows a rename of a folder above it (checked with a disk image). A folder that was opened before a disk was mounted over it still gives the folder and not the disk (`fs_ops/one_volume.rs`). |
| Linux | `/proc/self/mountinfo`: the mounts of the mount namespace of the process, with the octal escapes of a path undone | Shipped. A bind mount is in the list. A btrfs subvolume that is not mounted on its own is not, so the list does not cover every volume and the look at each folder stays (`docs/tasks/core.md`). |
| Windows | volume mount points (`FindFirstVolumeMountPointW`) | Planned. Reports no mount today. |

The fake (`InMemoryMountTable`) holds the mount points that a test
sets, and can be told that the list cannot be read. The fake and the
native table run the same contract body (`mounts/contract.rs`), each
with a mount point it is known to hold (`/dev` on macOS and on Linux)
and with the root of the filesystem: a mount at a folder, below it,
above it, and beside it. Tier E2E proves the native table against a
real disk image.

### `VolumeSpace`

The room of the volume that holds a path: `reading(path)` gives
`available_bytes`, what a write of this process gets now, and
`capacity_bytes`, the size of the volume. One system call that reads
no file. A volume whose server is away can make it wait, so the
daemon calls it on a worker. An error means that the room is not
known, never that it is zero, and a path that does not exist has no
volume.

A download needs room on the volume of its local folder before its
first byte (`data-flow.md` §Room on this device). The available
figure leaves out what the volume keeps for the superuser and what
macOS can purge (caches, local snapshots, files that iCloud can
remove). macOS frees purgeable space on its own schedule, not for a
write that needs it now, so Finder can show more room than a download
gets.

| OS | Mechanism | Status |
|---|---|---|
| macOS | `statfs`: `f_bavail` blocks of `f_bsize` bytes | Shipped. |
| Linux | `statvfs`: `f_bavail` blocks of `f_frsize` bytes | Shipped. |
| Windows | `GetDiskFreeSpaceExW` | Planned. Answers `Unsupported` today: a download checks nothing before it starts, and a write that finds no room makes it wait. |

The fake (`InMemoryVolumeSpace`) holds the room that a test sets,
answers for every path that exists, and can be told that the room
cannot be read. The fake and the native one run the same contract
body (`volume_space/contract.rs`) on a folder that exists: a room
that is part of the volume, the volume of a file the same as the one
of its folder, and no reading for a missing path. Tier E2E proves the
native one against a real disk image.

### `AppInstall`

What the install package of Vapor puts on a device outside the runtime
directory, for `vapor uninstall`. The command decides what goes and in
which order (`core/cli/src/commands/uninstall.rs`); the trait knows
where the things are and how the OS removes them.

| OS | Mechanism |
|---|---|
| macOS | `/Applications/Vapor.app`, the link `/usr/local/bin/vapor`, the record `sh.arn.vapor.pkg` (`pkgutil`), the preferences `sh.arn.vapor` (`defaults`), the login item of the app (`SMAppService`, through the app) |
| Linux, Windows | `Unsupported`: Vapor has no package there yet |

- `look` reads what is there, and whether the app runs: for this
  account, for another one, or as the program that started this
  process. A link of another program at the place of the command is
  not Vapor's.
- `end_app` ends the app of this account, never the one that started
  the process.
- `remove_login_item` removes the login item of the app and says
  whether there was one. macOS lets only the app remove it, so it
  starts the app binary with `--remove-login-item`, a mode that opens
  no window and changes nothing else.
- `authorize` asks for administrator rights, in the terminal or in a
  dialog, and changes nothing. It returns one `AuthorizedRemoval`,
  which removes the record, the link, and the app. A value that is
  dropped, or whose process dies, removes nothing. So the password
  comes before the first change, and one time. How the helper runs, and
  why the dialog uses a deprecated function:
  `docs/operations/macos/distribution-trust-chain.md` ("Removal").

As with `ServiceInstaller`, `for_current_user` answers `NotReached`
when `HOME` is not the home of the account, so a sandbox never reaches
the app of the real install. The contract body
(`core/platform/src/app_install/contract.rs`) runs against the fake in
the tests of the crate, and against the native one in a Tier VM guest
(scenario `V97`), because the native one removes the app of the Mac
that it runs on.

### `AppMessages`

Tells an app that what it shows is old. The daemon sends a message of one
of two topics, `state` or `progress`, when something changed, and the app
reads then (`docs/architecture/macos/app-lifecycle.md` §The messages of
the daemon). A message has no content. It waits for no listener, several
can arrive as one, and one can get lost, so an app keeps its timer.

`name` gives the name that a listener asks the OS for. Each runtime
directory has its own (`runtime_paths::install_tag`), so an install never
hears the daemon of a sandbox. The CLI gives the names to the app in
`vapor service status --json`.

| OS | Mechanism | Status |
|---|---|---|
| macOS | `notify_post`, with a name under `user.uid.<uid>.` that only the processes of the user can send and hear | Shipped. |
| Linux | None yet | Planned with the Linux app. Gives no name and sends nothing today. |
| Windows | None yet | Planned with the Windows app. Gives no name and sends nothing today. |

The fake (`InMemoryAppMessages`) counts what was sent. The fake and the
native one run the same contract body (`app_messages/contract.rs`), with a
listener of each: it hears its own topic, not the other one and not
another install, and a burst never loses the last message.

### `KeepAwake`

Holds off the sleep that comes when nobody uses the device. `hold` gives a
value, and the hold ends when that value drops. Two holds are independent. A
hold does not keep the screen on, and it does not stop the sleep that a person
asks for (a closed lid, the menu of the system) or the one of an empty
battery. It changes no setting, and it ends with the process, also after a
kill.

| OS | Mechanism | Status |
|---|---|---|
| macOS | A power assertion of IOKit, `PreventUserIdleSystemSleep`, with the name "Vapor is syncing files" | Shipped. |
| Linux | An inhibitor lock of `logind` | Planned. Answers `Unsupported` today. |
| Windows | A power request | Planned. Answers `Unsupported` today. |

The daemon decides when to hold (`core/daemon/src/awake_for_files.rs`,
`data-flow.md` §Awake while files move). The fake (`InMemoryKeepAwake`) and
the native one run the same contract body (`keep_awake/contract.rs`). The
native one asks macOS which assertions this process has.

## Parity matrix

Every trait must deliver the same contract on an OS before that OS
ships a surface (`AGENTS.md` §1). Where each one stands:

| Trait | macOS | Linux | Windows |
|---|---|---|---|
| `FsWatcher` | shipped (FSEvents) | shipped (inotify) | stub |
| `ServiceInstaller` | shipped (LaunchAgent) | shipped (systemd user unit) | stub |
| `SecretStore` | shipped (login keychain, or the external command) | shipped (Secret Service, or the external command) | stub |
| `PlatformMetricsSampler` | shipped | shipped, with no interface speed | static defaults |
| `IdleNotifier` | shipped | session presence only | zero idle time |
| `FilesystemCapabilities` | shipped (xattr) | shipped (xattr, side-file fallback) | stub |
| `ProcessSupervisor` | shipped (signals) | shipped (signals) | stub |
| `TrashBin` | shipped (`NSFileManager`) | shipped (freedesktop trash) | stub |
| `OpenFiles` | shipped (`libproc`) | shipped (`/proc`) | stub |
| `ProxySettings` | shipped (System Configuration, scripts in CFNetwork) | none to read; the environment carries it | reports none |
| `MountTable` | shipped (`getfsstat`) | shipped (`/proc/self/mountinfo`) | reports none |
| `VolumeSpace` | shipped (`statfs`) | shipped (`statvfs`) | stub |
| `AppInstall` | shipped (`.pkg` install) | refuses: no package yet | refuses: no package yet |
| `AppMessages` | shipped (`notify`) | sends none: no app yet | sends none: no app yet |
| `KeepAwake` | shipped (IOKit) | cannot hold yet | cannot hold yet |

macOS is the one shipping OS today. Linux has its native
implementations and no app or release lane yet. The stubs compile, so
the workspace builds on every OS in the CI matrix; the open work is in
`docs/tasks/core.md`.

## Adding a new platform

1. Add the OS target to the Cargo workspace's CI matrix.
2. Implement every trait in `core/platform/<trait>/<os>.rs`.
3. Run the contract tests next to each trait (`#[cfg(test)]` modules
   under `core/platform/src/<trait>/`) against the new native impl; the
   fake and every native impl share one test body per trait.
4. Add a platform doc subdirectory under `docs/architecture/<os>/`,
   `docs/operations/<os>/`, and the matching plan + tasks file
   (`docs/plans/<os>.md`, `docs/tasks/<os>.md`).
5. Update this document's per-trait tables and its parity matrix.
