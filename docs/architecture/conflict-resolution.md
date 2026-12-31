# Conflict surfacing and resolution

How keep-both conflicts become visible and how they get resolved, across
every surface. The *creation* mechanics (suffix template, determinism,
a deletion against a change) live in `data-flow.md §Conflict handling`; this
document owns everything that happens after a conflict copy exists.

## Who keeps the name

The cloud settles it. When a file is edited in more than one place
before the edits sync, the first edit to reach the cloud stays under the
file's name. Each device whose edit lost the race finds the cloud
changed under it, moves its own edit to a copy named after itself, and
takes the cloud's version under the name. Three devices editing
`report.md` at once leave `report.md` and two copies:

```
report.md                                  the edit that reached the cloud first
report~conflict-macbook-air-1731500000000.md   macbook-air's edit
report~conflict-mac-studio-1731500004000.md    mac-studio's edit
```

At a first contact there was no race: two folders meet that never synced, or
both devices made a file of the same name. The newer version keeps the name
there, and the older one stays next to it. When the older one came from the
cloud, its copy is `report~conflict-older-<ms>.md`. The time in that name is the
one at which it was written. When the daemon ended right after it made that copy,
the next landing takes it and makes no second one.

One more case has no device that lost the race. Two uploads of one file can
land in the same moment, each having checked the cloud before the other
wrote. The later one then replaced a version that its device never saw.
The provider keeps that version as `report~conflict-replaced-<ms>.md`:
`replaced` stands where the device id goes (`data-flow.md` §Conflict
handling). It is a version of the file like any other copy. On Google
Drive the copy is made after the upload, at a later poll of the changes
feed. A daemon that stops in between makes it after its next start,
one time. So does a daemon that stopped before it stored the outcome of
the upload: at its next start it knows its own write in the cloud by the
tag on the file, and the check for a replaced version is made from
there.

The copies sync like any file, so every device ends up with the same
three files under the same names. Which version holds the name does not
depend on the device you look from.

One writer gets no copy after a stop. A daemon can stop after its
upload reached the cloud and before it stored the outcome, and the user
can save the file again before the next start. The two sides then
differ from what was last recorded, but the edit in the cloud is this
device's own: the device recorded that upload, its op-id and its
content, before it went out. The newest save goes over it, guarded, and
holds the name on both sides (`data-flow.md` §Conflict handling). A
copy is made when somebody else wrote (another device, or a program
that changed or moved the file), and when no record proves the upload:
a file that changed after its hash was read, a state database that was
set aside, a provider that keeps no tag (`data-flow.md` §Conflict
handling has the list). The first upload of a new file and a file
whose folder got another name are proved too. The upload leaves only
once its record is saved. A deletion of the file after such an upload
reaches the cloud when the object is exactly what the record says, and
any other object stays and comes back.

All of this is about the content of one file. A name is another
matter. When both sides gave one file or one folder another name or
another place before either synced, no copy is made and no time is
compared: one side has priority by the sync mode, and in `two-way` the
name on this device stays and goes to the cloud (`data-flow.md` §A
name or a place that the cloud changed). A file that got another name
and other content on both sides is settled in two steps: its name by
that rule, its content by the rule above.

## Design position: the files are the record, the decision is the question

A copy is named `{stem}~conflict-{deviceId}-{timestamp_ms}[-{seq}]{ext}`,
and the files themselves are the durable conflict record:

- **They cannot be capped or lost.** The in-memory activity timeline is a
  bounded notification stream (default 1000 events, non-persistent across
  restarts), fine for "something happened" and unusable as a ledger. Files
  survive restarts, reinstalls, and even removing Vapor entirely.
- **They sync.** Every replica (and the cloud web UI) can see and resolve
  a conflict, including one that started on *another* device.
- **They resolve truthfully.** Removing the copies, through Vapor, the
  Finder, or a shell on any machine, is exactly what ends the conflict.
- **The name is machine-parseable.** `vapor_daemon::conflict::
  parse_conflict_copy_name` is the strict inverse of the generator: it
  recovers the original name, the device, the divergence timestamp, and
  the collision sequence, and rejects user files that merely contain the
  marker text (the timestamp segment must be a 12+ digit epoch-ms value).
  A name that holds the marker twice (a copy of a copy) is read at its
  last marker.

The ignore rules read a copy by its own name and by the one of its
original (`EventPathFilter::deciding_rule`): a rule that hides the original
hides each copy of it. An upload of a file that the user hid cannot be
undone. The question about a hidden file stays open while a copy is on this
device. A copy that never synced gets no new one once its upload left the
queue: a question is made from the sync index and from the uploads that
wait. During a pause such an upload waits, so a question can open then.

What the user answers is a decision, the same kind of question as a
missing root (`data-flow.md` §Decisions), so every surface lists and
answers one thing: `vapor decisions`. A `conflict`
decision covers one file and every version of it: the file under the
name and all its copies. It opens while a copy exists and closes when
none is left, whoever removed them.

## The three stages

### 1. Notify

- The daemon pushes a `conflict` event onto the activity timeline in the
  tick that created a copy.
- Every few seconds (`constants::conflict::DECISION_SYNC_SECONDS`) the
  daemon matches the open `conflict` decisions to the files on disk. A
  file with copies gets a decision, announced on the timeline like every
  decision. When a version arrives or goes (a third device's copy lands,
  one copy is deleted by hand), the decision is rewritten in place and
  keeps its id. When no copy is left, it is withdrawn. A folder that
  cannot be listed leaves its questions as they are. So does a local
  root that is away: with no folder or another one at its path, the
  versions are on the disk that left, and no question opens, closes,
  or changes until the adopted folder is back (`data-flow.md` §Root
  identity). The cloud root has no part in this: the versions are files
  of this device. Finding the candidates is a read of the sync index (two partial
  indexes over the marker cover the indexed and the still-queued
  copies); each conflicted file then costs one listing of its folder.
  The pass does not run while the throttle is `Suspended`.
- An open question goes on when the file or a copy gets other capitals,
  on a disk that takes the two names for one, and takes in no other file
  (`data-flow.md` §Decisions).
- Two cases wait while the name is still empty: a copy whose original
  is still landing (the cloud's version is being downloaded under the
  name) is asked about once it lands, and a copy made by answering a
  file/folder clash with `keep-both` is that answer (the folder is on
  its way), not a question.
- `vapor status` counts open decisions (`decisions`, total and per
  profile), conflicts included. App surfaces treat the count and the
  timeline event as the *trigger* (the macOS menu bar mark turns the
  brand colour while the count is non-zero) and the decision list as the
  *content*.

### 2. List

`vapor decisions list [--json]` lists every open decision of every
enabled profile. A conflict reads `kind: "conflict"`, `scope: "path"`,
`path` (the file's own path), a `question`, one option per version, and
`evidence.versions`:

| Field | Meaning |
|---|---|
| `file` | the version's file name; also its option key |
| `device` | the `deviceId` whose edit a copy holds, `replaced` for a version that an upload replaced unseen, or `older` for the older version of a first contact; `null` for the file under the name |
| `sizeBytes` | its size |
| `modifiedAtMs` | its modification time. A copy of `older` gets the time in its name when it lands, on each device |

`evidence.name` is there only after the file got other capitals than
`path` has: the file name that it has now, or had last while no file is
there.

Option labels say whose version each one is: "Keep the Cloud's Version"
for the file under the name, "Keep This Device's Version", "Keep the
Version from mac-studio", "Keep the Replaced Version". When the only other
version is a copy of `older`, the two are "Keep the Newer Version", for the file
under the name, and "Keep the Older Version". Next to a third version, an `older`
copy is named by its file. Each
option also has a `loss`, which says whether the versions not kept go to
the trash or are gone for good (`data-flow.md` §Decisions). The list
reads the profile state databases directly, so it works with the daemon
stopped; a conflict with no copy left is left out until the daemon
withdraws it. That holds only for the adopted local folder: with
another folder at its path, or none, the list keeps the question. The
`--json` shape is locked in
`core/cli/src/commands/decisions.rs`.

### 3. Resolve

`vapor decisions resolve <id> --choose <file name>` keeps that version
under the file's name and moves every other version to the trash
(reason `conflict`, restorable with `vapor trash restore`).

A conflict answer is applied by the command itself
(`vapor_daemon::conflict::keep`), never by the daemon: it is plain local
file operations, so it works with the daemon stopped, and a running
daemon syncs the result like any user edit, removing the discarded
copies from the cloud and from the other devices. The command:

1. lists the versions again and refuses when they are no longer the
   ones the question lists, sizes and modification times included; the
   question is rewritten and the user looks again. With `--json` this
   refusal has the stable code `versions-changed`
   (`core/cli/README.md`), so an app says it in its own words. It
   refuses too, with the reason, while the folder at the path of the
   local root is not the adopted one, and looks at that before and
   after it lists the versions: nothing moves, and the question stays
   as it is;
2. claims the answer, which only succeeds while the question is still
   open, so two answers cannot both apply. The claim can wait for a
   write of the daemon, so the command then lists the versions once
   more, and refuses as in step 1 when one changed in that wait;
3. puts the kept copy under the name. A daemon reads an empty name as
   a removal and deletes the cloud file, so the command keeps the name
   empty for as short a time as the volume allows. A kept copy that is
   gone stops the answer before anything moves. The kept copy and the
   file under the name change places in one exchange (`renamex_np` on
   macOS, `renameat2` on Linux), so the name is never empty. A volume
   with no exchange sets the file under the name aside under a
   temporary name that carries its name, then moves the kept copy onto
   the name with a rename that never replaces anything (a file that
   lands there meanwhile stays, and the answer stops). A name too long
   for such a temporary name stops the answer there, before anything
   moves. Between the two renames the name is empty. A scan leaves the
   name alone while the set-aside file waits for it, and puts that
   file back at its name when a stop left it there. A command killed in
   that moment while a daemon runs can still let the daemon send the
   cloud file to the trash of the provider. The file then waits under
   the temporary name for about a minute, until the daemon opens the
   question again and walks its folder, which puts the file back and
   uploads it again. The replaced version then goes to the
   trash under the name it had, and the other copies follow. With
   `trash.useSystem` on, the replaced version goes to the trash of
   Vapor all the same: the trash of the system names an item by the
   name where it stands, and for a moment that is the name of the kept
   copy or the temporary name. A Put Back from there would make a file
   whose name says another version. The other copies go to the trash
   of the system as usual. A program that has a version open can write
   into it after the second list. So the command compares the size and
   the time of each version again after its move to the trash. A version
   that changed gets its name back, and the answer stops as at a step
   that fails. With the trash off, or on another volume, the command also
   asks the system which program has the version open, and the answer
   stops with that reason (`data-flow.md` §A file that a program has
   open);
4. records the answer as applied. When a step fails, nothing is lost:
   the step before it is undone where it can be, every removed version
   is in the trash, and the question opens again with the versions
   there are then. A program can save a new file over the kept version
   before the undo. That file stays under the name, and the replaced
   version waits aside until the walk of its folder makes it a conflict
   copy: neither gets the name of the kept version. It is the same when
   another file has the name of the kept version by then. On a network share
   the undo asks the server for both.

An answer still recorded but not applied a minute later
(`constants::conflict::ANSWER_GRACE_SECONDS`) belongs to a command that
died; the daemon opens the question again rather than touching the
files, and walks the folder of the question, which puts back a file
that the command left aside. Every file an answer touches comes from
`Conflict::find`: the file under the name and the machine-named copies
of it, never anything else. Manual resolution (the Finder, `rm`, the
cloud web UI) remains fully supported and equivalent: the question
closes on its own.

When the file under the name was deleted and copies remain, the
question asks which copy takes the name; with a single copy left it
offers just that one.

One-way caveat: conflicts are only *created* in `two-way` mode, but copies
can arrive in a one-way scope via sync. In `pull-only`, resolve on the
cloud side (local edits are mirror-reverted); in `push-only`, resolve
locally.

Name-clash copies: a copy that stands in for a cloud name this
filesystem folds onto another local name (`data-flow.md` §Directory and
symlink semantics, name collisions) is aliased to its own cloud object,
not an edit of the local file. So it is no version, and no `conflict`
question is about it: the `folder-names` question of its folder is, and
its answer gives the copy a number (`data-flow.md` §Decisions). When the
other file is gone, the same question offers the copy the name that it has
in the cloud, and Vapor gives it no name by itself. A file with that name
is the one of the cloud file from then on, also when the user gave the
copy the name by hand, so the end of the copy removes nothing there. A `conflict` question about such a
copy from `1.0.0-alpha.2`, whose one answer removed the copy, closes at
the next look.

## Per-surface responsibilities

| Surface | Notify | List | Resolve |
|---|---|---|---|
| `vapor` CLI (shipped) | `vapor timeline` / the `decisions` count in `vapor status` | `vapor decisions list [--json]` | `vapor decisions resolve <id> --choose <file>` |
| macOS app | the menu bar mark in the brand colour while `decisions` is non-zero, and the question in the menu, with Show the Question, or Review for more than one, which opens the window at Review, and a notification for a new question | Review, with the questions of the selected profile from `vapor decisions list --json` | one button per version, with its size and its time, driving `vapor decisions resolve --json`; Show in Finder selects the versions, and a click on one shows the file |
| Windows / Linux apps (future) | same model over the same CLI | same | same |

App shells never reimplement matching or resolution logic; the CLI and
the daemon are the single engine (`AGENTS.md §2`: no business logic in UI
code).

## Testing

- Name parsing, grouping, the question, and resolution:
  `core/daemon/src/conflict.rs`.
- One decision per file that grows with a third version and closes when
  no copy is left, and an answer never applied that is asked again
  without the daemon touching a file: the runtime tests
  `a_conflicted_file_is_one_decision_until_no_copy_is_left` and
  `a_conflict_answer_never_applied_is_asked_again_and_the_files_stay`.
- The command's side (refusing changed versions, losing a race to
  another answer, reopening after a failure part way):
  `core/cli/src/commands/decisions.rs` `conflict_answers` tests.
- End to end: Tier E2E S15 `conflict-decisions` (three versions of one
  file are one decision naming each device, keeping the third device's
  version applies at once, the others land in the trash, the result
  syncs, and the question closes).
