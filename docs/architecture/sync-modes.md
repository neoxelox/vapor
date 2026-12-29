# Sync modes (directionality)

Vapor syncs a user-selected local directory against a user-selected cloud
directory. **Sync mode** selects *which direction* changes are allowed to
flow between the two. It is a core-runtime concept: the engine in `core/*`
owns it, and every surface (macOS app, `vapor` CLI, future Windows/Linux
apps) only reads and displays it.

This document is the authoritative design for the feature. The pipeline
mechanics are cross-referenced from `data-flow.md`; the intent and priority
are in `docs/plans/core.md §2.5`.

## The three modes

| `syncMode`  | Direction        | Source of truth | The other side is…            | Use case |
|-------------|------------------|-----------------|-------------------------------|----------|
| `two-way`   | local ⇄ cloud    | neither (peers) | an equal peer                 | normal bidirectional sync (default) |
| `pull-only` | cloud → local    | **cloud**       | a read-only replica of cloud  | read-only local copies / mirrors of a cloud folder |
| `push-only` | local → cloud    | **local**       | a read-only backup of local   | one-way backup of a local folder to the cloud |

- `two-way` is the default. Both sides are
  equal peers; divergence is resolved by the *keep-both* conflict policy
  (`data-flow.md §Conflict handling`).
- `pull-only` and `push-only` are **one-way** modes. The mode names describe
  the direction from the local device's perspective: *pull* brings the
  cloud down, *push* sends the local up.

## Semantics: strict mirror

One-way modes are **strict mirror**: the subordinate (non-authoritative)
side is driven to *exactly* match the authoritative source. This is a
deliberate product choice: a "read-only backup/copy" that silently
accumulates drift is not a faithful mirror. It is also a deliberate,
opt-in departure from Vapor's default data-preservation posture, so it
carries the safety requirements in §Safety.

A mirror removes only what it knows as synced, or what is extra and not
hidden. An entry on the other side that an ignore rule hides stays, in each
mode: also when something else of its name leaves this side, and when the
user answers a question about that name. The one exception is a folder that
the mirror removes. It goes with all that it holds, and a hidden entry in it
goes along.

### `pull-only` (cloud authoritative)

The local side is a read-only replica of the cloud folder. On the local
side the engine will:

- **Download** remote creates and edits to local (this is the normal
  remote→local apply path).
- **Delete locally** any file that was deleted on the cloud.
- **Revert** a locally-modified file back to the cloud's canonical content
  (the local edit does not propagate and does not survive).
- **Remove** local-only files that do not exist in the cloud folder.
- **Rename** a file or a folder on the local side when the cloud gave
  it another name or another place. When this device renamed the same
  entry too, the cloud's name stays and the local entry is renamed to
  it.
- **Never** upload, create, delete, or rename anything on the cloud.

### `push-only` (local authoritative)

The cloud side is a read-only backup of the local folder. Symmetrically,
the engine will:

- **Upload** local creates and edits to the cloud (the normal local→remote
  path), and only them: an upload compares the local file with the
  cloud object first and sends nothing when the cloud holds the same
  bytes (`data-flow.md` §Sync modes).
- **Delete on the cloud** any file that was deleted locally.
- **Overwrite** a remotely-modified file with the local canonical content.
- **Remove** cloud-only files that do not exist in the local folder.
  A folder removed on this device leaves the cloud with all that it
  holds, the files that do not sync included (a Google Docs file, a
  shortcut, a name that cannot be a sync path). No question comes
  first, as one does in `two-way` (`data-flow.md` §Decisions). A
  `cloud-only-files` question that is open when the profile changes
  to a one-way mode is withdrawn, and so is an answer to one that was
  not applied yet. In a cloud folder on a disk, a folder whose object
  that does not sync holds a mounted disk waits for the disk to leave.
- **Move** the cloud folder when its folder on this device gets
  another name or another place, with one move of the folder and no
  file sent again, and the cloud object of a file that gets another
  name or another place, with no transfer.
- **Put back** the content of a file that the cloud changed under a
  name that the mirror moves back, in the same moment, with no wait
  for a scan.
- **Move back** a cloud file or folder that got another name or another
  place in the cloud, with one move of the cloud object where the
  provider has an id for it. When this device renamed the same entry
  too, the cloud object is moved to the name on this device.
- **Never** download, create, delete, or rename anything on the local side.

### Interaction with the conflict policy

The *keep-both* conflict policy (`{stem}~conflict-{device_id}-{timestamp_ms}{ext}`)
applies **only in `two-way`**. In one-way modes there is a declared source
of truth, so divergence is resolved in favor of the authoritative side with
no conflict copy. This does **not** change the default: `two-way` remains
the default mode and *keep-both* remains its policy, exactly as
`AGENTS.md §4` requires. One-way strict mirror is a per-profile opt-in.

### Names and places

The mode also says whose name stays when both sides gave one file or
one folder another name or another place before either synced. No time
is compared. `two-way` keeps the name on this device and moves the
cloud object to it, `pull-only` keeps the cloud's, and `push-only`
keeps this device's. A change of capitals only follows the same rule.
The rule covers names and places, never content: `data-flow.md` §A
name or a place that the cloud changed.

### Interaction with loop prevention and deletions

- **`self_write_cache`** is orthogonal and still active in every mode. It
  suppresses the daemon from reacting to changes it just wrote itself
  (`data-flow.md §Loop prevention`). One-way gating decides *whether* a
  direction produces work at all; the self-write cache decides whether a
  given observed change is an echo of Vapor's own write.
- **Deletions** rest on the sync index in every mode. Strict mirror
  *uses* deletion propagation as a first-class outcome (that is the
  point): what the source no longer has is removed from the other side,
  and the index row of the path is the evidence that it was synced.
- **A change of mode** applies to the work that waits too. A revert that
  `pull-only` queued and did not run yet runs under the new mode: under
  `two-way`, a file that the user removed in that time is a removal made
  on this device. The index row is the evidence, and the cloud copy goes
  to the trash of the provider.

## Where it lives in the pipeline

`syncMode` is carried on the sync scope
(`core/daemon/src/sync_directories.rs` `SyncScope`) and on each
profile's resolved settings. The engine consults it at these points (see
`data-flow.md`):

- **Local→remote suppression** (`pull-only`): local watcher events do not
  produce upload / remote-delete / remote-rename intents. A local edit
  instead schedules a *restore-from-cloud* reconcile of that path so the
  replica converges back to the source. The restore downloads nothing
  for a file that still holds what the index row last saw while the
  cloud object does too (`data-flow.md` §Sync modes): an event that
  changed no byte costs a stat and, for a file with a new time, a read
  of the file on a worker. An edit here that keeps the size and the
  time of the file is not undone, by an event or by a scan.
- **Remote→local suppression** (`push-only`): the remote poll/apply pipeline
  does not write, delete, or revert anything locally.
- **Strict-mirror reconcile**: whole-scope and subtree reconcile compare the
  two sides and, in one-way modes, actively delete/revert the subordinate
  side to match the source.

Because the gate is a property of the scope/profile and not a special code
path per operation, deletion, rename, and edit all flow through the same
mode check: there is no operation that can bypass it.

## Profiles integration

`syncMode` is a **per-profile, categorical** setting (unlike `resourceLimits`
/ `idleBoost`, which resolve by MIN-lowering):

- The top-level `syncMode` in `vapor.json` is the **default** for any profile
  that does not set its own.
- Each profile may override `syncMode` with any of the three values. There is
  no lowering/merging: the profile's value wins outright for that profile.
- Different profiles on the same device may run **different** modes
  concurrently. This is what makes the headline use case work: keep several
  independent **`pull-only`** profiles, each mirroring the same cloud folder
  into a different local directory (or different clouds), to maintain several
  read-only backups/copies, while an unrelated profile stays `two-way`.
  A `pull-only` profile needs a local directory of its own: it removes every
  file that its cloud folder does not hold, so it is refused on a directory
  that another profile uses.
- Per-profile isolation follows the existing multi-profile rules
  (`data-flow.md §Multi-profile watch coordination`): one watcher per
  canonical local root, per-profile queues, shared workgate/throttle. A
  profile's mode only affects that profile's queue.

Classification: `syncMode` is **profile-override-capable**, not app-global.

## Safety

Vapor's "never lose data" guarantee is **scoped to `two-way`**. The one-way
modes deliberately trade it for a faithful mirror: strict mirror can
**overwrite and delete user data** on the subordinate side (`pull-only`
reverts local edits and removes local-only files; `push-only` does the
symmetric thing to the cloud), permanently, to match the source. That is the
whole point of the feature, so the protection is *informed opt-in*.
What can be undone, stated once for every document that needs it: the
local trash (`data-flow.md` §Remote to local) keeps what a mirror
removes on this device for `trash.retentionDays`, or until a download
needs its room (`data-flow.md` §Room on this device). An overwrite, on
either side, has no undo. A removal in the cloud has an undo on both
providers: Google Drive moves the file to its trash, and the
filesystem provider moves it to the trash of the cloud folder
(`.vapor/cloud-trash`), for `trash.retentionDays` or until an upload
needs its room (`data-flow.md` §Room in a cloud folder on a disk),
unless the user turned the trash off. A file whose name cannot be a
sync path goes there with its folder, under the same name, and waits
there as long as the other files. `vapor trash list` does not show it:
that command names each file by its sync path. In `pull-only` this
device restores no item of either trash, and does not empty or purge
the trash of the cloud folder: the cloud decides what the device has,
and the device deletes nothing in the cloud. In `push-only` an item of
the trash of the cloud folder comes back to the local folder, and the
mirror sends it; back in the cloud folder alone, the mirror would
remove it again (`data-flow.md` §Remote to local). With a `vapor.json`
that cannot be used, no mode is known, so the device restores nothing
and does not empty the trash of a cloud folder. The rules:

- **Opt-in, per profile.** A profile is `two-way` unless the user explicitly
  sets `syncMode` to `pull-only` or `push-only`. The mode is never inferred,
  and the default never deletes/overwrites to converge.
- **The warning is a decision the daemon holds the profile for.** A
  one-way profile does not sync until its warning is acknowledged. The
  daemon opens a `one-way-mode` decision (profile scope, option
  `enable`) that states, in plain language, that the one folder becomes a
  copy of the other, that its other files are deleted, and that this has
  no undo. A file that differs is overwritten, and nothing brings it back.
  A removed file does go to a trash. On this device that is the trash of
  Vapor, for the retention time or until a transfer needs its room; with
  the trash off it is gone. In the cloud it is the trash of the provider,
  for a limited time; a cloud folder on a disk keeps no copy with the
  trash off. The question does not say this: a user must not count on it.
  A surface that asks (`vapor init`, `profiles add`, and `profiles set`
  with `--json`) looks first into the folder that the mirror copies from,
  as a yes does. When nothing in it syncs, or the look could not read all
  of it, the question says so, and its evidence has the reason
  (`asksAgain`, `null` for the plain question). The daemon opens
  no question of its own before its first look too. Until that look has
  its answer, the profile holds, and the status names what it waits for:
  the folder, a cloud that cannot be reached, or a sign-in. A question that
  a surface opened before the daemon saw the profile stands, and the status
  names it. One limit: when the profile adopted the folder already, in another mode or by the
  answer `reattach`, or holds because nothing tells the folder from another
  one, the daemon asks the plain question at once, also when nothing in the
  folder syncs, and the yes, which looks, then opens the question that says
  so. The
  acknowledgement is recorded in the profile's state DB
  (`one_way.acknowledged`) for that profile, that mode, and that pair of
  roots; a change of any of the three asks again. A return to a mirror
  asks again too, after each change between the three modes: the other
  mode changed the two sides, or adopted a folder that this mirror never
  looked into, and the old answer does not cover that. The question
  about the pair before is withdrawn then, also when it names another
  local folder. `vapor
  decisions` and the app show the same question, so a hand-edited
  `vapor.json` cannot enable a mirror silently. `vapor profiles add
  --mode` shows the warning on a terminal and records a yes for the
  path as the daemon holds it; a daemon that composed the profile
  before the record landed withdraws its question when it finds the
  record. With no person at a terminal (`--json`, `--stdin`, or a
  script) the command asks nothing: it opens the question as `vapor
  init` does, and with `--json` it gives the question in its report,
  so that a surface can show it at once. `vapor init` asks after the
  start, when the profile is written. It opens the decision, or finds the one that the
  daemon opened: the look and the write are one transaction, so there
  is one question whoever asks first. The terminal shows the text of that
  question, and shows it again when the text changed before the answer. A
  yes on the terminal answers it
  as `vapor decisions resolve --mark` does, and the daemon applies the
  answer. With `--json` the question goes out in the report. A `vapor resume` does not lift the hold.
- **A folder that Vapor makes is no source of truth.** Vapor never
  makes the folder that a mirror copies from: the cloud folder of a
  `pull-only` profile, the device folder of a `push-only` one. A new
  folder is empty, an empty source says that every file is gone, and
  the mirror would then remove every file on the other side. A path
  with a typing error is enough for that. So the setup refuses such a
  path before the start (`vapor profiles check` gives the problem
  `folder-missing`), and the daemon waits behind the `root-missing`
  question, with no option. This holds at the first contact of a
  profile, for a folder that leaves between the start and the first
  look, for a path or a mode that changes while the daemon runs, and
  for a cloud folder path that the user sets later.
- **A confirmation is for the folder that was there.** The user gives it
  before the start, or while the daemon runs, and much can happen to the
  folder before the mirror copies from it. So one rule holds: a yes counts
  for the folder that is at the path when the user gives it, and only when
  that is the folder that the profile adopts later, or adopted before.
  `one_way::take_a_yes` and `one_way::settle_the_source` hold the rule. In
  the table, "a file" is a file that syncs, and "empty" is a folder in
  which no file syncs. A second object of one name in Google Drive does
  not sync.

  With no folder adopted yet, the yes keeps what tells the folder from
  another one (`one_way.confirmed_source` in the state DB): the number and
  the creation time of a folder on this device, or the mark of its volume,
  and the folder id in the cloud. The first contact compares, in the write
  that adopts the folder:

  | At the yes | At the first contact | Then |
  |---|---|---|
  | a folder with a file | the same one, with a file | the mirror runs |
  | a folder with a file | another folder, with a file | asks: it is not the one that you confirmed |
  | a folder with a file | a folder that nothing tells from another one | asks: Vapor cannot tell |
  | an empty folder, and the question said so | the same one, empty or with a file | the mirror runs |
  | no file in the part that could be read, and the question said so | the same one, with the same finding or with a file | the mirror runs |
  | an empty folder, and nobody says what the user read | a file came | asks: it had nothing to sync then |
  | no folder, no answer of the cloud, or a folder that nothing tells | a folder with a file | asks: Vapor cannot tell |
  | anything else | an empty folder | asks: it has nothing to sync |
  | anything else | no file in the part that could be read | asks: not everything could be read |

  A yes to a question that does not say that the folder is empty, while it
  is empty at that moment, records nothing: the command says that the
  question has another text now, and the next yes is for that one. "The
  question said so" needs a caller that names the text that the user read: a terminal that
  showed it, or `vapor decisions resolve --mark`. At the first contact a
  yes with no mark counts as one to a text that nobody read. After it, the
  number of the question that gives the reason is enough.

  A number stands for one text, because a user can read a question and
  answer it later by its number alone. A question whose text changes is
  withdrawn, and the new one has another number and another mark. While
  the text stays, the number stays too, also over the first contact.

  So one yes is enough for a folder that is empty on purpose. It is enough
  too when a disk is away and leaves an empty folder at its place, the
  question says that nothing is in it, and the user confirms all the same:
  the mirror then empties the other side (owner, 2026-12-26). When the disk
  is back before the first contact, its folder is another one, and the
  mirror asks.

  With a folder adopted, the command looks for that folder by its marker,
  by the record of a folder that took no marker, or by its id in the cloud:

  | At the path when the user says yes | Then |
  |---|---|
  | the adopted folder, with a file | the mirror runs |
  | the adopted folder, empty | runs when the question said that it is empty, and else asks so |
  | the adopted folder, with no file in the part that could be read | runs when the question said so, and else asks so |
  | another folder, no folder, or no answer of the cloud | the yes is refused |
  | the profile adopts the folder during the look | runs when a second look finds the same folder with the same finding, and the rows above allow it, and else the yes is refused |

  | In each case | Then |
  |---|---|
  | the profile has another mode or another root now than the question names | the yes is refused |
  | the user read another text than the one that fits the reason now | the question gets that text, and the next yes counts by these rows |
  | another folder comes to the path during one look | the look counts for no folder and as not all read |
  | after a yes that counts, the adopted folder gets empty | the mirror runs, as one that runs already does: to empty the folder is an act of the user |

  "Asks" is the question with the reason in its text (`one_way.asks_again`).
  The reason goes when the profile leaves the mirror. One limit: when the
  adopted folder is another one and has nothing to sync while a surface
  asks, the question says only the second. After a file comes, the next
  question of a surface is the plain one, and names the folder with no
  word about the doubt.
  A refused yes records nothing, the command says what to do, and the
  question stays open. After a yes that counts, the check of the roots
  holds the profile while another folder is at the path.

  It does not matter what came between the yes and the first contact, so
  no other event is recorded. A disk that is away at the start and comes
  back is the same folder: the profile waits, and the mirror runs when it
  is there. A folder that the system does not show is not one that is
  missing: the profile waits with the cause, and the confirmation stays.

  The rule has limits. An exact copy of a disk passes for the original,
  because the marker of Vapor and the mark of the volume are in the copy
  too: an old copy in the place of the disk that the user confirmed runs
  the mirror. A swap from one folder to another one and back within one
  look is not seen, and neither is a change of `vapor.json` in the
  milliseconds between the write of a profile and the record of its yes
  (`vapor profiles add`). In some cases the user answers one time more:
  after an answer that attaches another folder that is empty
  (`reattach`), because its question does not say that it is empty; for a
  look that takes about 8 seconds, where the reason can change between
  "empty" and "not everything could be read"; and in Google Drive when a
  folder and a file have one name, or when the check of one object fails.
  With no answer of the account in 10 seconds, a yes after the first
  contact is refused, and the user answers again. An open question that a
  build before wrote in other words, and for which the state holds no
  reason, keeps its words; a yes to it goes by the tables all the same.
- **What the look reads.** It ends at the first file that syncs, by the
  rules that a scan uses: the ones of `vapor.json`, and the ignore files
  of the device folder, for the cloud folder too. The
  marker of Vapor, its `.vapor` folder, and its temporary files do not
  count. Neither does what a system writes into a folder by itself
  (`OS_FOLDER_FILES`) or keeps at the top of a volume
  (`OS_VOLUME_RULES`), which a new, empty disk has, nor a `._` file, which
  macOS writes next to another file on FAT and exFAT. An ignore file that
  cannot be read hides its folder. A folder in the cloud counts for no
  file when this device has another disk at that place, or a folder that
  the system does not show. A cloud folder that fails two times while the
  root is listed is set aside. The look ends at 10 000 entries, or after
  20 requests in an account. When it found no file until then, or
  could not read a part, the mirror asks and says so. The daemon looks on
  a worker. `vapor decisions resolve`, `vapor init`, and `vapor profiles
  add` look before they record the yes. For a folder in an account they
  run `vapord cloud`, which can read the stored sign-in, and wait 10
  seconds at most. After 8 seconds that look answers with the folder and
  that it did not read everything, so a large folder or a slow link does
  not refuse each yes.
- **Another profile does not make it either.** Two profiles can share
  a local folder. While an enabled `push-only` profile copies from it,
  no other profile makes it at its own first contact: that one waits
  too, and names the mirror in its reason. The rule goes by the
  profiles of the moment, also for a profile that runs, so the folder
  is made when the mirror goes. The setup gives `folder-missing` for
  such a folder and names the mirror. A cloud folder that two
  profiles of one device share has no such check: the rule about the
  confirmation covers it.
- **The other side is made.** In `two-way` and `push-only`, a cloud
  folder path that names no folder is made and filled from the device,
  and in `two-way` and `pull-only` so is the device folder, which the
  cloud fills (`data-flow.md` §Root identity). For a new cloud folder
  path in `push-only`, the warning above asks again for the new pair of
  roots before anything is sent.
- **A missing source of truth is not made again.** When the folder
  that a mirror copies from goes missing (the cloud folder in
  `pull-only`, the device folder in `push-only`), the `root-missing`
  question offers no `recreate`. An empty folder made there would have
  the mirror remove every file on the other side. The profile waits
  for the folder, and the user can put it back or give the profile
  another folder or another mode. A `recreate` that reaches the daemon
  for that side anyway (a question of an older build) is refused and
  makes nothing. The other side of a one-way mode, and both sides of
  `two-way`, keep `recreate`: there the folder that is made is the one
  that the mirror fills (`data-flow.md` §Root identity).
- **Another folder is another pair of roots.** An answer to a
  question about a root adopts a folder with another identity:
  `reattach` on either side, and `recreate`. The merge with no deletion
  that such an answer asks for is a rule of `two-way`, and a mirror
  ignores it. So the answer ends the acknowledgement in the same write
  that records the new identity, and the profile holds behind a new
  `one-way-mode` question until the user confirms the mode again. An
  answer to the question about the pair before that is not applied
  yet goes with it. A stop of the daemon after the answer changes
  nothing: the next start holds too. A cloud folder of another
  provider at the same path is another pair of roots as well, and it
  asks again when the profile first reaches it. So is a local folder
  that nothing told from another one, when it takes its marker
  (`data-flow.md` §Root identity). Before that confirmation nothing is removed or
  overwritten; after it the mirror runs over the new pair. In a
  one-way mode the `root-replaced` question says so, and so does the
  `root-missing` question where it offers `recreate`. One switch to
  another folder keeps the acknowledgement: on Google Drive, the cloud
  root that two devices made at the same moment, when the device of
  the later folder merges it into the first one and takes that one
  with no question (`data-flow.md` §Root identity). The
  acknowledgement names the paths, and the folder made first is the
  one that the profile would have adopted if Drive had shown it at the
  first contact.
- **An unknown value stops the profile.** A `syncMode` the build does
  not know suspends that profile with the value in its reason. It never
  falls back to `two-way`, which would upload from a folder the user
  meant to keep read-only.
- **Observability.** Diagnostics/IPC expose each profile's `syncMode` and a
  count of mirror-driven reverts/deletes so the behavior is never silent.
  A `push-only` upload counts one revert when it lands over what the
  cloud held and this device did not last sync: an object that another
  writer changed or removed, or other bytes with no index row. An
  upload that sends nothing counts none. A `pull-only` download counts
  one revert when it lands over other bytes than the payload and than
  the last sync, or over a file that this device removed. A file that
  holds the bytes of the last sync or of the payload counts none, at
  any time: a first sync onto the same files and a touch count
  nothing. The download worker reads the hash of a touched file of the
  same size as one of those two, up to one hash step (8 MiB); a larger
  touched file counts, because nobody compared its bytes. While the
  throttle puts hashing on hold, the worker reads nothing: the download
  waits, staged, and lands and counts once a worker may read the file.

## Config surface

- **Key.** `syncMode` (string enum) in `vapor.json`. Values: `two-way`
  (default), `pull-only`, `push-only`.
- **Source of truth.** `core/shared/src/constants.rs` (`config::KEY_SYNC_MODE`
  + `ALL_KEYS`, and the `SyncMode` enum + its default). Mirrored in the Swift
  `VaporConstants` per `AGENTS.md §8.6`.
- **CLI.** `vapor config get|set syncMode <value>` validates against the enum
  and rejects unknown values with an actionable error (like the existing
  boolean/int typed keys). `vapor profiles add --mode <value>` sets it
  for a new profile.
- **Docs.** Documented in root `README.md` **Configuration**, this file, and
  `data-flow.md`.

## Testing

Covered by the daemon's integration tests and the e2e harness (S12 runs a
pull-only daemon end to end; S62 holds a one-way profile until its
warning is answered; S249 and S250 give a mirror a path with no folder
to copy from):

- `pull-only`: a local edit is reverted to the cloud canonical; a local-only
  file is removed; a cloud deletion removes the local copy; no upload ever
  occurs; an event at a file that holds the bytes of the cloud downloads
  nothing (S235; S236 with Google Drive, where the md5 of the Drive stat
  answers for a new version with the same bytes).
- `push-only`: a remote edit is overwritten by the local canonical; a
  cloud-only file is removed; a local deletion removes the cloud copy; no
  download ever occurs; a file whose bytes the cloud holds is not sent,
  and a renamed file is one move (S117 and S118 end to end).
- `two-way`: keep-both behavior is unchanged; one-way gates never fire.
- A name that both sides changed: `two-way` and `push-only` end under the
  name of this device, `pull-only` under the cloud's, for a folder, a
  file, and a change of capitals only (S87 for `two-way`).
- Mode change mid-run converges to the new mode's steady state.
- Mixed per-profile modes stay isolated (one `two-way`, several `pull-only`).
- `self_write_cache` still suppresses echoes in every mode.
- A one-way mode never activates for a profile without an explicit `syncMode`
  opt-in (never inferred).

## Cross-references

- Intent + priority: `docs/plans/core.md §2.5`.
- Pipeline mechanics + conflict/loop-prevention detail: `data-flow.md`.
- Safety invariant: `AGENTS.md §4`.
