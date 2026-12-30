# IPC Contracts

This document defines the transport-agnostic contract surface between every
Vapor app (`apps/macos`, future `apps/windows`, future `apps/linux`) or CLI
(`vapor`) and the Rust daemon (`vapord`).

The *transport* is platform-specific and covered by:

- `docs/architecture/macos/ipc-transport.md`: macOS (Unix domain socket;
  optional NSXPC wrapping).
- `docs/architecture/windows/ipc-transport.md`: Windows (named pipe).
- `docs/architecture/linux/ipc-transport.md`: Linux (Unix domain socket).

The contracts defined in this document are transport-agnostic: the same
schema, handshake, and skew matrix apply to every transport. The wire
format is JSON with a `u32` little-endian length prefix per frame; the
request/response envelopes are Vapor-specific tagged enums
(`{"kind": …, "payload": …}` / `{"outcome": …, "value": …}`), not
JSON-RPC.

## Contract versioning rules

The handshake (`hello`, its ack) and every data payload (the ack of
a control request, status, diagnostics, timeline) carry an explicit
`schemaVersion: u32` field at the top level. A bare method call and an
error body carry none: the handshake already agreed the protocol. Keys are camelCase and every value that names a
state or a choice is kebab-case (`run: {state: "running"}`,
`throttle: {state: "idle"}`), the same shape `vapor … --json` prints;
the values come from the vocabulary modules in
`core/shared/src/constants.rs`. The concrete version handshake and skew tolerance
rules below are the ones of a product whose app, CLI, and daemon ship together.

### Versions

Source of truth: `core/shared/src/constants.rs::ipc`
(`SCHEMA_VERSION_CURRENT`, `SCHEMA_VERSION_MIN_SUPPORTED`) and the payload types in
`core/ipc/src/protocol.rs`. The current version is 6 and the floor is 6:
no build speaks an older shape. Version 6 counts the entries that the
timeline left out for each profile, where version 5 gave one number
for all of them, so the two do not talk: the handshake refuses the
pair. Version 5 let a control `Call` name one profile.

A field added inside a version is optional, so a peer of the same
version that predates it reads the frame. That is right for an answer,
where a field the reader does not know is only not shown. A field
that narrows a request takes a new version, because a peer that does
not read it does more than was asked. A read is the exception where the
answer says what it is: `after` of a `Timeline` call narrows the answer,
a daemon that predates it gives everything, and `continues` is then
`false`.

### Handshake

- On connection, the app sends a
  `Hello { schemaVersion, supportedMinVersion, clientId }` request.
  The daemon responds with
  `HelloAck { schemaVersion, supportedMinVersion, serverId }`.
- If `app_schema_version < daemon.supported_min_version` or
  `daemon_schema_version < app.supported_min_version`, the handshake fails
  with `IncompatibleVersion { peerVersion, requiredMin, localVersion }`. The
  daemon logs "Refused an IPC client" at INFO with the client's name and
  both versions, and the client surfaces an actionable "update Vapor"
  state. The daemon does not accept further requests from that session.
- If both sides are within their supported window, the session proceeds. No
  per-request version negotiation is required after the handshake.

### Field omission tolerance (forward compatibility)

- **Unknown fields on the receiving side are ignored, not rejected.**
  Daemon-N receiving a request serialized by app-(N-1) may see fewer fields
  than the current N schema defines; missing fields take type-specific
  defaults: numeric = `0`, boolean = `false`, string = `""`, optional =
  `None`, array = `[]`. Unknown fields added by a newer peer are
  discarded.
- **Response field omission is symmetric.** App-(N-1) receiving a response
  from daemon-N applies the same defaulting rules for fields it does not
  know about.
- **Additive-only is preferred.** Within a schema version, breaking changes
  (field removal, type change, semantic reinterpretation of an existing
  field) require a new `schema_version` bump and a new `supported_min_version`
  floor on the side that can no longer interpret the old shape.

### Removal policy

- Removing a field, or changing its type or meaning, needs a
  `schemaVersion` bump and a floor (`supportedMinVersion`) at the bump.
- The app, the CLI, and the daemon ship in one artifact, so a removal
  ships in one step. The release notes call out the breaking
  shape change.

### App/daemon skew matrix

The supported skew is `|app_schema_version - daemon_schema_version| <= 1`.
Concretely:

- `app-N` ↔ `daemon-N`: fully supported.
- `app-N` ↔ `daemon-(N-1)`: supported if
  `N-1 >= app.supported_min_version`. App omits N-only fields on send;
  daemon returns N-1 responses that the app defaults missing fields on.
- `app-(N-1)` ↔ `daemon-N`: supported if
  `N-1 >= daemon.supported_min_version`. Daemon defaults missing fields on
  receive; app ignores N-only fields in response.
- `|N - M| >= 2`: not supported; handshake returns `IncompatibleVersion`.

### Payload size bounds

- Every frame declares its length in the `u32` prefix and is bounded at
  the framing layer at `MAX_PAYLOAD_BYTES`
  (`core/shared/src/constants.rs::ipc`, default `4 * 1024 * 1024`). An
  oversized declaration is answered with the `PayloadTooLarge` error
  response (carrying the declared size) before any allocation or
  deserialization attempt, then the session is closed.
- Every answer is one frame. The timeline answer keeps the newest
  events that fit in half of a frame, and the newest files of each
  profile that fit in three eighths of one, shared so that a busy
  profile takes only what the others leave. It sets `truncated: true`
  when it left out entries that the daemon still holds.
  `timelineLimit` (at most 10 000) bounds each list itself. The
  diagnostics answer is bounded too and has its own `truncated`. An
  answer that still does not fit in a frame goes as a short `Backend`
  error that gives its size and the limit, and the session goes on.
- Server-side connection hygiene: at most
  `MAX_CONCURRENT_CONNECTIONS` concurrent sessions are served (excess
  connections are dropped at accept), and a session idle longer than
  `CONNECTION_IDLE_TIMEOUT_MILLIS` is reaped.

## Contract groups

### Status

The daemon as a whole, then one row per profile (`StatusResponse` and
`ProfileStatus` in `core/ipc/src/protocol.rs`):

```json
{
  "schemaVersion": 5,
  "daemon": "vapord/0.2.0-alpha.3",
  "provider": "gdrive",
  "run": { "state": "running", "reason": "watching ~/Vapor" },
  "throttle": { "state": "idle", "reason": "idle, plugged in, and cool" },
  "reconcile": { "state": "idle", "detail": "" },
  "queued": 0,
  "failed": 0,
  "blocked": 1,
  "blockedFiles": [
    { "profileId": "main", "path": "/Users/sam/Vapor/locked.txt", "action": "upload",
      "reason": "cannot stat local file: Permission denied", "attempts": 7, "nextAttemptMs": 1795364849500 }
  ],
  "decisions": 1,
  "mirror": { "reverts": 0, "deletes": 0 },
  "waitingForWriter": { "local": 1, "cloud": 0 },
  "pauseProblem": null,
  "restartRequired": null,
  "keepsAwake": false,
  "resources": {
    "cpu": { "limitPercent": 15, "usedPercent": 2 },
    "memory": { "limitPercent": 10, "usedPercent": 1 },
    "bandwidth": { "limitPercent": 25, "usedKbps": 0, "uploadCapacityKbps": 40000, "downloadCapacityKbps": 300000 },
    "idleBoost": { "state": "off", "reason": "user idle for 12s of the required 300s" }
  },
  "profiles": [
    {
      "id": "main", "name": "main", "provider": "gdrive", "syncMode": "two-way",
      "run": { "state": "running", "reason": "watching ~/Vapor" },
      "throttle": { "state": "light", "reason": "on battery" },
      "reconcile": { "state": "idle", "detail": "" },
      "queued": 0, "failed": 0, "blocked": 1, "decisions": 1,
      "decisionsRevision": 1795364849500,
      "mirror": { "reverts": 0, "deletes": 0 },
      "suspended": false, "signInRequired": false,
      "localRootUnknown": false, "localRootFull": false,
      "unreadRules": 0, "cloudUnreachable": false,
      "ignoredPaths": 214,
      "otherVolumeFolderCount": 1, "otherVolumeFolders": ["/Users/sam/Vapor/Backup"],
      "waitingForWriter": { "local": 1, "cloud": 0 },
      "requests": [
        { "kind": "list", "sent": 24, "rateLimited": 0, "failed": 0 },
        { "kind": "upload", "sent": 400, "rateLimited": 1, "failed": 0 }
      ],
      "smallLanes": { "width": 12, "floor": 4, "cap": 24 },
      "round": {
        "first": true, "files": 31310, "done": 1204, "counting": false,
        "bytesLeft": 9126805504, "secondsLeft": 5400, "fullSpeed": true
      }
    }
  ]
}
```

- `run.state` is one of `starting`, `running`, `paused`, `error`, and
  `unconfigured`. `unconfigured` means the daemon is up and has no
  profile to run: none is set, or every one is disabled. It syncs
  nothing, creates no folder, and `run.reason` names the command that
  helps. A `vapor.json` that does not parse is `error`, with the
  problem as the reason. So is an entry of `profiles` that the daemon
  skips, such as one with no valid id, also next to a profile that
  runs: the entry has no row in `profiles`, and the reason names it. A
  disabled entry counts for nothing here.
  `starting` covers a profile's first check of its
  cloud folder, which runs on a worker so the socket answers at once,
  and the wait while the cloud cannot be reached for now (no route, a
  rate limit, a server error): the reason names the cause, and the
  check runs again each minute. A cause that does not go away by
  itself is `error`. A `running` profile whose check of the cloud
  folder cannot reach the cloud stays `running`, and its reason says
  so until a check gets through.
- The daemon-wide `run.state` is the most severe profile's; `run.reason`
  is the daemon's pick (a suspended profile names itself first,
  otherwise the first profile in that state that gives a reason). A
  profile's `run.reason` says what is watched, what blocks sync, or which
  decision it waits on; the throttle reason is separate and never
  overwrites it.
- `throttle.reason` always belongs to `throttle.state`. A state that
  the daemon holds for its minimum time after its cause ended gives the
  reason for which it was entered, in the past tense, and adds that it
  is held for a few more seconds ("user activity was active; held for a
  few more seconds"). It never gives the reason of the state that comes
  next.
- `decisions` counts open decisions, conflicts included
  (`conflict-resolution.md`). A question can offer no option: a
  `root-missing` question for the side that a one-way mode copies from
  (`sync-modes.md`). It counts as open, its `options` list in `vapor
  decisions list --json` is empty, and it closes by itself when the
  folder is back or the profile gets another folder or another mode.
  The shape of an option there, with the `loss` that a surface reads
  before it asks for a confirmation: `data-flow.md` §Decisions.
- `decisionsRevision` on a profile row is a number that goes up at each
  change of a question of this profile: one that comes, is answered,
  opens again, gets other words, or ends. A surface compares it only
  for equality, and it is 0 before the first question. It covers what
  the state database holds of the questions: which are open, and their
  words, options, and evidence. It does not cover what `vapor
  decisions list` derives at the read, so the `loss` of an option, the
  `mark`, and a conflict that is settled on disk can change with the
  same number.
- `blocked` counts the files that cannot be synced for now: a queued
  item that failed `BLOCKED_AFTER_ATTEMPTS` (5) times in a row, with the
  tries minutes apart (a file that cannot be read, a target that is
  locked, a cloud that does not answer), or that was put back that many
  times to wait for other work (a folder whose entries have to leave
  first). Failed tries and waits count together here and in `attempts`.
  Looks that only waited make an item blocked once it waits 2 minutes
  (`BLOCKED_AFTER_WAIT_SECONDS`). They are not part of `queued`,
  so a surface does not show "syncing" for them. Work in a folder whose
  ignore rules are not known counts at once, with no try, and the folder
  itself is one item (`data-flow.md` §A folder whose ignore rules are
  not known). Such an item has no `nextAttemptMs`: it goes on when Vapor
  can read the rules, and `reason` says what stops that. A deletion that
  waits
  for the cloud to stop removing spends no try and never counts
  (`data-flow.md` §Remote to local). Nor does a transfer that waits for
  room, in the cloud or on this device (`data-flow.md` §Room on this
  device): the run state names it. `blockedFiles` names
  the first ten with the reason of the last try and the time of the
  next one; `vapor blocked` lists all from the state database, and the
  work that Vapor stopped trying (`failed`) after them. A cloud folder that a scan
  cannot list is there too, with the action `reconcile` (`data-flow.md`
  §A cloud folder that cannot be listed). A new event for the path, a
  `vapor reconcile`, and an answer about the path make the next try due
  at once.
- `round` has the numbers of the sync that goes on. It is there from the
  moment when the profile has a file to sync until it had none for 10
  seconds, and absent at rest, for a profile that does not run, and from a
  daemon of an older build. `queued` says what waits now, and `round` how
  far the sync is:
  - `files` is all that came into the queue since the round began, and it
    never gets smaller. A file that changes again after it was done counts
    again, and one that is asked for again while it runs does not. `done`
    is what left the queue. The rest waits, runs, or cannot sync.
  - `counting: true` means that a scan can still find files, so `files` is
    not all of them. A surface shows no total and no time then. A scan that
    is due later than in 10 seconds, or that is blocked, does not count.
  - `bytesLeft` counts the files whose size is known and whose last try did
    not fail. A transfer that runs counts with what it has left.
  - `secondsLeft` is the time at the speed of the last 5 minutes. It is
    absent while `counting`, in the first minute, while nothing moves, and
    while a full cloud or a full device holds files back.
  - `stillSinceMs` and `stillReason` come when files wait and no file ended
    and no byte moved for 3 minutes (`SYNC_STANDS_STILL_SECONDS`): since
    when, and what holds the profile, or else the error that most of the
    waiting files have. They go with the next byte. They come too when no
    file waits and a scan stands still, because somebody stopped it or it
    waits for its next try.
  - `first: true` is the first sync of the profile, from its first contact
    until nothing waits that goes on by itself, after a whole scan. Then
    `done` is each file in the sync index, and `files` is these and the
    waiting ones that have no row there, so a restart of the daemon loses no
    number. The state database keeps that it is over (`first_sync` in
    `state_entries`). A first contact that starts anew, with another folder
    or after an answer about a root, is a first sync again.

  - `fullSpeed: true` means that this first sync runs at full speed now
    (`data-flow.md` §A first sync at full speed). It is `false` while
    something slows it down (heat, the battery, a busy device), and when the
    setup got a no.

  Why it counts this way:
  `docs/specs/2026-12-29-numbers-of-a-long-sync.md`.
- `keepsAwake: true` means that Vapor holds off the sleep of the device now:
  files move, it is plugged in, and `keepAwake` is on (`data-flow.md` §Awake
  while files move). It is always `false` on Linux and Windows, and absent
  from a daemon of an older build.
- `suspended: true` means the profile is not syncing: it was stopped by
  its configuration or by repeated failures, or its local root is
  missing and Vapor waits for it (`run.reason` says which). A profile
  that could not be composed at all is listed the same way.
  `signInRequired` means the provider refused its sign-in.
  `localRootUnknown` means the local folder takes no root marker, and
  nothing else tells it from another folder (no creation time, on a
  volume with no mark): nothing syncs until the folder takes the marker
  one time, and `run.reason` says why and what to do. `localRootFull`
  comes with it when the cause is a disk with no room: the hold ends
  when the disk has room (`data-flow.md` §Root identity).
  `unreadRules` counts the folders that wait until Vapor can read their
  ignore rules (`data-flow.md` §A folder whose ignore rules are not
  known). It is the whole number, where `blockedFiles` names a few, and
  the local folder itself counts as one. `cloudUnreachable` means that
  the last look at the cloud folder could not reach the cloud, also
  while `run.state` is `running`. `refusedFolder` names the local folder,
  or a cloud folder on a disk, that the system does not let Vapor read:
  `{ "path": "/Users/sam/Documents/Vapor", "by": "macos" }`. `by` is
  `macos` for a privacy rule, which a person changes in System Settings,
  or `permissions` for the ones of the folder. It is absent for a profile
  that can read both. A field is absent while nobody knows
  it: `unreadRules` until the ignore files were read once after a start,
  and both for a profile that does not run and from a daemon of an older
  build, as in the minute after an update. A surface takes that as not
  known, and not as zero or as reachable.
- `throttle` on a profile row is the state and the reason of the
  throttle of that profile. Each profile has its own controller, so a
  row can differ from the `throttle` at the top. A profile that does not
  run has no `throttle`. The ceilings are one budget for every profile:
  `resources` is at the top only.
- `reconcile.state` is `idle`, `waiting` (a scan is queued and `detail`
  says what it waits for, or a folder that took a burst waits for its
  scan and `detail` says how many changes it holds and when the scan
  starts), or `running` (`detail` names the root).
- `resources.bandwidth.usedKbps` is the measured rate of the last
  seconds. The two capacities are what the daemon measured for each
  direction of the link, and are absent before the first measure.
- `ignoredPaths` is the number of local paths the ignore rules kept out
  of the last whole-scope scan, absent before the first scan.
  `vapor ignored` lists them.
- `otherVolumeFolderCount` counts the folders that the scans left out
  because they are on another volume than their sync folder: a disk
  mounted inside the local folder, or inside a cloud folder that is a
  folder on this device. A folder stands for everything under it. A
  whole-scope scan counts them again, and a scan of one folder sets
  again what is at or under that folder. No event says that a disk
  came or left, so the daemon also checks at the pace of the root
  checks (every 15 seconds) that each folder is still on another disk,
  and finds a disk mounted inside the local folder by the list of the
  mounts. A folder whose disk left is scanned, so what the disk hid
  syncs. The count is absent before the first whole-scope scan.
  Two fields keep the status small: the count is the whole number, and
  `otherVolumeFolders` names the first of the folders by path, at most
  `STATUS_OTHER_VOLUME_FOLDERS_MAX` (10). A folder of this device has
  its path here, a folder of the cloud side its path under the cloud
  folder. `vapor ignored` lists those of this device with its own walk
  and adds those of the cloud side that the daemon names; when the
  daemon counts more than it can name, it says so.
- `waitingForWriter` counts the files that change with no pause as long
  as their quiet window: `local` on this device, where the debounce
  holds them, and `cloud` in the cloud folder, where the provider's
  changes feed holds them. A file counts once it has waited longer
  than the longest quiet window, `MAX_DEBOUNCE_WINDOW_MILLIS` (8 s),
  and while its writes go on, so a file that is written for a moment
  never counts. Such a file has no queue row: it is in neither
  `queued` nor `blocked`, and it syncs once its writes pause. A file
  that would not sync (an ignore rule, a disk on this device) is not
  counted, and `cloud` is 0 while the profile does not read the
  changes feed (paused, `Suspended`, or a root away). The top-level count is the
  sum of the profiles. A provider whose feed reports only finished
  versions counts no `cloud` file.
- `requests` counts the requests that the provider of the profile sent
  to its cloud since the daemon started, one row for each kind with a
  request: `list`, `get`, `download`, `upload`, `create`, `update`,
  `delete`, `changes`, `other` (`constants::request_kind`). `sent`
  counts every request, `rateLimited` those that the cloud refused for
  its rate limit or its quota, and `failed` the other failures and the
  requests with no answer. A request with no answer counts also when it
  never reached the cloud (no network): the transport cannot tell it
  from one whose answer was lost. A request that is sent again after a refresh
  of the sign-in counts twice. The list is absent for a provider whose
  calls are no requests (a cloud folder on a disk). Status reads the
  counts from memory.
- `smallLanes` is the width of the lanes of small work of the profile,
  for a provider that paces them by the rate-limit answers of its
  account (`data-flow.md` §User resource budgets, Small transfers): the
  `width` in effect, the `floor` (the upload slots in effect), and the
  `cap` that those slots allow. A retry slowdown and a
  `concurrentTransfers` ceiling close the lanes, and all three are the
  slots then. The object is absent for a provider that does not pace
  its lanes.
- The daemon-wide `provider` is the configured provider of the profile
  whose state is reported, and `throttle` comes from a profile that is
  running, never from a suspended one's stand-in.

### Provider / auth

- `signInRequired` on a profile row is the auth state the daemon
  serves. `vapor auth status` reads the secret store itself, so it
  answers with the daemon stopped.

### Lifecycle

- Not served over IPC. `vapor service status --json` reads the
  auto-launch setting, the service state, and the crash-loop state
  from `core/lifecycle`, with the daemon running or not. Its `answers`
  key is the one thing it asks the socket: whether a daemon whose
  process runs answers a handshake. A `vapor.json` that cannot be read
  does not end it: `autoLaunch` is then `true`, `autoLaunchAgrees` is
  `null`, and `note` gives the reason. `messages` has the names of the two
  messages that the daemon of this install sends to an app (`state` and
  `progress`), with a daemon that runs or not. It is `null` on a host that
  sends none. When each one goes out: `docs/architecture/macos/app-lifecycle.md`.

### Controls

- `Pause` / `Resume`, `Reconcile` (the user's on-demand scan), and
  `SignInChanged`. Each answers with an `Ack`. Settings are not an IPC
  control: `vapor config
  set`, the app, and `vapor service` write `vapor.json`, and the daemon
  reloads it.
- A control is for every profile, or for one: the `Call` payload takes
  an optional `profile` (`{"method": "Pause", "profile": "work"}`).
  A name the daemon has no profile for changes nothing: the `Ack` has
  `accepted: false`, and its `note` lists the profiles there are. A
  `Resume` with no profile ends every pause. A `Resume` for one
  profile while the whole daemon is paused resumes that profile and
  leaves the others paused. A profile that was paused by name and is
  composed again (a retry, a configuration reload) starts paused. A
  request for every profile replaces the requests for one profile
  that came before it and were not applied yet. A `Pause` or a
  `Resume` for a profile that does not run now (it is suspended) is
  accepted and holds when the profile runs again; a `Reconcile` or a
  `SignInChanged` for it is not accepted, and the `note` gives the reason
  the profile does not run. The daemon still drops the sign-in that it
  has in memory for the looks of a profile that is held for the cloud
  folder of another one. A profile with `enabled: false` is not a profile
  the daemon has.
- `SignInChanged` says that the secret store holds another sign-in of
  the profile, or none. `vapor auth login`, `vapor auth logout`, and a
  `vapor init` that signs in a profile of an install send it after their
  write. The daemon uses the sign-in that it has in memory
  for no request that begins after that, so an upload on its way stops at
  its next part, and it asks the cloud for the root of the profile at
  once: a sign-out puts the profile on hold, and a sign-in ends the hold.
  The payload names the profile and never holds a secret. `vapor auth
  logout` then reads `Status` for up to 5 seconds, until the profile has
  `signInRequired`, so a status right after the command is true. A daemon
  of an earlier build answers `MethodNotFound`. The command ends as well
  then, with no wait, and such a daemon finds the change by itself within
  about half a minute, as one that does not answer.
- A `Call` that names a method the daemon does not know is answered
  with the `MethodNotFound` error and the name.

### Timeline

- `Timeline` returns the recent activity: `entries` of
  `{sequence, timestampMs, kind, message, profileId}`, newest last,
  `truncated`, `olderEvents`, `olderFiles`, `cursor`, and `continues`.
  `sequence` counts up
  over every entry of one run of the daemon, so it orders the entries
  and tells two of them apart. `profileId` is `daemon` for an event of
  the whole install, and no profile can have that id.
- The answer merges two kinds of list by `sequence`: one list of events
  for the whole daemon, and one list of synced files for each profile.
  Each list keeps `timelineLimit` entries of its own, so a large sync
  pushes no event out. A profile that leaves the configuration takes
  its list of files with it.
- `olderEvents` and `olderFiles` map a profile id to the number of its
  events, and of its synced files, that are older than those in the
  answer: the list dropped them when it was full or when memory was
  short, or the answer had no room for them. The daemon counts every
  entry that a list takes, so the numbers are exact. `daemon` counts
  the events of the whole install. A profile that lost nothing is not
  in the map. `truncated` says only that the answer left entries out
  to fit one frame.
- `cursor` names the end of the answer. A call with it as `after` gets
  only the entries that came later, and `continues: true`. The older
  counts leave out what the reader has already, so the reader knows how
  many entries of each list the daemon still holds, and drops the oldest
  ones above that. What it has then is what a whole answer gives. The
  answer has everything, and `continues: false`, when the daemon cannot go
  on from the cursor: it started again, a list dropped an entry that the
  reader does not have, a profile left the configuration, or the new
  entries do not fit in one frame. A cursor has no other meaning for a
  reader.
- `kind` is one of `run-state`, `throttle`, `profile`, `config`,
  `decision`, `conflict` (a file Vapor kept both versions of; the
  message names it, and says how many more when a tick made several),
  `collision`, `file` (below), `failure` (work that failed for good;
  the message names the first path and counts the rest), `reconcile` (a
  scan of the whole folder; a scan of one folder gives none),
  `feed`, `cloud-root`, `sign-in`, `cloud-full`, `device-full`
  (downloads wait for room on this device; one entry when the wait
  starts and one when it ends), and `trash-room` (the oldest days of
  Vapor's trash went to make room for a download; the message says
  how many days and how many bytes) (`constants::timeline`).
- `path` is the file that an entry is about, relative to the local
  folder of the profile, with `/` between the names. An entry of the
  kind `file`, `conflict`, or `failure` has it, and its `message` names
  the file the same way.
- An entry of the kind `file` is one file that synced, and it has
  fields that no other kind has. `direction` is the side that changed:
  `up` for the cloud, `down` for this device. `action` is `added`,
  `changed`, `moved`, or `removed`. `oldPath` is the place that a moved
  file had. `size` is the size in bytes of a file whose content was
  transferred. `folder: true` marks a folder that moved, or that left
  this device, as a whole. `twin` marks the removal of another file
  with the name of `path`, and the file at `path` is still there:
  `equal` when both held the same, `other` when the user chose the one
  that stays. `message` says the same in words, with the cause of a
  removal and of a mirror revert.
  What gives a row, and what gives none: `data-flow.md` §Control and
  observability.

### Statistics

- `Stats` returns what the daemon counted about its own work and did not
  write to `state/statistics.sqlite` yet: `written` and `rows` of
  `{profileId, spanSeconds, beganMs, counts}`. A row with an empty
  `profileId` counts the whole daemon. `counts` has the form of the file,
  with short keys and nothing that is zero
  (`core/shared/src/statistics.rs`, `Counts`).
- A reader adds these rows to the ones of the file. `written` is the
  number of the last write that is in the file. When the file has a later
  one, a write came in between, some rows are in both, and the reader asks
  again.
- The daemon judges nothing. The reader asks `core/shared` for the
  summary, so the answer is the same with a daemon and with none.
- No row has room for a path or a name.

### Diagnostics (per item of work)

- For each queued or in-flight item the daemon exposes `id`,
  `profileId`, `path`, `action`, `stage`, `elapsedMs` (time in the
  stage), `attempts`, `error` (the last one), and a human-readable
  `reason` it is not moving (for example "hash workers 2/2 and read
  tokens 1/1 in use", "retry backoff active (attempt 3); next try in
  4 min"). This is the data source for the "why is this stuck"
  surface.
- `action` says what the item does (`constants::intent::ACTION_*`):
  - `upload` / `download`: content moving to or from the cloud.
  - `rename`: a local rename carried to the cloud.
  - `local-delete`: a delete made on this device, carried to the cloud.
  - `cloud-delete`: a delete made in the cloud, applied on this device.
  - `reconcile`: a subtree the reconcile walk still has to compare.
  - `compare`: another file with the size and the time of the synced
    one, which is read on this device and sent only when its content
    differs.
- `stage` says where it is (`constants::intent::STAGE_*`). Two values
  describe the durable queue, the rest mirror the staged executor:
  - `queued`, in the durable queue, waiting to be leased.
  - `retrying`: hit a transient or rate-limited failure and waits out
    its backoff; it reads `queued` again once the backoff elapses.
  - `planning`: leased and in the planner.
  - `waiting-to-hash`: planned, waiting for a hash permit (workgate cap
    exhausted, or the throttle disallows hashing).
  - `hashing`: being hashed.
  - `waiting-to-upload`: hashed (or needing no hash), waiting for an
    upload permit, or for another upload that looks for the cloud folder
    of the file or makes it. The reason says which.
  - `uploading`: being uploaded.
  - `waiting-to-download`: a cloud change waiting for a download permit.
  - `downloading`: being downloaded.
- Diagnostics also expose `suppressedEchoes` (the daemon's own writes
  seen again and skipped, loop prevention at work) and the
  `BoundedFsEventRecorder` drop count as `droppedEvents`, so users can
  detect prolonged callback-vs-
  runtime backpressure (a non-zero value means raw fs-watch callbacks pushed
  faster than the runtime drained, and some events were dropped at the
  queue boundary rather than allowed to grow the queue without bound).

## Test matrix

The IPC implementation must include:

- Handshake: `app-N ↔ daemon-N`, `app-N ↔ daemon-(N-1)`,
  `app-(N-1) ↔ daemon-N`, and `|N - M| = 2` negative case (expects
  `IncompatibleVersion`).
- Field omission: request serialized without an N-only field is handled by
  daemon-N without error and uses default values.
- Unknown field: request carrying a synthetic `futureField` is handled
  without error.
- Payload bounds: a `payload_bytes` value above the cap is rejected before
  deserialization.
- Timeline bound: an answer that would pass the frame cap keeps its
  newest events and the newest files of each profile, sets
  `truncated`, and counts the other files in `olderFiles`.
- Transport matrix: the same test cases run on every supported transport
  (UDS on macOS/Linux, named pipe on Windows).
