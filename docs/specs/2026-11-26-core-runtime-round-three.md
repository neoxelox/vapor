# The third round on the core and the CLI before the Mac app

Status: agreed. The first build is of 2026-11-26, and the build of
the decisions of round 1 is of 2026-11-29. D8 of round 2 was built on
2026-11-29 in a change of its own (under "What D8 built"). The open
points that are not marked as settled wait for the owner.

## Goal

The owner asked again for the open tasks of the core, the daemon, and
the runtime, so that the core and the CLI are fast, efficient, and
robust before the Mac app work starts, because the app is mostly a
front end for the `vapor` CLI (owner, 2026-11-26). The work is one
branch, `feat/core-runtime-tasks`.

The owner gave the goal and no rulings on the way. This round built
the tasks that lose data or stop a profile first, then the tasks that
a user or the app meets each day. Each place where the work had more
than one reasonable answer is under Open points, with the choice that
was built. Until the owner answers, the built choice stands. The tasks
that need a design were not built in the first build. Their questions
are under Design round 1. The owner answered them on 2026-11-29, and
the answers are the decisions D1 to D7.

## Facts

- `docs/tasks/core.md` and `docs/tasks/cli.md` held about 55 open
  tasks. Windows and Linux tasks stay closed until the owner opens
  those surfaces (`docs/tasks/README.md`).
- The rules that could not move: a deletion propagates on the evidence
  of the sync index only, keep-both in `two-way`, no provider I/O and
  no file content on the tick thread, no migration of the state
  database before GA, and no network in a test (`AGENTS.md` §3 to §5,
  §9.1).
- A disk image mounted at a folder of the local root and then
  unmounted lost data on the base build (`3b87f25`). Scenario S88
  mounts an image over a folder that holds one synced file. The scan
  that follows reads the hidden file as deleted on this device and
  removes it from the cloud folder.
- A wait of the planner added one to `attempt_count` at each look. A
  queue row above 10 000 cannot be read, and the lease of the queue
  then fails for the whole profile. At one look each 3 seconds that is
  8 hours (`docs/tasks/core.md`, the former E-46).
- The scan of `vapor reconcile` held every other piece of work of the
  profile until it ended, for 60 seconds at most. The same wait serves
  a start, where the scan finds what the last run held in memory only.
- No command changed the folders, the provider, or the mode of one
  profile of the `profiles` list. `vapor config set` sets the
  top-level value, which a profile with its own value does not take.

## What was built

By what a user or the app notices. The detail of each item is in the
document that owns it.

1. **A disk mounted inside a sync folder is left out of sync.** A
   folder on another volume than the local root syncs in no direction.
   Nothing on the disk is sent, and nothing from the cloud is written
   onto it. When the disk leaves, no file is deleted, and the folder
   syncs again (`data-flow.md` §Directory and symlink semantics,
   `docs/product/what-syncs.md`).
2. **A long wait no longer stops a profile.** A wait of the planner
   has its own count (`wait_count`, state schema 11) and uses none of
   the retries of an intent. A wait that goes on is looked at half as
   often after each 50 looks, down to one look in 5 minutes. Status
   still lists it as blocked, with its reason, after 5 tries of either
   kind.
3. **A scan that the user asks for holds no other work.** A file that
   changes while `vapor reconcile` or Sync now walks syncs next to the
   scan. The scan after a change of the ignore rules holds nothing
   either. The scan of a start still holds the rest (`data-flow.md`
   §Queue priority and the reconcile boost).
4. **`vapor profiles set <id>`** changes the folders, the provider, or
   the mode of one profile, with the flags of `vapor profiles add`. It
   refuses what `add` refuses, and it writes nothing when the profile
   has the values already. `vapor config set` names the command when a
   profile keeps its own value, and `vapor config get` says on stderr
   when the value is in the entries of the profiles
   (`docs/product/configuration.md`).
5. **A profile that changes to `pull-only` drops the renames that it
   still owed the cloud.** Before, the scan left the names of such a
   rename out of the comparison for as long as the record was there.
6. **The throttle has a property test.** Of two readings of the
   device where the second is at least as bad in every condition, the
   second never gives a wider state or a wider cap
   (`docs/architecture/testing-strategy.md`).

One task was measured and not changed: at a start the engine reads the
ids of 100 000 synced files and 5 000 folders and hands them to the
provider in 45 ms to 50 ms (a release build on the contributor Mac,
with a soak on the host). The Google Drive provider then builds its
two maps from that list in 30 ms to 33 ms, and holds the lock of each
map while it fills it (2026-12-05, seven runs of a release build on
the contributor Mac, with other builds on the host). Neither part
needs a change.

## Verification

- Tier 1: `./scripts/test.sh`, green on the contributor Mac. Each fix
  has a test that fails without it: the gate of the planner and the
  hidden rows of the walk for item 1, the pull-only start for item 5,
  and the scan for item 3 were each checked by taking the fix out.
- Tier E2E: `./scripts/e2e.sh`, 86 scenarios pass and 2 are skipped on
  the contributor Mac. S88 (a disk image mounted inside the local
  root) and S89 (`vapor profiles set`) are new. Run against the
  binaries of the base commit (`3b87f25`), S88 fails with "the file
  that the disk hides was removed from the cloud", and S89 fails
  because the command does not exist. Both pass on this build.
- The throttle property passes 20 000 cases.
- The soak: `./scripts/soak.sh --seed 4217 --duration 15m --faults all
  --throttle walk`, the seed of the two rounds before, on the final
  tree: 12 phases, 794 operations, 19 faults, no violation.
- Not run: Tier VM (no file of the app or of the installer changed),
  and Google Drive with the test account. No file under
  `core/providers` changed, and the engine reads a listing and a feed
  as before. What changed next to them: a scan that the user asks for
  runs next to other work, as the daily scan already does, and a wait
  that goes on asks for its listing less often.

## Open points

Each one is a choice that the build made with no ruling. The first
option of each is what is built.

1. **A disk mounted inside the local root.** Built: it does not sync.
   The check holds no state, and it is safe for every order of mount,
   unmount, and scan. The other way: sync the disk while it is
   mounted, and wait for it while it is away, as a sync root is waited
   for. That needs a record of each mount point and an identity for
   the disk, so that another disk at the same folder is not taken for
   the first one. Settled by D1: the built choice stays.
2. **Which scans hold other work.** Built: the scan of a start, the
   scan after a sync root came back or was attached again, and the
   scan after an answer about a file where the other side has a
   folder. A scan that the user asks for and the scan after a change
   of the ignore rules hold nothing. D3 added: the scan of a start
   after a stop in order holds nothing either.
3. **What a long wait costs.** Built: the delay of a wait doubles
   after each 50 looks, up to 5 minutes. A folder removal that waits
   for thousands of entries to leave can then end up to 5 minutes
   after the last entry left. The numbers are fixed, where the owner
   asked for measured limits (owner, 2026-11-14).
4. **The shape of `vapor profiles set`.** Built: the flags of `add`
   (`--provider`, `--local`, `--cloud`, `--mode`), all in one write.
   The other way was `set <id> <key> <value>`, one key for each call:
   a change of the provider and of the cloud folder then passes
   through a profile that names a folder of the wrong provider.
5. **A one-way mode set by `vapor profiles set`** is not confirmed on
   the terminal. The command prints the warning, and the daemon asks
   before the profile runs, as after `vapor config set syncMode`.
   `vapor profiles add` asks on a terminal.
6. **A change by `vapor profiles set` needs a restart for a profile
   that runs.** That is open point 1 of
   `2026-11-24-core-cli-strengthening.md`, and question Q2 below.
   Settled by D2: the change applies with no restart.
7. **A rename that a profile owed the cloud is dropped in
   `pull-only`.** The cloud's name then stands, and the mirror moves
   the entry on this device to it. In `push-only` the record stays and
   the move is made.

## Design round 1, 2026-11-26

Sent to the owner on 2026-11-26. The recommendation of each question
is in brackets. The owner took every recommendation on 2026-11-29; the
decisions are under the table.

| # | Question | Recommendation |
|---|---|---|
| Q1 | A disk mounted inside a sync folder does not sync (open point 1). Keep that? | Yes. It is one rule with no state, and no order of events loses a file. A disk that must sync gets a profile of its own, with the disk as the local root. |
| Q2 | Does a change of the folders, the provider, or the mode of one profile apply with no restart of the daemon? | Yes. The daemon ends the runtime of that profile and composes it again, as it does for `disable` and `enable`. A path that an editor saved half-typed names a folder that the profile did not adopt, so the profile holds with a question and nothing is created or deleted. |
| Q3 | Does the start of a profile hold all other work behind its scan (`core.md` E-45)? | Only after a stop that was not clean. The daemon writes a mark at a clean stop, and a start that finds the mark holds nothing. |
| Q4 | Two Google Drive profiles that share a local folder, with one cloud folder inside the other (`core.md` E-12): refuse the pair? | Yes, at the start of the second profile. The provider gives the ids of the folders above a cloud root, and a root whose chain holds the other root is refused, as the `filesystem` provider refuses such a pair by path. |
| Q5 | A trash for the cloud side of the `filesystem` provider (`core.md` P-19): build it now? | Yes. Since the mass-delete guard is gone, a removal that syncs to such a cloud folder has no undo. A hidden trash folder in the cloud root, kept for `trash.retentionDays`. |
| Q6 | `vapor run` on a build with no Developer ID cannot read the sign-in (`core.md` PL-8). Which fix? | `vapor run` starts the `vapord` next to it. One binary then writes and reads the keychain item, and no second item has to be kept in step. |
| Q7 | The second of two Google Drive files with one name (`core.md` P-1): give it a local name of its own? | No. The question that names the file is enough, and an alias adds a name that exists on one device only. |

### Decisions of round 1, 2026-11-29

| # | Decision |
|---|---|
| D1 | A disk mounted inside a sync folder does not sync, in either direction. A disk that must sync gets a profile of its own, with the disk as the local root (owner, 2026-11-29). This settles open point 1. |
| D2 | A change of the folders, the provider, or the mode of one profile applies with no restart of the daemon. The daemon ends the runtime of that one profile and composes it again, as it does for `disable` and `enable` (owner, 2026-11-29). This replaces the built choice of open point 1 of `2026-11-24-core-cli-strengthening.md`, and of open point 12 there. |
| D3 | The start of a profile holds all other work behind its scan only after a stop that was not clean. The daemon writes a mark at a clean stop, and a start that finds the mark holds nothing (owner, 2026-11-29). |
| D4 | Two Google Drive profiles that share a local folder are refused when the cloud folder of one is the cloud folder of the other, or inside it. The check runs at the start of the second profile, by the ids of the folders above each cloud root (owner, 2026-11-29). |
| D5 | The cloud side of the `filesystem` provider gets a trash: a hidden folder in the cloud root that keeps what a deletion removes there, for `trash.retentionDays` (owner, 2026-11-29). |
| D6 | `vapor run` starts the `vapord` next to it, so one binary writes and reads the keychain item (owner, 2026-11-29). |
| D7 | The second of two Google Drive files with one name in one folder gets no local name of its own. The `unsyncable-name` question that names the file stays as the answer (owner, 2026-11-29). |

## What the decisions of round 1 built, 2026-11-29

D1 was built in the first round, and D7 builds nothing: the task that
asked for a local name is closed.

- **D2.** A profile whose folders, provider, or mode changed in
  `vapor.json` ends and is composed again in the daemon that runs.
  Every runtime on a definition that the file no longer has ends in
  the same step, so the rule "no profile starts while another one
  waits for a restart" is gone with the restart. `deviceId` is the one
  key that still waits for a restart. A profile that gets another
  folder holds behind the question about its root, makes no folder,
  and deletes nothing (`data-flow.md` §Multi-profile watch
  coordination, `docs/product/configuration.md`).
- **D3.** A runtime that ends in order writes a mark into its state
  database after its last flush. The start that finds the mark takes
  it away and holds nothing behind its scan. A profile that is
  disabled and enabled, and one that D2 composes again, start that
  way.
- **D4.** A provider reports the ids of the folders on the way to its
  cloud root (`Provider::root_ancestry`; Google Drive remembers them
  from the walk that finds the root). After each tick the daemon holds
  the later of two profiles on one local folder when the root of one
  is in the list of the other. The profile is composed and judged
  again at the next change of the profile set.
- **D5.** A deletion on the `filesystem` provider moves the file to
  `.vapor/cloud-trash/<UTC day>/<path>` in the cloud root. The engine
  passes the `trash` settings to the provider
  (`Provider::set_deleted_retention`): the retention, or nothing when
  the user turned the trash off. The provider removes a day that is
  past the retention, at most one time an hour.
- **D6.** `vapor run` becomes the `vapord` next to the CLI (`exec` on
  Unix). A CLI with no `vapord` next to it runs the daemon in its own
  process, as before.

Verification of this build:

- Tier 1 is green. Each decision has a test that fails without it;
  the five tests that asserted the rule before D2 now assert D2.
- Tier E2E: S89 now proves D2 through the real binaries, S90 is new
  for D5, and S22 uses `deviceId` as the key that needs a restart. On
  the final tree 87 scenarios pass and 2 are skipped on the
  contributor Mac. S88, S89, and S90 fail with the binaries of the
  base commit (`3b87f25`).
- The soak, with the seed and the flags of the first build, on the
  final tree: 12 phases, 794 operations, 19 faults, no violation.
- Tier VM: V24 and V25 changed with D2 and pass in a guest with the
  installed build. V24 no longer restarts the daemon after `vapor
  config set syncMode`; V25 uses `deviceId`.
- Google Drive with the test account, in a manual guest with the
  Internet (D4). A second profile on the local folder of the first
  one, with its cloud folder inside the cloud folder of the first, was
  held with the reason, and no file was copied. A third profile on the
  same local folder with a cloud folder apart ran. A profile on
  another local folder with the same cloud folder ran and got the file
  of the first one. The daemon log held no `ERROR` line. The folder of
  the session is in the trash of the account.

Choices of this build that wait for the owner, as open points 8 to
12:

8. **Where the trash of a cloud folder is, and what it does not do.**
   Built: one folder for each UTC day under `.vapor/cloud-trash`, with
   the path that the file had. `vapor trash` neither lists nor
   restores it; the user moves a file out by hand. It holds its room
   on the volume until the retention ends (`core.md` P-23).
9. **Which profile of a pair is held, and when.** Built: the later one
   in the order of the file, after the tick in which both roots are
   known. The later profile can run for one tick before that.
   Built since (2026-12-06): each profile records the chain of folders
   on the way to its cloud folder, and the record holds the later
   profile before its first tick after a restart. At a first contact
   the later profile waits until the chain of the earlier one is known.
10. **A new cloud folder path asks before the folder is made.** Built:
    a profile that adopted a cloud folder reads another path that does
    not exist as a root that is missing, and asks (the former
    `core.md` E-60). Settled by D8, which is built.
11. **What a profile keeps of its old local folder.** Built: nothing
    is dropped when the local folder of a profile changes (the former
    `core.md` E-59). Settled by D1 of
    `2026-11-29-core-cli-round-four.md`, which is built.
12. **`vapor run` with no `vapord` next to it** runs the daemon in its
    own process. The other way is to refuse.

## Round 2, 2026-11-29

One question, after the run with the test account showed open point
10: when `vapor profiles set --cloud` names a path that does not
exist, does Vapor make and adopt the folder with no question? The
recommendation was yes, and the owner took it.

| # | Decision |
|---|---|
| D8 | A cloud folder path that the user set for a profile, and that does not exist, is a first contact: Vapor makes the folder, adopts it, and fills it from the device, with no question and no deletion on either side. A path that names a folder that exists still asks, as a root that was replaced does (owner, 2026-11-29). This settles open point 10. Not built yet. Those last three words are from the day of the decision: D9 of `2026-11-29-core-cli-round-four.md` narrows D8 for `pull-only`, and the build of both is under "What D8 built" below. |

## What D8 built, 2026-11-29

One change built D8 together with D1, D9, D10, and D11 of
`2026-11-29-core-cli-round-four.md`, because all of them are about a
profile whose folders change while the daemon runs. The detail is in
`data-flow.md` §Root identity and in `docs/product/configuration.md`.

- **A cloud folder path that the user set, with no folder at it.** The
  profile makes the folder, adopts it, and fills it from the device.
  No question opens, and nothing is deleted on either side, the cloud
  folder before included. `vapor profiles set --cloud` and an edit of
  `vapor.json` follow the same rule. A path that names a folder that
  exists holds the profile behind `root-replaced`, as before. An
  adopted root that goes missing at its own place is waited for and
  never made again, as before.
- **`pull-only` makes no folder.** The profile waits and asks
  `root-missing`. In `push-only` the folder is made, and the warning
  of the mode asks again for the new pair of folders before anything
  is sent.
- **How the profile tells the two cases apart.** It records the place
  of each adopted root next to its identity: the local root with its
  links resolved, and the provider with the cloud folder path. A state
  database of a build before this one has an identity and no place.
  It reads as "still at the same place", so it asks as it did, and the
  first check that finds the adopted identity writes the place. No
  schema version changed.
- **A stop between the folder and its record.** The profile first
  records that it makes a folder at the new place, and the next check
  of the root makes it. A daemon that stops in between finds a folder
  with an identity that it does not hold, takes it as its own from
  that record, and asks nothing.
- **A local folder at another path.** The sync index and the queue go
  in the write that applies the answer, with each open question about
  one path. A path that is set back before the answer keeps both.
  When the user moved the adopted folder itself to the new path, no
  question opens, and both go when the profile takes the folder.
- **Every answer about a sync root drops the sync index.** The build
  found a fault that is older than this change. After `recreate` for
  the cloud root, the uploads of the merge can wait (a cloud with no
  room). A second scan then read the index row of each file as a
  deletion made in the cloud, and moved the file of the device to the
  trash. After `reattach` of another local folder the mirror image
  happened: a second scan deleted the files in the cloud while their
  downloads waited. The flag that makes a scan merge covers one scan.
  The index now goes with the answer, on either side, and with the
  first contact with a new cloud folder.

Choices of this build that no decision covers:

13. **The provider is part of the place of a cloud root.** A change
    of the provider with the same path text is another place, so a
    folder that is missing there is made.
14. **A cloud folder path is compared as text.** A slash at the end
    is the same path. Another spelling of a folder that only the
    provider can tell is one folder reads as another place (`core.md`
    E-70).
15. **A root that was adopted with no identity** is known by its
    place alone. A folder at another place then asks, where before it
    read as the adopted root.
16. **An adoption that the state database does not take** leaves the
    profile not ready, and the next check records it. Before, a first
    adoption that was not recorded let the profile run.
17. **The failures that `vapor status` lists stay** when the queue
    goes (`core.md` E-72).
18. **Queued intents for paths outside the local folder go** when a
    profile settles on its adopted root. A profile that held behind
    the question about another local folder queued the scan of that
    folder and what its watcher saw there. Set back to its own
    folder, it can run none of them.

Verification of this build:

- Tier 1 is green. Each part has a test that fails without it: the
  folder at a new place, the record that closes the stop, the drop at
  the answer and at a moved folder, the condition for `pull-only`,
  and the two scans that read a file as deleted.
- Tier E2E: S93 (a new cloud folder path), S94 (a changed local
  folder), and S98 (a scan after `recreate` while the uploads wait
  for room) are new. All three fail with the binaries of the base
  commit (`de1be01`) and pass on this build. With slow uploads the
  base daemon queued the wrong deletions and planned them only after
  the uploads, so S98 uses a cloud volume with no room, which parks
  the uploads. On the final tree, after the rebase on two changes of
  other lanes, 92 scenarios pass and 2 are skipped on the contributor
  Mac.
- The soak, with the seed and the flags of the builds before
  (`--seed 4217 --duration 15m --faults all --throttle walk`): 12
  phases, 794 operations, 19 faults, no violation.
- Google Drive with the test account, in a manual guest with the
  Internet and the installed build. `vapor profiles set --cloud` with
  a path that names no folder: the Drive folder was made, adopted, and
  filled, no question opened, the trash stayed empty, and the folder
  before kept its files. A path that names a Drive folder that exists
  held the profile behind `root-replaced`, and nothing went into that
  folder. The path set back withdrew the question. `reattach` of the
  existing folder dropped the index and merged, and two more scans
  put nothing in the trash. A `pull-only` profile with a path that
  names no folder made none and asked `root-missing`. The daemon log
  held no `ERROR` line. The folder of the session is in the trash of
  the account.
- Not run: Tier VM as a suite. No file of the app or of the installer
  changed.

### The review of this change

Three reviewers read pull request #32 on 2026-11-29, one area each.
Each finding was checked against the code before it was acted on. A
fixed finding has a test that fails without the fix, unless the row
says otherwise.

The answers and the drop of the index, read by a reviewer on another
model family:

| Finding | Verdict |
|---|---|
| `reattach` for the cloud root did not make the provider take the folder of the answer. The provider worked on the folder that it took last: on Google Drive the folder before, for up to 15 seconds. The scan of the answer then wrote index rows for that folder, and a later scan moved those files of the device to the trash. A profile that was composed on a replaced root had no folder at all in that time. | Fixed. The answer has the provider take the folder (`reattach_of_a_cloud_folder_that_exists_syncs_with_that_folder_at_once`). The fault is older than this change. |
| Work that was in flight before the hold went on after the answer: a transfer could write an index row for a file of the folder before, and a deletion that waited for its turn went on from a row that the answer dropped. | Fixed. The answer ends what is in flight, and the intents return to the queue (`an_answer_about_a_root_leaves_nothing_in_flight_and_loses_no_intent`). A provider call that is on its way cannot be called back. |
| A local root that ends in a separator (`/`, a drive root on Windows) lost every queued intent at each start. | Fixed (`the_intents_outside_a_local_root_go_and_the_ones_inside_stay`). |
| An answer about one path of the folder before was applied after the answer about the root had closed it, because the answers of a tick are read one time. An answer given while the profile was on another folder acted on a path outside it. | Fixed. An answer about a path waits while the path is outside the local folder, and each answer is read again before it is applied (`an_answer_about_a_path_of_the_folder_before_is_never_applied_there`). |
| The same folder under another spelling of its path (a root whose capitals changed, a link where the folder was) kept index rows that nothing reads, and lost its queue. | Fixed. The text of the resolved path decides that the folder is at another path (the unit test of the drop has the case). |
| A panic inside the one write of an answer left its writes for the tick to commit. A part that could not be taken back alone stayed in the batch. | Fixed. A panic takes the writes back, and a batch with such a part does not commit (`writes_made_as_one_write_land_together_or_not_at_all`, `a_batch_with_a_part_that_cannot_be_taken_back_alone_does_not_commit`). |
| The hold lifted before the last steps of the answer that can fail. | Fixed by their order. No test of its own (`core.md` E-98). |
| A scan that was in progress when the hold began went on after the answer, with listings of the folder before. | Fixed. The answer drops it, and its own scan starts from nothing. No test of its own (`core.md` E-98). |

The check of the cloud root, and the eight fixes above, read by a
reviewer on another model of the family that wrote the change:

| Finding | Verdict |
|---|---|
| An answer about a root that could not be applied yet (a device with no network) was applied later, after the root had settled another way: the folder came back, or the user set another path. It dropped the index and the queued deletions of a profile that runs, and a file that the user just deleted came back. | Fixed. An answer acts only while the profile holds for its question, and is closed otherwise (`an_answer_about_a_root_that_settled_another_way_is_closed_with_no_action`). |
| A check of the cloud root that was on its way when the user answered came back with what it read before the answer, and opened a second question about the folder that Vapor just made. | Fixed. The answer drops the word of that check. No test of its own (`core.md` E-98). |
| The record that a profile makes a folder at a new place had no time limit. A folder that somebody else made there hours later was adopted with no question. | Fixed. The record counts for one request timeout and one retry wait (the unit test of the place records has the limit). |
| Another spelling of the adopted cloud folder path reads as another place, so a root that is missing can be made again under that spelling. | Not fixed: `core.md` E-70. It needs a provider call that says whether two paths name one folder. |
| After the first fix of the table above, `reattach` for a cloud folder that was gone by then made an empty one. | Fixed. `reattach` is for a folder that is there. When it is gone, the answer is closed and the profile asks about a root that is missing (`reattach_of_a_cloud_folder_that_is_gone_by_then_makes_no_folder_and_asks`). |
| Four steps of an answer were outside its one write. | Fixed. Every write of the answer is in the one write, and what follows it cannot fail. No test of its own (`core.md` E-98). |
| Older than this change: a cloud root that holds as replaced is not checked again, and a check can make a root again that was deleted between its two calls. | Not fixed: `core.md` E-99. |

The scenarios, the tests, and the documents, read by a second reviewer
on that model:

| Finding | Verdict |
|---|---|
| S94 counted the rows of the folder before by a path with its links not resolved, so the count could find no row whatever the index held. Its check of the queue could not fail after the queue was empty. | Fixed. The path is resolved, and the same count must find rows before the answer. |
| S93 looked at the wrong "folder before" in its step with an edit of `vapor.json`. | Fixed. Each step names the folder that the profile left. |
| S98 did not show that a scan had ended inside the time in which it looked for a file in the trash, and it allowed every warning with "cloud root" in it. | Fixed. The look starts when the scan has left the queue, and the wide pattern is gone. |
| No test showed that a queued intent itself survives a path that is set back: a scan would queue it again. | Fixed. The Tier 1 test and S94 read the intent by its id while the daemon is paused. |
| The words "with no question" were not true for `push-only`, which asks for the confirmation of its mode again. A code comment on the merge flag was out of date. A list in the roadmap pointed at the wrong pull request. A sentence in `AGENTS.md` §1 stood after the mark of an owner ruling and is a choice of the build. The row of D8 said "Not built yet" next to the pointer to its build. | Fixed. The row of D8 keeps its words, and the sentence after them says what they are. |
| Three fixes of the first table have no test of their own, and no task said so. | One got its test (a part of a batch that cannot be taken back alone). The other two are `core.md` E-98. |

One test that this change does not touch failed one time on Linux in
the checks of the pull request, and passed in a second run: the test of
a keyring that is locked wrote its stand-in program from the test
process and ran it at once, and a program that another test thread
holds open does not start. The test of the command shim in the same
file did the same, and failed one time in the checks of another pull
request. One helper now has another process write the script of both
tests.

## The review of the pull request

Three reviewers read pull request #30 on 2026-11-29, on another model
family than the one that wrote the change: the engine, the profile set
with the providers, and the CLI with the tools and the documents. Each
finding was checked against the code before it was acted on. A fixed
finding has a test that fails without the fix, unless the row says
otherwise.

| Area | Finding | Verdict |
|---|---|---|
| Engine | A folder under a mount point whose index rows were all out of sight read as a folder that this device removed. Its cloud files would be deleted. | Fixed (`a_folder_that_was_out_of_sight_under_a_disk_is_no_folder_removed_here`). |
| Engine | The removal of a folder that the cloud deleted entered a disk mounted inside it. `two-way` removed the files that the index vouched for (a folder that the user moved to a disk). A mirror sent the folder to the trash with the files of the disk. | Fixed. `two-way` does not enter the disk and keeps the folder; a mirror waits for the disk to leave (`a_folder_that_the_cloud_removed_keeps_the_disk_that_is_mounted_in_it`, `a_mirror_of_the_cloud_removes_no_folder_while_a_disk_is_mounted_in_it`). The look of the mirror is on the tick thread: task E-61. |
| Engine | The walk hid the cloud entry of the name of a mount point under every spelling, also on a volume that keeps `Disk` and `disk` apart. | Fixed (`a_disk_hides_the_cloud_entry_of_its_own_name_and_no_other`; the branch for such a volume runs in the Linux job). |
| Engine | A rename that the cloud made, and a spelling carried to the cloud, did not ask the boundary: a folder could be made on the disk. | Fixed (`a_place_on_another_volume_takes_part_in_no_rename`). The spelling path has the same check and no test of its own. |
| Engine | A runtime that stopped in order before its own rebuilding scan ended still left the mark of a clean stop. | Fixed. The mark needs that nothing is in memory only (the test of D3 has the case). |
| Engine | The planner step after a cloud probe did not check the boundary again. | Fixed. No test of its own. |
| Engine | A local root that is a symbolic link to a folder put each of its paths outside. | Fixed (`a_root_that_is_a_link_to_a_folder_holds_its_own_paths`). |
| Engine | The three waits for a sync root did not get longer. | Fixed with the delay that the other waits have. No test of its own. |
| Engine | A walk that starts inside a mount point listed the cloud folder. | Fixed (`a_walk_that_starts_on_another_volume_lists_nothing`). |
| Engine | The renames that a profile owed the cloud were dropped when a one-way profile started, before the user confirmed the mode. | Fixed. They go when the mirror runs (the test of that drop has the case). |
| Profiles | A profile under a new id was composed while the runtime of a profile that left still ended, on the same folders. | Fixed. Nothing is composed while a runtime ends (`a_profile_is_composed_only_when_no_runtime_still_ends`). |
| Profiles | The check for nested cloud folders compared the local folders as they are written. | Fixed. It uses the comparison that the configuration uses. |
| Profiles | A profile that was just held still held a third profile. A held profile kept its runtime, and a later change ended it on the tick thread. | Fixed. The runtime ends off the tick thread at the hold, and a stand-in has its place (`a_profile_that_is_held_is_a_stand_in_and_holds_no_third_profile`). |
| Profiles | Status said that nothing is set up while the one profile waited to be composed again. A resume of one profile forgot a profile that waited. | Fixed. Status says that the profile starts again (same test as the first row). The resume has no test of its own. |
| Profiles | A new order of the profiles in the file did not reach the daemon. | Fixed (same test). |
| Providers | The feed of a cloud folder on a disk walked a folder that appeared in the trash of that folder, and reported its files as new. | Fixed (`a_folder_that_appeared_in_the_trash_of_the_root_reports_nothing`). |
| Providers | A deletion failed without end when its place in the trash was taken: a file where the path needs a folder, a name of 255 bytes, the same name three times. A copy across volumes could replace a file. | Fixed. A taken place gives the file a folder of its own in the day, a copy never replaces, and an error of the trash never reads as a file that is gone (`the_trash_of_the_cloud_root_takes_a_file_whatever_it_already_holds`, `a_trash_that_cannot_be_made_keeps_the_file_in_the_cloud_root`). |
| Providers | The purge of that trash runs only with the changes poll. | Not fixed: task P-24. |
| Providers | `vapor run` on Windows leaves its `vapord` when it is ended. | Not fixed: task C6-14. Windows is no shipping surface. |
| Providers | The tests of the trash named the day, and a run can cross midnight. | Fixed. They read the trash and name no day. |
| CLI | `vapor profiles set --local` took a path that is a file. `--provider` alone kept the cloud folder of the other provider. A profile that was disabled, or that could not run before, skipped the checks of `add`. | Fixed (`set_checks_the_profile_as_add_does_whatever_it_was_before`). A change of the provider needs `--cloud`. |
| CLI | `set` compared the entry as text, so another spelling of a path was a change. The one-way warning came only with `--mode`. | Fixed (same test). |
| CLI | The top-level `provider` and `syncMode` stay in the file after the first profile moved into the list. | Not changed. They are the default of an entry that sets none, and `vapor config get` names the profiles with their own value. Task `cli.md` L1-13 keeps the question. |
| Tools | S89 took every state but `running` as a hold, and slept. S90 did not check the day and the path. | Fixed. S89 waits for the state, the reason, and the question. S90 reads the file at its place under a day. |
| Tools | The test of `vapor run` wrote its two programs itself, in the temporary directory of the host. Another test thread could keep such a file open, and then the program does not start. | Fixed. Another process writes them, next to the test binaries. |
| Tools | Found by CI, not by a reviewer: the launchd scenario (`--full`, CI only) ended every `vapord` of the build when it cleaned up. `vapor run` is such a `vapord` now, so two other scenarios lost their daemons. | Fixed. It ends only a `vapord` that launchd started. |
| Documents | The `profiles` row of the root README, three places of `data-flow.md`, `status-and-goals.md`, task M4-5, `provider-onboarding.md`, the `vapor-debug` skill, the Goal of this spec, and the row of this spec in the index still said what was true before D2, D4, D5, D7, or schema 11. | Fixed. |
| Documents | Task id L1-11 was in use before, and P-23 was listed two times in the roadmap. | Fixed. The task is L1-12. |

### The review of the fix commit

The fix commit rewrote the trash placement, the hold of a nested
profile, and the rule for when a profile is composed, so one reviewer
on the same model family read that commit alone on 2026-11-29. It gave
eight findings.

| Area | Finding | Verdict |
|---|---|---|
| Engine | The mirror path that removes content of this device only did not know the new wait for a mounted disk, and would panic on it. | Fixed (`a_mirror_waits_to_remove_a_folder_of_this_device_that_holds_a_disk`). |
| Engine | A folder that this device removed took a cloud file with it whose index row was out of sight: the planner of a deletion read the row and not its mark. The same held for a row that an ignore rule hid. | Fixed. A row that is out of sight is no evidence, the file stays in the cloud and comes back (`a_folder_removed_here_takes_no_cloud_file_that_was_out_of_sight_with_it`). |
| Engine | A disk mounted next to a folder, with a copy of its files, was taken for that folder under another name when the cloud renamed the folder. The cloud folder would get the name of the disk, and its files would be deleted when the disk left. | Fixed. A folder on another volume is no candidate (`a_disk_that_holds_a_copy_of_the_folder_is_not_the_folder_under_another_name`). |
| Profiles | Every new profile waited while any runtime ended, also one on other folders, for as long as a provider call hung. | Fixed. A profile waits only for a runtime that shares its id or one of its folders (`a_profile_waits_for_a_runtime_that_ends_on_its_folders_and_for_no_other`). |
| Providers | The trash gave a file a folder of its own after every error, also one that such a folder cannot help (no permission). Each try left an empty folder, and across volumes a copy. A copy that failed was removed while it was still open. | Fixed. Only a taken place gives a folder of its own, a file that stays keeps no copy, and the copy is closed first (`a_file_that_cannot_leave_its_folder_gets_no_folder_of_its_own_in_the_trash`). |
| CLI | `set` looked for "no change" before its checks, so a file for a file as the local folder passed. A provider that Vapor does not have, written by hand, was not refused. | Fixed (the test of the `set` checks has both). |
| Tests | The test with a name of 255 bytes would be past the path limit of Windows. | Not confirmed. The Windows job ran the test on the fix commit and passed. |

## Not done

What is still open is in the task files. The larger items: the
requests that the check of the cloud root costs on Google Drive
(P-17), Google Drive speed for small files (P-9), what is left of the
check for a replaced version (P-12), the rename tasks (E-48, E-49,
E-52, E-55, P-15, P-16, P-20, P-21), two devices that send one new
file at the same moment (P-22), what is left of the small-file speed
(E-31), latency in the perf gate (PT-3), and the test and tool tasks
(CT-3, CT-4, CT-9 to CT-13, T-16, TR-8, PT-1, PT-2, D-1). This round
added E-56 to E-62, P-23, P-24, PL-11, C6-14, and `cli.md` L1-12 and
L1-13.

## The cloud side of D1, 2026-11-29

D1 says both directions and both folders. The first build covered the
local root. This build covers the cloud folder of the `filesystem`
provider, and moves the look for a disk inside a folder that a mirror
removes off the directory walk.

A check with a real disk image and the build of `de1be01` came first.
The listing of the folder above listed the mount point as a folder,
and the listing of the mount point failed for good. So the scan
failed and was tried again each second, without end. An upload, a
download, and a deletion under the mount each failed for good with an
`ERROR` line. No file was removed: the refusal of a path on another
device protected them.

What was built, with the detail in `data-flow.md` §Directory and
symlink semantics:

- A listing names the folders that it leaves out, in the same answer
  as its entries (`Provider::enumerate_with_left_out`). The walk takes
  such a name out of sight on both sides and keeps its index rows as
  they are. No schema version changed.
- The provider says which paths it leaves out
  (`Provider::leaves_out`), and the volume boundary of a root asks it.
  Every check that ends an intent for a path on a local disk now ends
  one for a path whose place in the cloud is on a disk.
- The mounts of the host are a platform trait (`MountTable`). The
  mirror asks it, for this device and for the cloud folder
  (`Provider::leaves_out_under`), and walks no folder on the tick
  thread on macOS.

The same pull request fixes a bug that is not about disks, on the
coordinator's request. A row of the sync index with no local time
counted as "not touched" in the walk. An upload writes such a row
when the file changed while it was sent. With equal byte counts the
walk took the older version in the cloud for the file, and no later
scan found it. A row with no local time now vouches for nothing, and
the pair is compared by content one time. A row with no time for the
cloud copy gets the same reading, so an edit in the cloud that kept
the byte count comes down, and a `push-only` mirror sends its version
again. The transfer records the time, so the pair is compared one
time. The planner of a deletion still takes such a row as proof
(`core.md` E-91).

Choices of this build that no decision fixed:

13. **An intent for a path under a disk in the cloud folder ends with
    no action.** Built: as on the local side. The other way is to keep
    the intent and try it again until the disk leaves. Then a disk
    that stays (a share that is always mounted there) holds each file
    of this device under that name as blocked, for good.
14. **The index rows under a name that the provider leaves out get no
    mark.** This device still sees its own files there. So a file that
    the user removed while a disk covered its cloud copy leaves the
    cloud when the disk is away, and an edit goes up, each on the
    evidence of its row. A disk on this device is the other case: the
    local files are out of sight, and their rows keep the mark of the
    first build.
15. **A change made under the disk syncs at the next scan after the
    disk leaves**, not when it leaves: nothing asks for a scan then,
    on either side (`core.md` E-74).
16. **Left out is the path as it is written.** A path at or under a
    mount point inside the cloud folder is on the disk, and a call for
    it fails as `Transient`. A path that reaches another device with
    no mount point of its own on the way (through a link, into a
    subvolume) is refused for good, as before.
17. **A "no disk here" answer for the planner can be 250 ms old, a
    "disk here" answer never.** The first is caught by the call that
    would touch the disk: a call of the provider reads the mounts of
    its own moment. The second would end the upload of an edit just
    after an unmount: scenario S95 found that with a 250 ms reading
    for both.
18. **A call that found no object looks at the scope a second time.**
    A disk that is mounted while a call runs makes every object under
    it look gone, and "no such object" is what a deletion is applied
    on. The cost is one more read of the mounts for an answer of "no
    such object".
19. **A move whose source is on a disk is refused for good.** The
    engine then uploads the new path as a new file, as it did before
    this build.
20. **A cloud folder that holds nothing but a mounted disk counts as
    removed** when this device removed the folder. It stays with the
    mount point in it.
21. **On Linux the look for a disk still walks the folder**, next to
    the list of mounts: a btrfs subvolume is in no list
    (`core.md` E-75).
22. **A cloud folder that holds a disk, at any depth, is never removed
    as a folder.** No removal empties it, so one that names it comes
    again without end. The walk goes into such a folder and judges
    each file alone, the listing for a folder removal does not name
    it, and the provider counts a folder as removed when all that is
    left in it is on the way to a disk. This widens choice 20 from a
    disk one folder down to a disk at any depth. A file of this device
    that has the name of such a folder is a question in `two-way`, and
    a `push-only` mirror waits.
23. **A name that this device hides on its own keeps the mark on its
    rows**, also when the cloud leaves the same name out. The other
    order let a file that was removed under an ignore rule leave the
    cloud later.
24. **A listing through a link onto another device says "left out"**,
    where each other call refuses the path for good. A listing that
    fails would fail every scan, which is the failure that this build
    removes.

Verification of this build:

- Tier 1: the provider contract suite has the rule of the listing.
  The walk has one test for each sync mode of the first scan after a
  start with a disk over a synced cloud folder. Eight of the walk's
  tests fail with the fix taken out of the walk. The contract body of
  `MountTable` runs against the fake and the native table: a mount at
  a folder, below it, above it, and beside it. The test of a row with
  no local time fails with that fix taken out.
- Tier E2E, with real disk images: S95 (a disk at an empty folder of
  the cloud folder and one over synced files, then the unmount) fails
  with the binaries of `de1be01` and passes with this build. S96 (a
  `pull-only` mirror and a disk two folders below a folder that the
  cloud removed) and S97 (a folder under a disk on this device that
  gets another name in the cloud) pass with both: S96 guards the
  answer of the mount list, and S97 is the run that the rename task
  asked for.
- No Tier E2E scenario for the row with no local time. Three shapes
  were tried against the binaries of `de1be01` and none failed there:
  300 files written again twice a second for 15 seconds, and an
  upload held in flight by the bandwidth ceiling with the file saved
  again under it, with a burst in its folder and behind an ignore
  rule. The row needs a save between the last read of the upload and
  the tick that records the row, and each shape ended with the daemon
  sending the saved version.
- Google Drive with the test account, in a manual guest with the
  Internet, for the paired rename: a folder with two files synced, a
  disk image was mounted at that folder on the device, and the folder
  got another name in Drive. The engine made no rename on the device
  ("a place of the entry is on another volume") and worked file by
  file: the two files came down under the new name next to the mount
  point, the disk held its own file only, and the trash was empty.
  After the unmount and a scan, the two copies under the old name were
  in the trash, and both sides held the folder under the new name. The
  daemon log held no `WARNING` and no `ERROR` line. The folder of the
  session is in the trash of the account.
- The soak, with the seed and the flags of the builds before: 12
  phases, 794 operations, 19 faults, no violation.
- Open: `core.md` E-73, E-74, E-75, E-76, E-91, C6-15, P-26, P-27.

### The review of pull request #33

Reviewers on another model family than the one that wrote the change
(Gemini 4 Neon, at its highest thinking level) read pull request #33
on 2026-11-29, one after the other: the rule that a folder which is
left out is never read as removed, then the mount list and the look
of the mirror, then the fixes of the first two, the quick check, and
the tests. Each finding was checked against the code before it was
acted on, and two against a real disk image. The third reviewer read
the commit before the remote side of the quick check. A fourth
reviewer (Claude Opus 5.5, at its highest effort) read the fixes of
the third review: the Gemini quota was used up, and the model that
wrote the change is Claude Fable.

| Area | Finding | Verdict |
|---|---|---|
| Provider | A disk that is mounted while a call runs made the objects under it look gone: a listing with files missing, "no such folder", "no such object", a removal in the feed. A `pull-only` mirror removes on that word with no second look. | Fixed. A call that found nothing looks at the scope again, a listing looks again after it read the folder, and the feed looks again with the mounts of that moment (`a_disk_that_comes_while_a_call_runs_never_makes_an_object_look_gone`, `an_object_that_a_disk_just_covered_is_not_reported_as_removed`). |
| Provider | A reading of the mounts up to 250 ms old let a call through a mount that the device does not show (a bind mount on Linux). | Fixed. Each call of the provider reads the mounts of its own moment. Only the planner's "no disk" can be 250 ms old. |
| Provider | A file moved out of a folder under a disk: the move of its cloud object failed as transient, so the upload of the new path was tried again without end. | Fixed. A move whose source is on a disk is refused for good, and the engine uploads the new path (`a_move_of_an_object_under_a_disk_is_refused_for_good_so_the_new_path_uploads`). |
| Engine | The look before a mirror removes a folder read the mounts of this device only. A disk inside the cloud folder of that name was not seen. | Fixed. The provider says whether a folder holds what it leaves out (`a_folder_whose_cloud_folder_holds_a_disk_is_not_removed_as_a_whole`). |
| Provider | The removal of a cloud folder that holds a mounted disk failed without end: no listing shows the disk, so the folder never got empty. | Fixed. A folder that holds nothing but a mounted disk counts as removed and stays (`a_folder_that_holds_nothing_but_a_mounted_disk_is_as_removed_as_it_can_be`). |
| Engine | The mark on the rows of a left-out name gave two answers for one case: a file removed on this device came back after a scan with the disk mounted, and left the cloud with no such scan. | Fixed. Those rows get no mark: this device sees its own files, so the row is the evidence in both cases (`a_file_removed_here_while_a_disk_hid_its_cloud_copy_leaves_the_cloud_afterwards`). The wait for the next scan after an unmount is task E-74. |
| Engine | The walk matched a left-out name by the name rule of this device only. With a cloud folder that folds names and a local one that does not, the rows went and a mirror queued a removal. | Fixed. The provider's word counts too (`a_name_that_only_the_cloud_folder_folds_is_left_out_on_this_device_too`). |
| Provider | The scope check looked at the resolved path only. A link on the disk led back into the cloud folder, a link onto the disk turned a refusal for good into a transient one, and a mount point whose volume does not answer failed the listing above it. | Fixed. The path as it is written decides, and the mounts are asked before anything on the way is touched (`a_link_does_not_change_which_side_of_a_mount_a_path_is_on`). The volume that does not answer has no test of its own. |
| Provider | The provider held its root lock while it asked the volume for its name rule. The tick thread reads the root. | Fixed. No test of its own. |
| Provider | The trash of the cloud folder copied a file across volumes and removed the original. With a disk mounted in that instant, that is a file of the disk. | Fixed. The trash takes a file by a rename only. No test of its own: it needs a second volume. |
| Provider | An upload in flight when a disk is mounted over its folder writes a tag file onto the disk and removes it in the same step. | Not fixed: task P-26. Nothing stays on the disk. |
| Platform | A folder that is asked for as `/System/Volumes/Data/Users/...` missed a mount that the list holds as `/Users/...`. | Fixed (`the_two_spellings_of_the_data_volume_are_one_folder`). Checked with a disk image: a mount made through the long spelling is listed under the short one. |
| Platform | A btrfs subvolume is in no list of mounts, so a mirror would remove a folder with one in it. Before, the walk found it by its device. | Fixed. The mount table of Linux says that it does not cover every volume, and the look at each folder stays there (`a_host_whose_mounts_miss_volumes_still_looks_at_each_folder`). Task E-75 keeps the look with no walk. |
| Platform | The path of a mount point in the list of macOS goes stale when a folder above it gets another name. | Not confirmed. Checked with a disk image on macOS 27: after the rename the list holds the new path. |
| Engine | The name rule for the comparison was read from the folder, which can be a mount point with another rule. | Fixed: the rule of the volume of the root. No test of its own. |
| Platform | A comparison by exact names misses two normal forms of one name on a volume that keeps cases apart, and the fold of the engine misses pairs that APFS folds. | Declined. Both paths are in the spelling that the volume stores: the canonical path of the folder and the path in the list. On Linux the look at each folder answers. |
| Engine | A disk that is mounted between the look and the removal goes to the trash with the folder. | Not fixed: task E-76. Older than this change. |
| Platform | The contract body took `/dev/null` for a path with no mount (a bind mount in some containers), compared two reads of a list that changes, and would pass a list with no root. | Fixed. The body makes up its own paths, compares no two reads, and wants the root in the list. |
| Platform | The read loop of `getfsstat` had no end when mounts keep coming. | Fixed: 8 reads at most, then an error. |
| CI | The contract test of the fake failed on Windows: `/sync/photos/disk` is no absolute path there. | Fixed. |
| Engine | A disk two folders down in a cloud folder that this device removed: the folder on the way was removed "with success" and named again at each look, without end and with no pause. A file here over a synced cloud folder that holds a disk looped the same way through the scan. Opened by the fix "counts as removed" above. | Fixed (choice 22): `a_cloud_folder_that_holds_a_disk_is_never_removed_as_a_folder`, `a_file_here_does_not_take_the_name_of_a_cloud_folder_that_holds_a_disk`, `a_folder_on_the_way_to_what_is_left_out_is_not_listed_for_a_removal`, `a_folder_on_the_way_to_a_mounted_disk_is_as_removed_as_it_can_be`. |
| Engine | A name that the cloud leaves out and that this device hides too (an ignore rule, a disk here) got no mark on its rows: the walk asked the cloud side first. A file removed under the rule then left the cloud when the rule and the disk were gone. | Fixed (choice 23): `a_name_that_this_device_hides_keeps_its_mark_when_the_cloud_leaves_it_out_too`. |
| Engine | A cloud folder that folds names, a device that does not, and a disk that leaves between the listing and the comparison: the other spelling on this device was asked about with the mounts of that later moment, read as a folder that only this device has, and a `pull-only` mirror put it in the trash. | Fixed. The listing says whether its folder holds two spellings as one name (`LeftOut::folds_names`), and then answers for a name that differs in case only (`a_disk_that_left_since_the_listing_does_not_make_another_spelling_local_only`). The first form of the fix matched by case for every cloud folder, and the Linux job found it: a folder `Docs` next to a mount point `docs` kept its rows where the two are two folders. The test tells the builds apart only on a volume that keeps cases apart, and was run on one (a disk image) with and without the fix. |
| Engine | Three wrong "no disk in this folder" answers: a subfolder that cannot be read on a host whose mounts miss volumes, a folder that is itself a subvolume, and a list of mounts that cannot be read when the provider is asked. | One fixed: the provider says yes when it cannot read the mounts (`a_list_of_mounts_that_cannot_be_read_holds_a_disk_under_every_folder`). Two declined. A folder that is a volume of its own is outside by its device, and no intent for it reaches the removal (`VolumeLook::path_is_outside`). A subfolder that cannot be read was first made to count as holding a volume; the fourth review showed that a mirror then waits for good with a false reason, so the look passes over it as before (task E-75 names it). |
| Provider | A disk that is mounted while an upload is in flight: the hidden target read as changed, so the file of this device became a conflict copy; a temp file could land on the disk; a removal under another spelling said "gone" with no second look; the feed reported a file of the disk as changed. | Fixed. The upload looks at the scope after it made its temp file and before its last step, and fails as transient (`an_upload_whose_folder_a_disk_covers_meanwhile_is_no_conflict_and_writes_nothing`, `an_upload_that_begins_as_a_disk_comes_leaves_no_file_on_the_disk`). The removal and the feed look again; no test of their own, each needs a second volume or a gap of microseconds. The staged file that stays behind is task P-26. |
| Engine | A row with no remote time counted as "not touched", so an edit in the cloud that kept the byte count never came down. | Fixed in every mode, in the commits after the one that was reviewed (`a_row_with_no_remote_time_does_not_vouch_for_the_cloud_copy`, `push_only_puts_its_version_back_over_a_row_with_no_remote_time`). The reviewer was right that each mode records the time again: a `push-only` upload has no guard, so it sends the file. The same reading in the planner of a deletion is task E-91. |
| Provider | A listing of a folder that is reached through a link onto another device says "left out", where the document said that the path is refused for good. | Declined as a code change (choice 24). The document now says what a listing answers. |
| Tests | The disk image of a scenario was detached by its mount point. A scenario that fails because the daemon moved the folder left the image mounted. | Fixed: detached by its device. |
| Tests | S97 runs with a provider that gives no ids, so it never reaches the volume check of the paired rename. The tests of a row with no time run no executor. The test of a cloud copy that also differs passes without the fix. No test at the executor or in Tier E2E for a mirror that waits for a disk in the cloud folder. | Accepted as stated, no change of code. The catalog now says what S97 covers; the volume check has `a_place_on_another_volume_takes_part_in_no_rename` and the Google Drive run. The step that records the time is covered where it lives (`a_touch_in_the_cloud_never_turns_a_waiting_local_edit_into_a_conflict`). The test that passes without the fix guards the keep-both case, as asked. The wait of the mirror is tested at the boundary (`a_folder_whose_cloud_folder_holds_a_disk_is_not_removed_as_a_whole`). |
| Tests (4th) | The helper of the disk images forced a detach by the device also after a detach that worked. The system gives a freed device number to the next disk, so another scenario's image, or a disk of the contributor, could be ejected. | Fixed: the forced detach runs only when every try failed. |
| Provider (4th) | On Linux the provider says that a cloud folder holds no disk when a btrfs subvolume is in it: the answer comes from the list of mounts. The removal of such a folder is then asked for at each scan. | Not fixed: task E-75 holds it. Nothing loops, and the document of the trait now says "cannot read", not "cannot tell". |
| Engine (4th) | The match of a name that differs in case only ran for every cloud folder. Where the cloud keeps two spellings apart, a folder `Docs` next to a mount point `docs` did not sync. | Fixed with the Linux job: the listing says whether its folder folds names. |
| Engine (4th) | The look at each folder on a host whose mounts miss volumes read the metadata of every file, and a subfolder that cannot be read held a mirror for good with the reason "holds a disk". | Fixed: the look is what it was before the third review. |
| Engine (4th) | The walk asked whether a cloud folder can leave for every cloud-only folder, in every mode, before the cheaper checks. Each question reads the mounts. | Fixed: asked last, and only for a folder that would be removed. |
| Provider (4th) | The look for "all that is left is on the way to a disk" removed Vapor's own files in each folder before it knew its answer: the temp file of an upload in flight, or the tag file of a live object. | Fixed: the look removes nothing, and such a file does not count (`a_folder_on_the_way_to_a_mounted_disk_is_as_removed_as_it_can_be`). |
| Provider (4th) | A failed read of the mounts reaches the user as a question in `two-way`. An upload can leave empty folders on a disk that is mounted in the instant before its temp file. | Not fixed: task P-27. |
| Provider (4th) | The feed drops an event of a real file when the disk left during the poll. | Not confirmed as a change of these commits: the poll has dropped events by its reading of the mounts since the first commit. The wait for the next scan after a disk leaves is task E-74. |
| Tests (4th) | The new step of S95 could not see a removal that comes again at each scan, and asserted nothing about the folders on the way. One test checks nothing when it runs as root. | Fixed: the disk of the step now covers a synced file, the step counts the removals in the daemon log before and after a scan, and it fails with the walk's guard taken out. The test that depended on the user is gone with its fix. |
