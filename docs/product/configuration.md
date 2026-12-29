# Configuration in detail

The root `README.md` lists every setting in one table. This page holds
the detail each one needs beyond a line: the edge cases, the floors, and
how profiles merge. The source of truth for names and defaults is
`core/shared/src/constants.rs` (mirrored for the Mac app in
`VaporConstants.swift`).

## The file

All persisted configuration lives in `<vapor_dir>/vapor.json`
(`~/.vapor/vapor.json` unless `VAPOR_DIR` says otherwise). Keys are
camelCase; every value that names a choice is kebab-case. No environment
variable overrides a key: the file is the one place a setting lives, so
the app, the CLI, and a daemon started by the service all read the same
value.

`vapor config set <key> <value>` changes one key and leaves the rest of
the file as it is. A boolean takes `true` or `false`, a number takes a
number, a choice is checked against its values, and a list takes JSON.
One field of a group takes a dotted key and keeps the group's other
fields; `null` removes the field so it takes its default again. A whole
group given as JSON replaces the group, so fields it leaves out take
their defaults. `vapor config get` reads dotted keys too.

```sh
vapor config set syncMode pull-only
vapor config set resourceLimits.cpuPercent 10
vapor config set trash.retentionDays 14
vapor config set resourceLimits.concurrentTransfers null
vapor config set postIgnoreRules '["build/", "*.log"]'
```

`vapor config set` refuses an unknown key, an unknown field inside a
group, and a value of the wrong type. A file edited by hand can still
hold one: at start, an invalid value takes its key's default; while the
daemon runs, an invalid new value keeps the value already applied and
the valid keys around it still apply. Both cases, and unknown keys, are
reported in the daemon log; the app's Settings banner names an invalid
value in a key it shows. `null` counts as unset everywhere. A file that
does not parse, or that exists and is empty, is reported as a load
issue and leaves the daemon with no profile: it stays up, syncs
nothing, and `vapor status` says what to fix. A byte-order mark at the
start of the file, which Notepad writes, is not a part of the
document, and a write by Vapor leaves it out.

The app and every command write the file under one lock
(`vapor.json.lock`), and each writes only the keys it changes, so a
setting changed in one place survives a save in another.

## When a change applies

- **Within a few seconds**, with the daemon running: `useGitignore`,
  `useVaporignore`, `preIgnoreRules`, `postIgnoreRules`,
  `timelineLimit`, `keepAwake`, `fastFirstSync`, `userActivity`, and the
  `resourceLimits`, `idleBoost`, and `trash` groups.
- **Within a few seconds too**: which profiles there are, and the
  folders, the provider, and the mode of each one (`localRoot`,
  `cloudRoot`, `provider`, `syncMode`, at the top level or in its
  `profiles` entry). A profile that is added or enabled starts, one
  that is removed from the file or disabled stops, and a new `name`
  shows. A profile whose folders, provider, or mode changed stops and
  starts again with the new values. The other profiles go on. The
  first profile of a fresh install starts the same way, as soon as its
  two roots are set. What a profile does with another folder is under
  `localRoot` and `cloudRoot` below.
- **On the next start**: `deviceId`. `vapor status` reports
  `restartRequired`, naming the key, until the daemon restarts.
  `vapor service restart` applies it.
- **At once, on the service**: `vapor config set autoLaunch` registers
  or removes the service in the same command (`autoLaunch` below).
- **Elsewhere**: `language` is read by the app only.

`vapor config set` prints which case applies to the key it changed.

A setting that applies while the daemon runs holds for all work that
starts after the change. So you can pause, set another mode or a new
ignore rule, and resume at once. An upload that already runs goes to
its end.

## Keys

### `autoLaunch`

Starts Vapor at login and keeps the daemon running in the background.
Default `true`. Nothing writes the default: a missing key is on, and
the key is in the file only after an answer of the user (the
onboarding, `vapor init --auto-launch`, the switch of the app, `vapor
service install` or `uninstall`, `vapor config set`).

The key and the service agree. `vapor config set autoLaunch false`
removes the daemon job and the supervisor job and stops the daemon, as
`vapor service uninstall` does; `true` registers them and starts it,
as `vapor service install` does. The switch of the app and `vapor init
--auto-launch` do the same. A step that fails leaves the key as it was.
`false` can fail after it removed the jobs: it says so, and the same
command again finishes the work.

- A hand edit of the file changes no job. `vapor service status` and
  `vapor doctor` say when the key and the service disagree.
- After a hand edit to `false`, the daemon that runs goes on, and the
  login job starts it at the next login. The supervisor restarts no
  daemon that crashed, also not after `vapor service acknowledge`.
  `vapor service start` and `restart` still work. `vapor config set
  autoLaunch false` removes the jobs and stops the daemon.
- On a Mac, the login item of the app is the app's own. After `false`
  from a terminal, the app opens one more time at the next login,
  removes its login item, and starts no daemon. After `true`, the app
  adds its login item again at its next start.
- A service that another install registered stays. `true` is refused
  and names the command that removes it there; `false` writes the key
  and says that the service stays.
- From a shell whose `HOME` is not the home of the account, the
  service manager is out of reach. `false` writes the key and says so,
  and `true` is refused.

### `provider`

The cloud backend: `filesystem` (a local folder plays the cloud side)
or `gdrive`. Default `filesystem`. Like `syncMode`, it is a top-level
key while the first profile is the implicit one, and a field of each
entry once profiles are a list (`profiles`, below). Google Drive needs a sign-in: `vapor
auth login`, or Sign In in the app. The build carries the Google Drive
OAuth client (`VAPOR_GDRIVE_CLIENT_ID` in the README, and
`docs/operations/provider-auth-operations.md`); tokens live only in the
platform secret store, never in `vapor.json`.

### `syncMode`

The sync direction: `two-way` (default), `pull-only` (cloud to local, a
read-only local mirror), or `push-only` (local to cloud, a read-only
cloud backup). The one-way modes overwrite and remove whatever the
other side holds that the source does not, so a one-way profile syncs
nothing until its warning is answered (`vapor decisions`, or the
question `vapor profiles add` asks on a terminal). A value the build
does not know stops the profile; it never falls back to `two-way`.
`docs/architecture/sync-modes.md` has the full contract.

### `localRoot`

The folder on this device that Vapor syncs. It has no default: a
profile exists only when the user set its two roots, and until then
Vapor syncs nothing and creates no folder. On a terminal, `vapor
profiles add` asks for the folder and suggests `~/Vapor`; with no
terminal it needs `--local` and `--cloud`. Vapor creates the folder on
first contact, but not in `push-only`: that mode copies from this
folder, and an empty one would empty the cloud folder. The setup then
refuses a path with no folder, and the daemon waits for the folder. The
path is absolute or starts with `~`; a relative path is a profile
problem, and `vapor profiles add` writes the full path for a relative
one. `vapor config get localRoot` prints an empty line while it is
unset.

A profile that gets another local folder adopted the first one, so it
holds with a question and syncs nothing: `reattach` when a folder is
at the new path, `recreate` when none is. Until you answer, the
profile keeps what it knows about the first folder, and a path that is
set back loses nothing. With the answer the profile starts from a
clean sync state: it compares each file of the new folder with the
cloud folder one time and merges the two. Nothing is deleted on either
side, the first folder included. When you moved the folder itself to
the new path, Vapor knows it, asks nothing, and compares the files one
time.

### `cloudRoot`

The folder on the provider side. It has no default either; the setup
suggests `/Vapor` at the account root for a cloud provider and
`~/cloud/Vapor` for `filesystem`. Vapor creates it on first contact,
but not in `pull-only`, which copies from it.
With `filesystem` this is a local path with the rules of `localRoot`,
and it must not overlap `localRoot`: one inside the other, or the same
folder under two spellings on a volume that folds case, refuses to
sync.

Neither folder can overlap `state` or `logs` of the runtime directory,
one inside the other or the same folder, because the daemon has the
databases in `state` open. A profile with such a folder does not run,
and `vapor status` says why. The one exception is a runtime directory
with the name `.vapor`, the default, right under the folder: it never
syncs. Deeper in the folder, it would move with the folder around it.

A profile that gets another cloud folder path, with no folder at that
path, makes the folder and fills it from the device. It asks nothing
and deletes nothing, also not in the cloud folder that it had before.
The rule is the same for `vapor profiles set --cloud` and for an edit
of `vapor.json` by hand, so an editor that saves the file while you
type a path leaves a folder for each path that it saved. A `pull-only`
profile is the exception: it makes no folder, and waits with a
`root-missing` question, because an empty cloud folder would empty the
device once the mode is confirmed. A `push-only` profile makes the
folder and asks for the confirmation of the mode again, since another
pair of folders is another mirror. When a folder is at the new path
already, the profile holds with a `root-replaced` question and syncs
nothing with it until you answer `reattach`. Once a profile has its
cloud folder, a folder that goes missing is waited for and never made
again.

#### When both folders come back from a backup

After a whole Mac came back from a backup, or moved to a new Mac, all the
folders of a profile are new to Vapor, on both sides. With a cloud folder on
a disk it then compares each file one time. Equal files stay as they are. Of
a file that differs, both versions stay. A file that is on one side only
goes to the other one, also when you removed it there just before the
backup, so such a file can come back. No file is lost.

When only the cloud folder came back, or was copied, the files that a sync
recorded decide as before. Vapor also reads each cloud file one time, to see
that its content is the one it knows. In `pull-only` it copies each one again.
It does that slowly, so a large folder takes a while.

#### A folder from a backup, and a cloud folder on exFAT, FAT32, or a share

Vapor knows a cloud folder on a disk by its number there. exFAT, FAT32, and
a network share have no such number that stays, so two folders that had one
name after each other look the same. One case can cost a file. While Vapor
does not run, another device removes a folder in the cloud and makes a new
one with the same name, and you put a copy of the old folder from a backup
at its place on this device. The copy then counts as the old folder: a file
in it gets the content of the new cloud file with the same name, and the
other files of the copy go to Vapor's trash on this device. With the trash
off they are gone.

#### A cloud folder on a network share

With `filesystem` the cloud folder can be on a share that the Mac has
mounted (SMB or NFS), and other devices can use the same share. The
system does not say when another device changes something there, so Vapor
looks. For a cloud folder with up to 500 folders a new, a moved, or a
removed file shows after about 35 seconds, and after about a minute at
most. A larger one takes longer: up to 12 minutes with 10,000 folders. A
folder that changed in the last ten minutes does not wait for its turn. A
program that writes into a file that is there already shows later, in a
few minutes, and the next write into that file in half a minute. Under
load Vapor looks each two minutes.

Two moments stay in which a file of another device can be replaced with no
trace. Each is one round trip to the server, some milliseconds long:

- Another device writes a file under a name in the moment in which Vapor
  puts a new file there.
- Another device saves a file in the moment in which Vapor puts a changed
  version of it there.

A share has no call that closes them. A cloud folder on a disk of this
Mac and Google Drive keep both versions in these cases.

The first moment is there too when the local folder is on a share: another
device writes a file there under a name in the moment in which a file with
that name comes down or comes back from the trash, or in which a file gets
that name because it got it in the cloud or by an answer to a conflict.

On an SMB share, a program on another device can get a short error, such
as "Resource temporarily unavailable", when it opens a file to write. Vapor
holds the file for about a millisecond right before it replaces it, when it
has to compare its content, and when you answer a conflict. The next try
works.

While Vapor puts a new file on a share, a small text file has the name
for a moment. It says "Vapor is putting a file here". Vapor on another
device knows it and waits. When a device stops in that moment the text
stays, and Vapor removes it: at once on the same device, and after a day
on another one.

### `useGitignore` and `useVaporignore`

Apply the `.gitignore` and `.vaporignore` files found under the local
root. Both default to `true`.

### `preIgnoreRules` and `postIgnoreRules`

Lists of rules in `.gitignore` syntax, one rule per entry.
`preIgnoreRules` defaults to a built-in list of regenerable output
(dependency folders, build output, tool caches, OS and editor junk),
and a value of your own replaces that list. `postIgnoreRules` defaults
to `[]`.

The four keys apply within seconds, with no restart. The precedence of
the four sources, how a rule is read, what the built-in list covers,
what no rule can change, and how to see what the rules hold back:
`ignore-rules.md`.

### `timelineLimit`

How many entries each list of the activity timeline (`vapor timeline`)
keeps. Default `1000`. A positive integer, at most `10000`; a value
under `64` keeps `64`. The timeline has one list of events, such as a
conflict or a failure, and one list for each profile of the files that
synced. Each list has the whole limit, so a large sync never pushes a
conflict out, and a busy profile never pushes out the files of a quiet
one. The lists are in memory and start empty with each start of the
daemon.

### `language`

The app's UI language. Default `en`; a language without a catalog falls
back to English.

### `deviceId`

This device's name in conflict-copy names
(`report~conflict-mac-studio-k3x9-….pdf`). Made on the daemon's first
run from the host name (the part before the first dot, lowercase,
`[a-z0-9-]`) plus four random characters, so two devices with one host
name still write different copies. Written once and never regenerated,
so renaming the machine does not change it.

It also names two trash folders of this install, by 16 hex digits of a
hash of it: `.vapor/volume-trash/<install>/` on a disk other than the
one of `<vapor_dir>`, and `.vapor/cloud-trash/comparing/<install>/` in
a cloud folder on a disk (`trash`, below). When you change `deviceId`,
the folders of the old id stay where they are, and Vapor no longer
lists or purges them. The output of `vapor config set deviceId` names
them. A daemon that still runs uses them until it is restarted. Remove
them by hand after the restart, when you no longer need what they hold.
Two installs with one `deviceId` share the folders, so do not copy the
value to another device.

### `profiles`

Named sync profiles. Absent means one implicit profile named `main`
built from the top-level keys, which exists once both roots are set.
`vapor profiles list|add|enable|disable|rename|set|remove` manages them. A
running daemon takes an `add`, an `enable`, a `disable`, and a
`rename` within a few seconds, with no restart, and `vapor init` runs
the first `add` for a fresh install, with the sign-in and the
background service. A first `add` with a `--name` writes an entry of
the list, because the top-level keys hold no name. `disable` stops a profile and keeps its sync
state, its sign-in, and its trash; `enable` starts it again where it
stopped. `rename` sets the name the surfaces show, and the `id` never
changes: it names the profile's state and sign-in. With every profile
disabled, `vapor status` names the command that starts one. `disable`,
`rename`, and `set` of the implicit profile, and a second `add`, write
it as an entry of the list, with its folders, its provider, and its
mode, and take those four keys out of the top level in the same write:
the entry is then the one place that holds them. The profile syncs what
it synced, a running daemon goes on with it, and a one-way mode stays
confirmed. `vapor config get syncMode` then prints the default
(`two-way`) and says on stderr that no profile uses it. A top-level
value that you write by hand next to the list stays, as the default of
an entry that sets none; `vapor config set` of one of those keys sets
that default, and says which profiles it did not change. `add` writes
the provider and the mode into the new entry: the ones you give, or
`filesystem` and `two-way`. `set` changes
the folders, the provider, or the mode of one profile, with the flags
of `add` (`vapor profiles set work --mode pull-only`), and refuses what
`add` refuses. A running daemon stops that profile and starts it
again with the new values within a few seconds. `set` also changes
the limits of one profile, which need no start of the profile (below).
`remove`
forgets the profile's sync state and sign-in, names the folders where
its trash still holds files, and leaves the files on both sides. With
the last entry, a top-level `localRoot` and `cloudRoot` next to the list
go too, because they would make the implicit profile. A
running daemon ends the profile first, and the other profiles go on.
When that takes longer than 20 seconds, or the keychain is locked, the
command says so, `vapor profiles list` shows the removal until it is
over, and the `id` is taken until then. Each
entry runs as an isolated pipeline with its own state database, trash,
and queue. Two profiles may have the same `localRoot`, each with its
own cloud folder. Two pairs on one folder are refused: one with a
`pull-only` profile, which removes every file that its own cloud
folder does not hold, and two `filesystem` profiles whose cloud
folders are one folder or one inside the other. With Google Drive a
path does not say that (two accounts can both hold `/Vapor`), so the
daemon looks at the folders themselves when both profiles are signed
in: when the cloud folder of one is the cloud folder of the other, or
inside it, the later profile of the list is held and `vapor status`
gives the reason. A `localRoot` inside the one of another
profile is refused too. For each refused pair, `vapor profiles add`
does not write the profile, and in a file edited by hand the later
profile of the pair does not run and `vapor status` gives the reason.


| Field | Required | Meaning |
| --- | --- | --- |
| `id` | yes | The profile's name in commands (`--profile <id>`) and on disk: lowercase letters, digits, `-` and `_`, at most 32. `daemon` is taken: it marks the events of Vapor itself in `vapor timeline`. |
| `name` | no | A display name. |
| `enabled` | no | `false` keeps the profile configured but not syncing. |
| `provider`, `localRoot`, `cloudRoot`, `syncMode` | no | Override the top-level value. |
| `resourceLimits`, `idleBoost` | no | Partial groups, merged per field (below). |

Unset fields inherit the top-level value. The two resource groups merge
per field and only toward caution: a profile's `resourceLimits` value
can only lower the top-level one; in `idleBoost`, `enabled: false` wins
daemon-wide, the three `*Percent` ceilings, `headroomCpuPercent`, and
`rampDownSeconds` can only shrink, and `minIdleSeconds` and
`rampUpSeconds` can only grow. The daemon has one budget: the merge of
the top-level groups and of the groups of every enabled profile. A
disabled profile takes no part.

`vapor profiles set <id>` sets each field of the two groups for one
profile. The flag of a field is its dotted key in kebab-case, and all
flags of one call go into one write, with the folders, the provider,
and the mode when you give them:

| Flag | Field | Value |
| --- | --- | --- |
| `--resource-limits-cpu-percent` | `resourceLimits.cpuPercent` | `1` to `100` |
| `--resource-limits-memory-percent` | `resourceLimits.memoryPercent` | `1` to `100` |
| `--resource-limits-bandwidth-percent` | `resourceLimits.bandwidthPercent` | `1` to `100` |
| `--resource-limits-concurrent-transfers` | `resourceLimits.concurrentTransfers` | `1` to `16` |
| `--idle-boost-enabled` | `idleBoost.enabled` | `on` or `off` |
| `--idle-boost-min-idle-seconds` | `idleBoost.minIdleSeconds` | seconds, `0` or more |
| `--idle-boost-cpu-percent` | `idleBoost.cpuPercent` | `1` to `100` |
| `--idle-boost-memory-percent` | `idleBoost.memoryPercent` | `1` to `100` |
| `--idle-boost-bandwidth-percent` | `idleBoost.bandwidthPercent` | `1` to `100` |
| `--idle-boost-headroom-cpu-percent` | `idleBoost.headroomCpuPercent` | `1` to `100` |
| `--idle-boost-ramp-up-seconds` | `idleBoost.rampUpSeconds` | seconds, `1` or more |
| `--idle-boost-ramp-down-seconds` | `idleBoost.rampDownSeconds` | seconds, `1` or more |

```sh
vapor profiles set work --resource-limits-cpu-percent 5 --idle-boost-enabled off
vapor profiles set work --resource-limits-cpu-percent null
```

The value `null` takes a field away, as it does for `vapor config
set`: the field leaves the entry, and the profile follows the
top-level value, which the command calls the global value. A value
outside its range is refused with the range,
and nothing is written. `vapor config set` refuses it in the same words
and from the same ranges, for a dotted key (`resourceLimits.cpuPercent
0`), a whole group, and a group inside `vapor config set profiles`. A
value outside its range that an edit by hand puts in the file reaches
the daemon all the same: the daemon uses the nearest value inside the
range and logs a warning that names the key, each time it works out
the limits (at start, and when `resourceLimits`, `idleBoost`, or
`profiles` change). A running daemon applies new limits within a
few seconds while the profile runs: it starts no profile again for
them. `vapor profiles list` shows the limits that a profile sets, and
with `--json` each profile has `resourceLimits` and `idleBoost` with
the fields that it sets, and neither key when it sets none.

The limits in effect are what the daemon applies after the merge, and
`vapor profiles list --json` gives them under `inEffect`, by the same
code that the daemon uses:

```json
"inEffect": {
  "resourceLimits": {
    "cpuPercent": { "value": 5, "profile": "work" },
    "memoryPercent": { "value": 10, "profile": null },
    "bandwidthPercent": { "value": 25, "profile": null },
    "concurrentTransfers": { "value": null, "profile": null }
  },
  "idleBoost": {
    "enabled": { "value": false, "profile": "work" },
    "minIdleSeconds": { "value": 600, "profile": "work" },
    "cpuPercent": { "value": 50, "profile": null },
    "memoryPercent": { "value": 20, "profile": null },
    "bandwidthPercent": { "value": 80, "profile": null },
    "headroomCpuPercent": { "value": 30, "profile": null },
    "rampUpSeconds": { "value": 30, "profile": null },
    "rampDownSeconds": { "value": 10, "profile": null }
  }
}
```

- `profile` is the id of the enabled profile whose entry gives the
  value, and `null` for the top-level value. On a tie the earlier
  source stays: the top level, then the profiles in the order of the
  file. An entry that the daemon skips, for an id that it cannot use
  or one that an earlier entry has, counts for nothing.
- `concurrentTransfers` with a `value` of `null` is automatic.
- A value that a rule sets has the source of the value that set it: a
  boost ceiling under its base ceiling is the base, and a down-ramp
  longer than the up-ramp is the up-ramp.
- A value outside its range is the nearest value inside it, as the
  daemon uses it.

The text form shows the same values under "Limits in effect" when an
enabled profile sets a limit of its own. `vapor profiles set` names
each limit that it wrote and that the daemon does not use as written,
with the value that the daemon uses instead.

### `resourceLimits`

Ceilings on the daemon. Each one is a measured limit: the daemon
reads what it uses each second and corrects, so a short excursion is
possible and a lasting one is not. Defaults `{ cpuPercent: 15,
memoryPercent: 10, bandwidthPercent: 25 }`.

- `cpuPercent`: share of the whole device's CPU. While the daemon is
  above it, each sample cuts its workers to the share that the ceiling
  allows, one worker at least and down to one: at twice the ceiling,
  half of them go. Below three quarters of the ceiling, one worker
  comes back at each sample.
- `memoryPercent`: resident size as a share of physical memory.
- `bandwidthPercent`: share of what the link carries, for uploads and
  for downloads separately. Vapor measures that capacity from its own
  transfers (the first estimate is the speed of the network
  interface), so a faster link gives a higher rate with no setting to
  change.
- `concurrentTransfers`: parallel uploads and, separately, parallel
  downloads, `1` to `16`. Absent means automatic: the idle width
  follows the core count (4 to 8 per direction) and collapses while you
  use the device, except in a first sync (`fastFirstSync`). With automatic, small files (256 KiB at
  most) that go to a folder on a drive of this device also run five
  for each of those transfers, because they share one flush of the
  drive. A value you set counts every transfer, small ones too.

### `idleBoost`

Raises the ceilings while the device is idle. Defaults `{ enabled:
true, minIdleSeconds: 300, cpuPercent: 50, memoryPercent: 20,
bandwidthPercent: 80, headroomCpuPercent: 30, rampUpSeconds: 30,
rampDownSeconds: 10 }`.

The boost runs when every throttle input but Vapor's own CPU gives
`idle`, no input arrived for `minIdleSeconds`, and other processes use
at most `headroomCpuPercent` of the CPU. Vapor's own CPU above the
boosted ceiling takes workers away, as it does below boost, and the
boost stays. It raises the ceilings to its own `cpuPercent`,
`memoryPercent`, and `bandwidthPercent`; a boost ceiling below its
`resourceLimits` counterpart counts as equal to it. Ramping down is
faster than ramping up, so a returning user never meets a busy daemon.

### `trash`

Where a file Vapor removes from this device goes: a delete made in the
cloud, a `pull-only` mirror removal, or a conflict version you did not
keep. Defaults `{ enabled: true, retentionDays: 7, useSystem: false }`.

The managed trash lives under `<vapor_dir>/trash/<profile>/`, or
`<volume root>/.vapor/volume-trash/<install>/<profile>/` when the sync
root is on another volume, so a discard there is a rename and never a
copy. `<install>` comes from the `deviceId` of `vapor.json`, so each
install that uses the volume (another device that shares the disk, a
second runtime directory) has a folder of its own. The first user of a
device who syncs a folder on a volume keeps `.vapor` there closed to
other users. What Vapor removes for a second user on that volume is
copied to the trash under the `<vapor_dir>` of that user, and the
daemon log says so one time for each volume in a run. `vapor trash
list` and `vapor trash restore <id>` read the trash; `vapor trash copy
<id>` makes a copy to open, under `<vapor_dir>/trash-copies/`, for a day
at most; `vapor trash empty` asks first, or takes `--yes`; entries older than
`retentionDays` are purged. The commands and the purge read the same
folders: the ones of every profile under `<vapor_dir>`, and the ones
of every profile of this install on the volume of each local folder in
`vapor.json`, also for a profile that you disabled or removed. The
trash on a volume that no local folder of `vapor.json` is on any more
(you removed the profile, or moved its folder to another disk) is not
reached, and stays past `retentionDays`: remove that folder by hand. A download that finds the disk full takes
the oldest days of this trash on that disk first, only as many as make
it fit, and the timeline says so. `useSystem: true` tries the system trash
first (the Finder's Trash on macOS, the freedesktop trash on Linux) and
keeps the managed trash as the fallback. The version that your answer
to a conflict replaces goes to the managed trash all the same, which
keeps the name that version had. So does an old version of a file that a
program has open when a new one comes from the cloud, and what the program
writes into it later is in the trash too. Vapor sees the programs of your
own user: what a program of another user writes into such a file is lost.
On a disk with Mac OS Extended, exFAT, or FAT32, and on a network share,
each old version goes to the trash, because nothing there says for sure
that no program wrote into it. Some of these disks refuse a folder for the
trash. There an old version that did not change goes for good.
`enabled: false` deletes for good. An old version that a program has open
is a conflict copy then.
Nothing brings such a file back, so an answer that removes a file or a
folder here takes only what did not change after you answered, and Vapor
asks again when something did, or when a program has a file in the folder
open. The question names that program. On a Mac only a disk with APFS says that for
sure. On a card with exFAT or FAT32, on a disk with Mac OS Extended, and on
a network share it does not. There the file or the folder gets the name
of a conflict copy instead, and you remove it yourself.

The same settings cover a cloud folder that is a folder on a disk (the
`filesystem` provider). A file that a deletion removes from it moves
to `.vapor/cloud-trash/<day>/<its path>` inside the cloud folder, where
`<day>` is the UTC day of the deletion (`2026-11-29`). While Vapor
compares the file with the version that it last saw, the file waits
in `.vapor/cloud-trash/comparing/`, which no command lists, and a file
that a stop left there goes back to its path at the next start. The
path of the file there is about 66 bytes and the profile id longer
than its path in the cloud folder. Where the whole path is then past
the limit of the OS (1 023 bytes on macOS, 4 095 on Linux), the
deletion waits, and `vapor status` shows the path as blocked because
its name is too long: give the file or a folder above it a shorter
name. A file whose
place under the day is taken (the same file, deleted two times in one
day) keeps its path under a folder of its own in that day, named
`~<number>-<number>`. So does a file whose path starts with a name of
that form. Vapor never syncs that folder, and removes a day that is
older than `retentionDays`, also for a profile that is paused or
disabled. A day that holds a disk mounted in it stays, and nothing on
that disk is listed or removed. An upload that finds that disk full takes the oldest days of
this trash first, only as many as make it fit, and the timeline says
so. `vapor trash list` shows its files next to the ones of this
device, each with its place (`--location cloud` shows these alone).
`vapor trash restore <id>` puts a file back at its path in the cloud
folder, or next to it when that path is taken, and it syncs as a new
file. `vapor trash empty` asks once for this device and once for each
cloud folder. While a disk is not connected, `vapor trash list` names
the local folder or the cloud folder on it as not read, and lists the
rest. With `enabled: false` a deletion there is for good. For
a Google Drive profile, `vapor trash` covers the trash of this device
only: what Vapor removes in Google Drive is in the trash of Google
Drive, which Vapor never lists or empties.

### `keepAwake`

Whether a Mac stays awake while files move. Default `true`. A Mac on its
charger goes to sleep soon after its screen goes off, and a long first sync
would stop there for the night. Vapor holds off that sleep during a long sync,
one with files that wait for more than 30 seconds, while files move and the
Mac is plugged in. The screen can turn off, a closed lid puts the Mac
to sleep as always, and no setting of macOS changes.

The Mac can sleep as soon as the sync is over, on battery, while Vapor is
paused, and while a question or a missing sign-in holds the profile. It can
also sleep when nothing moved for 3 minutes, for example because the network
is away. The sync goes on when the Mac wakes. `vapor status` says when Vapor
keeps the Mac awake. In macOS, `pmset -g assertions` lists it as "Vapor is
syncing files".

A running daemon applies a change within a few seconds. On Linux and Windows
the key changes nothing yet.

### `fastFirstSync`

Whether the first sync of a profile runs at full speed. Default `true`. A
first sync can have hundreds of thousands of files, and next to a person who
uses the device it took hours. With this key on, a user at the device slows
it down no more. It gets the ceilings that the idle boost has for the
processor and the network (`idleBoost.cpuPercent`,
`idleBoost.bandwidthPercent`) at once, also with the idle boost off. The
memory ceiling stays at `resourceLimits.memoryPercent`, and
`resourceLimits.concurrentTransfers` still holds.

These still slow it down, as any other sync: heat, the battery, Low Power
Mode, other programs that keep the processor busy, and a cloud that asks for
fewer requests. While nothing moves for 3 minutes, the usual limits hold.

The speed ends when each file that the first scan found had its turn. A
file that cannot sync does not keep it on, and neither does a file that a
program keeps changing. The limits of the device are one budget for all
profiles, so the others sync faster for that time too. A new folder for a
profile, and an answer to a question about one of its folders, begin a first
sync again.

`false` ends it at once, also in the middle. `vapor status` says when a sync
runs at full speed. A running daemon applies a change within a few seconds.

### `userActivity`

Who counts as someone at the device when the daemon gives no keyboard
and pointer signal: every Linux device, where Vapor reads no idle time
yet, and a daemon on a Mac that runs with no window-server session
(`vapor run` over SSH, a CI agent). The daemon of the installed service
on a Mac runs in your login session and reads the keyboard and
pointer, so there the key changes nothing; `vapor config set` says so
on a Mac, and the daemon logs it. Windows reads no input yet, and the
key changes nothing there either. Default `auto`.

- `auto`: what the device reads without a signal. A device with no
  desktop counts nobody; a Linux desktop counts someone.
- `always`: someone is at the device at all times. Sync runs at the
  pace it has while someone types (`throttled`), and the idle boost
  stays off. A first sync still runs at full speed (`fastFirstSync`). It
  slows sync and never stops it.
- `never`: nobody is at the device. The idle boost may run, under its
  own conditions.

A running daemon applies a change within a few seconds. The daemon
logs what the setting does on this device at start and at each
change. With `VAPOR_THROTTLE_INPUTS` set, the device's own readings are
not used, and neither is this key.

## Network

Vapor reaches a cloud over HTTPS. It trusts the certificate
authorities that ship with it and the ones your device trusts, so a
network that inspects traffic with a certificate of its own works when
that certificate is in the trust store of the system. After a
certificate of an unknown issuer, Vapor reads the authorities of the
system again, at most one time each 10 minutes, so an authority that
an administrator adds while Vapor runs is trusted with no restart.
Vapor logs one warning that names the server when its requests start
to fail on such a certificate, and one line when they get through
again.

A proxy needs no setting in `vapor.json`. Vapor reads `HTTPS_PROXY`,
then `ALL_PROXY`, with `NO_PROXY` for the hosts that go around the
proxy: that is how a server or a container names one. With none of
them set, it uses the HTTPS proxy of the system's network settings on
macOS, and follows a change of network within 30 seconds. A name in
`NO_PROXY` also stands for the hosts under it. The proxy is one that is
reached as `http://host:port` and opens a tunnel. A SOCKS proxy and a
proxy that is itself reached over TLS are not followed: Vapor logs one
warning and connects directly, as it did before it read these
settings.

On macOS the network settings can name a proxy auto-configuration
script (PAC) in place of a proxy. Vapor reads the script at its
address (`http`, `https`, or a `file` address of the device, at most
1 MiB), or takes the text that the settings hold, and the system runs
it for each host that Vapor connects to, as `https://<host>/`. A read
gets 30 seconds in all, the lookup of the host of its address
included. Vapor
takes the first route of the answer that it can use: directly, or
through a proxy that the script names with `PROXY` or `HTTPS`. The
answer for a host is kept for 30 seconds, and the script is read again
after 30 seconds. A script that cannot be read, or that fails, gives
direct requests, with one warning, until the next read.

With automatic proxy discovery on (WPAD) and no script set, macOS finds
the address of the script itself: the one that the network announces,
else `http://wpad/wpad.dat`, also on a network that has no script.
Vapor follows a script that is there. An address that cannot be read,
or that gives a page that is no script, is no warning: requests go
directly, and the log says so in one line. A request waits at most 1
second for the first read of such an address after Vapor starts or the
proxy setting changes. The read goes on after that, and a script that
arrives late is used from the next request on. Vapor reads the address
again after 30 seconds, and no request waits for that: requests follow
the last script, or go directly, until the read ends.

The system runs a script in a process of its own, and nothing can stop
a script there. So Vapor runs one script at a time and waits 5 seconds
for its answer. With no answer by then, requests go directly, with one
warning, and no script runs for one hour. That text never runs again
while Vapor runs, unless its answer arrives late: a late answer ends
the hour and the warning at once. A script that never ends keeps one
core of the system process busy until the system ends it, which took
about 2 minutes in a test.
