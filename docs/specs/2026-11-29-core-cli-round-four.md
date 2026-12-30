# The fourth round on the core and the CLI

Status: agreed

## Goal

The owner asked (2026-11-29) to finish every open task of the core
runtime, the daemon, and the CLI, and then the tasks of the Mac app,
as one coordinated project. This spec records the choices of the core
and CLI part that have more than one reasonable answer. The Mac app
has a spec of its own.

## Facts

Read from the tree at `de1be01` on 2026-11-29.

- A change of `localRoot` applies to a running daemon, and the profile
  holds behind `reattach` or `recreate`. The sync index and the queue
  keep the paths of the old folder, and an intent for such a path
  fails for good (`core/daemon/src/executor.rs`, "is not inside the
  local sync root"; `docs/tasks/core.md` E-59).
- A command that moves the first profile into the `profiles` list
  copies the top-level `provider` and `syncMode` into the entry and
  leaves them at the top level (`core/cli/src/commands/profiles.rs`,
  `take_profile_list`; `docs/tasks/cli.md` L1-13).
- The CLI has no global flag today. The installed service starts
  `vapord` with no flag, so a flag reaches only a `vapor run` in the
  foreground. On Linux a host with no display already counts as idle
  (`core/platform/src/idle/linux.rs`; `cli.md` L5-1).
- A deletion on the `filesystem` provider moves the file to
  `.vapor/cloud-trash/<UTC day>/<path>` of the cloud folder, kept for
  `trash.retentionDays`. `vapor trash` neither lists nor restores it.
  The trash of a device holds its room in the same way (`core.md`
  P-23, open point 8 of `2026-11-26-core-runtime-round-three.md`).
- A copy of a replaced Drive version that is made late goes to the
  folder and under the name that the file had at the upload. The read
  of the file already returns the folders that hold it now (`core.md`
  P-12).
- The native `ServiceInstaller` registers a real job with launchd. Its
  round trip runs in Tier E2E `--full` on a CI runner for every pull
  request, and in Tier VM. The contract body that the in-memory fake
  runs does not run against the native implementation (`core.md`
  CT-5). A Tier VM guest has a launchd of its own.
- `cargo-fuzz` needs the nightly toolchain, and the repository uses
  the latest stable one (`AGENTS.md` §8.2). `ThrottleWorkgate` and
  `BoundedFsEventRecorder` hold a `Mutex` each and no atomics now, so
  `loom` has no interleaving to explore there (`core.md` CT-9, CT-10).
- The `filesystem` provider reported no ids when this round began (D10 of
  `2026-11-25-cloud-folder-rename.md`; D82 below gives its folders one). An upload replaces the file,
  so the inode of a file does not stay. The inode of a folder stays on
  APFS and ext4, and not on every volume. A volume can give the inode
  number of a removed folder to a new one (`core.md` P-20).

- The Drive provider asks for one scope, the full `drive` scope
  (`core/providers/src/gdrive/oauth.rs`). Google classes it as
  restricted. The narrow scope `drive.file` reaches only files that
  the app made or that the user picked, so a file that another
  program adds to the folder would not sync. A client is in one of
  three states: Testing (100 testers added by hand, each sign-in ends
  after 7 days), in production and not verified (sign-ins last, one
  warning screen, 100 users for the life of the Google project), and
  verified. Verification of a restricted scope asks for a home page
  and a privacy policy on a verified domain, a demo video, and a
  reason for the scope, and Google gives 6 weeks as an estimate. It
  can also ask for a security assessment by an authorized lab each 12
  months, with a fee that the lab sets; Google's pages disagree on
  whether an app with no server needs it. A build already takes a
  client of the user's own from `VAPOR_GDRIVE_CLIENT_ID` and its
  secret at run time. Sources, read 2026-11-29:
  `docs/operations/provider-auth-operations.md`;
  developers.google.com/workspace/drive/api/guides/api-specific-auth;
  support.google.com/cloud/answer/15549945;
  support.google.com/cloud/answer/13464321;
  support.google.com/cloud/answer/13463817;
  developers.google.com/identity/protocols/oauth2/production-readiness/restricted-scope-verification
  (`core.md` P-5).

Invariants that the round touches: a deletion propagates on the
evidence of the sync index only, and keep-both in `two-way`
(`AGENTS.md` §4); with no index row nothing is deleted on either side
(§5); no test installs a service on a contributor's device (§9.8,
§10.1).

## Decisions

### Round 1, 2026-11-29

The owner took the recommendation of seven questions and changed the
sixth.

| # | Decision |
|---|---|
| D1 | When the local folder of a profile changes, the profile drops its sync index and its queue at the moment the user answers the question about the new folder (`reattach` or `recreate`). A path that is set back before the answer loses nothing. With no index row nothing is deleted on either side, and the scan that follows compares each file one time (owner, 2026-11-29). This settles open point 11 of `2026-11-26-core-runtime-round-three.md`. |
| D2 | When the first profile moves into the `profiles` list, the top-level `provider` and `syncMode` leave the file, and the entry is the one place for both. `vapor profiles add` with no `--provider` takes the compiled default, `filesystem`. A top-level value that a user writes by hand stays the default of an entry that sets none (owner, 2026-11-29). |
| D3 | Who counts as a user at the device on a host with no input signal is a `vapor.json` key, `userActivity`, with the values `auto`, `always`, and `never`. It applies with no restart. There is no global flag, because the installed service starts with none (owner, 2026-11-29). |
| D4 | When a transfer finds the volume full, Vapor removes the oldest days of its own trash on that volume until the file fits, and logs it. The rule holds for the trash of a cloud folder on a disk and for Vapor's own trash folder on this device. It never touches the trash of macOS. `vapor trash list`, `restore`, and `empty` cover the trash of a cloud folder on a disk (owner, 2026-11-29). This settles open point 8 of `2026-11-26-core-runtime-round-three.md`. |
| D5 | A copy of a replaced Google Drive version that is made late goes next to the file where the file is now. When the file is in the trash of Google Drive or outside the synced folder, the copy goes to the folder of the upload, and to the cloud root when that folder is gone (owner, 2026-11-29). |
| D6 | The contract of `ServiceInstaller` runs against the real launchd in a Tier VM guest. No test registers a job with the launchd of a contributor's Mac (owner, 2026-11-29). |
| D7 | Fuzz targets for the parsers run on the nightly toolchain in the perf gate job only, with the reason in the toolchain document. The `loom` task is closed with no build, because the two types that it names hold a `Mutex` each (owner, 2026-11-29). |
| D8 | The `filesystem` provider pairs a renamed folder by the inode of the folder and a check of the content, on a volume that keeps inodes. Files, and folders on other volumes, work file by file as before (owner, 2026-11-29). D8 replaces D10 of `2026-11-25-cloud-folder-rename.md` for folders. The check of the content is there because a volume can give a number again. After a start, the scan pairs a folder by its id alone (D82): the id also holds the volume, and on Linux the time when the folder was made, so it names one folder (coordinator, 2026-12-24). |

A later ruling on a local root with no marker is D86 of
`2026-11-29-mac-app-ux.md`: when nothing tells the folder from another
one, its profile holds until the folder takes the marker.

### Round 2, 2026-11-29

Two cases that the build of D8 of
`2026-11-26-core-runtime-round-three.md` found. The owner took both
recommendations.

| # | Decision |
|---|---|
| D9 | In `pull-only`, a cloud folder path that does not exist is not made. The profile waits and asks `root-missing`, as before: the cloud is the source of truth there, and an empty one would empty the device folder. D9 narrows D8 of `2026-11-26-core-runtime-round-three.md`, which holds for `two-way` and `push-only` (owner, 2026-11-29). |
| D10 | A cloud folder path that a hand edit of `vapor.json` sets follows the same rule as one that a command sets. An editor that saves a half-typed path so makes a folder for each saved path. Nothing is deleted, and the configuration document says it (owner, 2026-11-29). |
| D11 | Every answer to a question about a sync root drops the sync index, also where the folder is at the same path as before. The next scan compares each file one time by content, and a deletion that was made on one side during the hold comes back. A row of the index that an answer kept could read as a deletion at a later scan (owner, 2026-11-29). D11 widens D1, which names a local folder at another path. |

### Round 3, 2026-11-29

The owner took the four recommendations, and corrected one fact: a
guest of Tier VM has no route to the Internet by default, and that is
a default, not a ban.

| # | Decision |
|---|---|
| D12 | A disk that is almost full has one effect on sync: a download waits when the free room of the volume cannot hold it. Everything else goes on at the normal pace. The free room of a volume makes no slower pace (owner, 2026-11-29). |
| D13 | The workloads of the heavy-user session stay scripts. One command starts a guest, installs the build, runs the chosen workloads, writes one report with a verdict for each case, and deletes the guest (owner, 2026-11-29). |
| D14 | The coding workload and the workload that moves folders gate a release. The batteries of edge cases run and report, and do not gate (owner, 2026-11-29). |
| D15 | A guest of Tier VM has no route to the Internet by default. A run that tests what needs the Internet, such as sync with Google Drive, starts its guest with it, as a manual guest or as a run of the harness. The Drive workloads in a guest are a leg of `./scripts/release.sh`, with the dedicated test account and a cloud folder of its own for each run (owner, 2026-11-29). D15 replaces the part of D23 of `2026-11-21-isolated-macos-e2e.md` that gives the Internet to a manual guest only, and the sentence of `AGENTS.md` §9.9 that a run of the suite never has it. |

### Round 4, 2026-11-29

| # | Decision |
|---|---|
| D16 | The Drive provider keeps the full `drive` scope, which the product needs. The Google client stays in Testing for now, with the owner as a tester, and no verification is asked from Google yet: the owner is the only user for a long time. A sign-in then ends after 7 days, and the owner accepts that for now. The verification path is decided again before other people use Vapor, so `core.md` P-5 stays open as a gate of general availability. One user is no reason for a lower bar of security, speed, or robustness (owner, 2026-11-29). |

| D17 | In `pull-only`, the question about a cloud folder that is missing does not offer `recreate`. It offers to wait for the folder, and the user can change the path or the mode. An empty cloud folder would be the source of truth there, and the mirror would then move every file of the device folder to the trash (owner, 2026-11-29). D17 follows D9. |

| D18 | The daemon takes an external secret command on macOS too: `VAPOR_SECRETS_COMMAND` names a program that keeps the secrets, as it does on Linux today. With no such variable, macOS keeps the login keychain. The daemon logs at each start which store it uses, and `vapor doctor` shows it, so a store that somebody set is never hidden. The e2e runner uses the command to give each sandbox a store of its own in memory: a keychain on the host cannot be made silent, because a write to a locked keychain asks the user (owner, 2026-11-29). D18 widens the rule of `AGENTS.md` §6 for macOS. |

### Round 5, 2026-11-29

| # | Decision |
|---|---|
| D19 | In `push-only`, the question about a device folder that is missing does not offer `recreate`. Vapor waits for the folder, and the user can put it back or change the path or the mode. An empty device folder would be the source of truth there, and the mirror would remove every file of the cloud folder (owner, 2026-11-29). D19 is the rule of D17 for the other side. |

### Round 6, 2026-12-05

| # | Decision |
|---|---|
| D20 | A deletion can also rest on the record that this device wrote before an upload whose outcome it never recorded. The record counts only when the cloud copy is exactly what it says. The deletion then goes to the cloud as every other deletion does, into the trash of the provider. With no such record, or with a cloud copy that differs from it, the rule of the sync index holds and keeping data wins (owner, 2026-12-05). The case: a save, a daemon that is killed before it records the upload, and then a deletion of the file. Before D20 the file came back. |
| D21 | A task list has two states. A task that must be done is TODO. An idea that may be done is BACKLOG, and it never holds work back. A bug or an improvement that a change finds, and that is related to that change, is fixed in the same change: it gets no task of its own (owner, 2026-12-05). |
| D22 | The key `autoLaunch` and the registered service always agree, at every door. `vapor config set autoLaunch false` removes the login job and the supervisor job, as `vapor service uninstall` does. `vapor config set autoLaunch true` registers them, as `vapor service install` does. `vapor init --auto-launch off` does the same when a job is registered. Before D22 the CLI wrote the key only, and the daemon still started at the next login (owner, 2026-12-05). |
| D23 | `vapor service install` copies `VAPOR_SECRETS_COMMAND` from the environment of the command into the service definition (the launchd job, the systemd unit), as it does for `VAPOR_DIR`. The daemon that the service starts then uses the same secret store as `vapor auth login`. The command line is readable in that file, so the documents say that it must hold no secret. Vapor has no `vapor.json` key for the program: a hand edit of that file must not be able to start a program (owner, 2026-12-05). |
| D24 | A cloud folder that the user deletes on the device can hold files that Vapor does not sync and that the device never showed: Google Docs, Sheets, and Slides, shortcuts, and files with `/` in the name. Vapor does not send them to the trash with the folder. The files that sync go to the trash. The folder stays in the cloud with the other files, and Vapor asks one question: remove them too? Until the user answers, the folder is back on the device, empty. The rule that Vapor never deletes a cloud object that it did not compare has no exception for these files (owner, 2026-12-05). The owner saw three options: leave it, so that the folder goes with those files and nothing asks; keep the folder and ask; keep the folder and never ask, so that it comes back each time. The owner chose the second. |

### Round 7, 2026-12-06

Two rules for a rename that goes file by file, or as a folder after an
edit. The owner answered "do whatever you recommend", and the
coordinator settled the details with the recommendations.

| # | Decision |
|---|---|
| D29 | A folder that this device renamed after an edit in a few of its files is one move of the cloud folder. The engine tells the folder by the first 16 files that the sync index holds under it. 12 of them must be unchanged (the size and the time), and each other one must be a regular file at its place, with any content. A folder with fewer rows needs the same share, rounded up, so one to three rows need all of them. The edited files go up after the move. The owner accepts the side effect: a copy that kept the times of its files, with a few edits, whose original was removed, moves as the original. One limit stays: the changes feed of a cloud folder on a disk tells a renamed folder by its first 16 entries, and each of them must be unchanged (owner, 2026-12-06). Where the volume tells folders apart, a copy whose original was removed is another folder: its files go up as moves of single files, and the old cloud folder goes to the trash of the cloud (coordinator, 2026-12-24). |
| D30 | The deletion of a synced file waits while a file of the same size waits for its transfer, because that file can be the same one under a new name: on this device an upload, from the cloud a download. The wait ends at the latest 5 minutes after the later of two moments: the deletion was queued, or the profile started to sync. The daemon keeps the cloud size of each queued download in memory, at most 4 096, and a download whose size it does not know can be of any size, so after a start a deletion waits for any download. Every other deletion goes after the short wait of before, 9 seconds at most. The wait counts no try: the status shows the deletion as pending with its reason, never as blocked (owner, 2026-12-06). A deletion that waits is planned again after as long as it has waited, from 3 up to 30 seconds, so it goes at most 30 seconds after the transfer of its size left the queue. Until its wait ends, it takes only the planner places that other due work leaves, and at its end it is planned at its usual place, so with one planner place too the waiting deletions leave the planner to the transfers that end their wait. D30 qualifies D1 of `2026-11-24-mass-delete-guard-removal.md`, "a deletion propagates at once". |

### Round 8, 2026-12-07

The coordinator settled these with the recommendations of the
assessment of the open folder-move tasks (coordinator, 2026-12-07).

| # | Decision |
|---|---|
| D32 | A folder that this device moved into another folder is one move of the cloud folder also when a file that is new, or changed, reaches the upload gate first: such a file pairs nothing by its content, and sent first it would make the folder in the cloud. At the gate it waits when a folder whose deletion is queued, and that is gone from this device, has its index rows held by a folder above the file that is new to the index, by the evidence of D29. The move is then owed, and the file goes up after it, or one by one when the move is given up. The gate reads the newest 4 096 queued deletions, one time in a tick, from a partial index that holds the deletions only, so with no deletion queued it reads nothing, and keeps the newest 256 folders among them. The window counts the deletions of files too, so it is wider than the folders kept (coordinator, 2026-12-07, after the review of the PR). An older folder deletion is not seen, and the files then go up one by one, as before. A pair of folders is compared one time while its answer stands, and the tick thread reads no file content (coordinator, 2026-12-07). |
| D33 | When another device gives a folder other capitals in the cloud (`docs` to `Docs`), the walk leaves the folder under its old spelling on this device while work runs under it. Until the rename, new work at or under that spelling waits in the planner, and work that was planned before waits at the upload gate, for every provider: with a cloud that matches names exactly (Google Drive) it would reach a path where the cloud has nothing, so a file saved with no change would read as a file that the cloud deleted, and a file with new content would make a second cloud folder. The wait ends with a walk that renames the folder or finds no change of spelling, or at the latest 5 minutes after the walk that decides the folder was due. A walk ends only the waits of the names that it compared, and only when it asked for the listing after the newest report of the change. It counts no try: the status shows the work as pending with its reason, never as blocked. The wait begins when the changes feed reports the new capitals and leaves the rename to a walk, or at the end of the slice of a walk that compares the folder, whichever comes first. It exists only on a volume that folds names, so it holds the work under every spelling of the folder. The walk waits only for work that is in progress, so the work that waits does not make the walk wait longer. The cost: while the rename waits, all other work under the folder waits too, in every spelling and from both sides, for as long as the transfers run that were in work when the cloud changed the capitals. Then it lasts until the next walk of the folder, which is due at most as long again and never more than 5 minutes later. A file that the user moves into the folder in that time waits with the other work, and the removal of its old place waits 5 minutes at most: when the rename waits longer, the file leaves the cloud for a short time, comes back as a new object, and its history in the cloud starts again. The wait ends by itself, and nothing is lost. The daemon keeps the folders that wait in memory: after a start, the wait begins when the feed reports the change or the scan reaches the folder (coordinator, 2026-12-07). |
| D35 | While a walk runs, a file that is missing at its old place is not yet known to be removed: the walk can still find it at a new place. So the deletion of a file that has an index row also waits while a reconcile walk of the profile runs. It is the wait of D30, with its bound: it ends with the walk, or at the latest 5 minutes after the later of the queue time and the start of the sync, and past that the deletion goes as it did before. The wait counts no try, takes only the planner places that other due work leaves, and its reason names the scan of the folders. It closes a race of D32 after a stop of the daemon: the walk at the start queued the deletion of the old folder before it listed the new place, and the deletions of its files went to the cloud before the gate could pair the folder. A deletion that an answer of the user queued does not wait for a walk: the answer decides the path. The D30 wait for a transfer of the same size still holds it (coordinator, 2026-12-07). |
| D38 | D38 is D35 for the other direction. A removal that the cloud reports for a synced file (the file has an index row and is still on this device) also waits while a reconcile walk of the profile runs: the walk can still find the file at a new place in the cloud, and the download there is the move. It is the wait of D30 with the bound of D35: the same stored reason, no try counted, the same planner places, and a removal that an answer of the user queued does not wait. The hold applies where something can find the move. In `two-way` it always applies. In `pull-only` it applies only when the index row holds the id of the object: a download finds a move only in `two-way`, and the walk pairs a file with a new place by its id only, so with no id the hold would only delay the removal. In `push-only` a cloud removal ends before the hold. The race exists only when the scan at a start lasts longer than the 60 seconds that removals from the cloud already wait after a start (`CLOUD_REMOVAL_SETTLE_MAX_SECONDS`), or with a provider whose feed keeps its place over a restart and has no ids. A walk longer than the bound is the stated limit: the removal goes, the file goes to the trash of this device, and the file at its new place comes down as a download (coordinator, 2026-12-07). |
| D49 | In `two-way`, a download whose folder is not on this device, while the index holds other files under that folder, waits for the move that the cloud is owed. A download at that moment would make the folder again under its old name, and the move would be given up, with the folder in two parts on both sides. The wait counts no try, and `vapor status` shows its reason. The check runs at the plan and again when the download gets its place. It ends when the folder is back, when the index holds no other file under it that still syncs, when the move is owed (the download then goes with it), or 5 minutes after its first wait in this run of the daemon. Then the download goes, and makes the folder again. The removal of the folder by the user does not wait for such a download. Only the engine makes the folder of a download, after the check; a provider makes the file only. A folder that leaves after the check gives a new plan, with no try counted. A start that fails removes the folders that it made, while they are empty and no other download goes into them, and that removal is no deletion of the user (coordinator, 2026-12-11). The move removes the staged files that the folder took along, by their exact names, and never through a link that leads out of the root. A `pull-only` mirror puts back what this device does not hold, so its download does not wait (coordinator, 2026-12-07). |
| D48 | A folder that gets another name or another place in the cloud while work runs under it stays one folder on this device and in the cloud, as with no work under it. Two parts build it. (1) An upload does not make a cloud folder again that the sync index knows and that the cloud no longer has at that path. It waits with no try counted, and `vapor status` shows the reason. The wait ends when the changes feed reports the rename, or when the feed names the removal of that folder or of a folder above it. It also ends with a read of the feed that began 5 minutes or more after the wait and that ended with no error, also when the read names nothing about the folder. An answer that asks for a scan of every folder (the feed lost its place, or a new baseline) does not end the wait: that scan ends it. So that each wait has an end when the feed never answers, a scan that compared the folder ends the wait too: that scan listed the folder above it in the cloud with no error, so it read the cloud itself. If the scan pairs the folder by its id, the rename follows. After an end with no rename, the upload makes the folder, because keeping data wins. The wait asks for no walk. Only `two-way` has this part: nothing goes up in `pull-only`, and in `push-only` the tree of this device makes the folder again at once. (2) From the report of the rename until the rename is made on this device, new work under the old path and the new path waits, and work in progress ends or stops at its next step. Then the folder gets its new name here in one step, with its rows, and the waiting work goes on under the new path. This wait lasts while work runs that began before the report, and at most 5 minutes from the end of that work; then the two paths go file by file. `two-way` and `pull-only` have this part. In `push-only` the name of this device stays, so nothing waits. A save under the folder can reach the cloud later than before. The daemon keeps both waits in memory, and the scan of the next start pairs the folder by its id (coordinator, 2026-12-11). |

The coordinator answered the plan of the fix for a suspended profile.

| # | Decision |
|---|---|
| D36 | A new runtime of a profile starts only after the workers of its earlier runtime ended and their records are stored. A worker is a compared deletion, a move of files that do not sync, or another job of the worker pool, such as a hash, a probe, or a step of a transfer (coordinator, 2026-12-07). The drop of the earlier runtime then waits for no step of a job on the tick thread. The rule holds for a profile that the engine suspended after a failure, and for a profile whose runtime ends while the daemon runs, such as a change of its folders or its mode in the file. A thread of its own waits for the workers and stores their records through a connection of its own to the state database, because the runtime that failed can be in any state. While the next try of a suspended profile waits for that thread, the reason in its status says so, with no new field. A store that fails writes a WARNING. The stop of the daemon keeps its one deadline of 4 seconds. No new timeout bounds the wait: a worker whose call never returns holds the profile (coordinator, 2026-12-07). |

The review of the build of D4 for the trash of this device found that
the trash folder of a volume had no folder for each install. The
coordinator answered four questions.

| # | Decision |
|---|---|
| D25 | The folder of an install in the trash of a volume is named after the `deviceId` of `vapor.json`, as 16 hex digits of a hash of it. It is not a hash of the runtime directory: two Macs of one person have the same runtime directory and the same user id, and a disk that moves between them is the main case of two installs on one volume. The device id is one for each install already, needs no new file, and the CLI reads it with no daemon. The hash keeps a value set by hand from ever being a path. A change of `deviceId` leaves the folders of the old id where they are, and nothing lists or purges them: `vapor config set deviceId` and the configuration document say so. A scope that is stored at first use, and that does not follow a later change, is a BACKLOG idea. A second user of one device cannot make a folder next to the one of the first user, because `.vapor` on the volume is open to its maker only. The discards of the second user are copies to the trash of their runtime directory, with one WARNING for each volume in a run; the mode of the shared folders is a BACKLOG idea (coordinator, 2026-12-07). |
| D26 | The place is `<volume root>/.vapor/volume-trash/<install>/<profile>`, a folder name that a runtime directory never holds. So the trash of the runtime directory and the trash of a volume never share a folder, also where the runtime directory is `<volume root>/.vapor` (coordinator, 2026-12-07). |
| D27 | Entries in the old place, `<volume root>/.vapor/trash/<profile>`, are not read any more. Vapor is pre-GA with no users; the CHANGELOG names the folder to remove by hand (coordinator, 2026-12-07). |
| D28 | The purge and the take read the whole folder of this install on the volume of each local folder of `vapor.json`, with no filter of profile ids. The three commands read the same folders as the purge, so the purge removes nothing that `vapor trash list` does not show. A profile that runs purges its own folder at home and on the volume of its local folder; its folder on a volume that the local folder left is purged as the one of a profile with no runtime, while another local folder of `vapor.json` is on that volume. The trash on a volume that no local folder of `vapor.json` is on (the profile left `vapor.json`, or its local folder moved to another disk) is not reached and stays past the retention; the configuration document says so. A record of each volume trash folder that an install made is a BACKLOG idea (coordinator, 2026-12-07). |

A review of the build of the question about a file against a folder
found that an answer could act on a name that had changed since the
question. The coordinator decided the rule. A second review found
that the approval with which an answer queued its deletion stood in for
the index rows; D37 replaces that part of D34 and leaves the rest.

| # | Decision |
|---|---|
| D34 | An answer to a question about a file against a folder applies only while the name is still a file against a folder. Before it moves or removes anything, Vapor reads the side on this device and asks the cloud for its side. When a side is gone or has the kind of the other side, the answer is recorded as applied with nothing to do, and a walk follows. An answer that keeps the cloud's side removes the sync index rows at the name and under it before it acts. An answer that keeps this device's side also acts only while the cloud side is what the question showed. The question keeps as its evidence the set of cloud files that the index cannot vouch for, each with its path, its size, and its hash or time. A file that its row vouches for is covered by the row. When the cloud holds such a file that is not in the set, or a file of the set as another version, nothing moves: the answer is recorded as applied with a summary, and the question is asked again with that file named. A file of the set that left the cloud asks nothing. A question that was asked with no listing of the cloud folder showed no such file: its answer acts at once when the cloud folder holds none, and asks again with a file named when it holds one. With equal evidence, the answer removes the rows of the files of the set and stands in for them: the cloud side goes to the trash of the provider, also when it synced and changed in the cloud since. The rows of the other files stay, and the deletion compares those files with them. The question says when the cloud side changed in the cloud since the last sync, for a file here against a cloud folder and for a folder here against a cloud file (coordinator, 2026-12-07). |
| D37 | The removal that an answer orders rests on index rows written from the look at the answer, and no approval stands in for a row. The rows from the look, the deletion, and the record that the answer is applied go in one write: a crash leaves all of them or none. A row from the look holds what the look read: the size, the cloud time, the id, and the hash only when the listing or the stat gave one. It has no local time. A row with no hash and no tag lets its deletion go when the object has no tag, is a file, has the same size and cloud time, and the same id where both have one; the deletion reads no content for it. The look reads no content, so a write between the look and the deletion that keeps the size and the cloud time is not seen; the file is in the trash of the cloud for the retention. The upload guard never uses that rule. A file past the listing cap of the look gets no row: its deletion is refused, and the question comes again for it. A file that a deletion of the answer keeps opens its question at once. A download under a file here reads the cloud file with one stat for the question, and waits with no request while the question shows a file or its answer waits to act. A question that gets a reason later is withdrawn and opened again in one write, and an answer to the old one fails and names the new one. When the question opens again, the earlier answer no longer holds. The write that opens it removes the deletions of that answer that wait in the queue. A deletion of that answer that is under way ends with no request when the question about its name, or an answer to it that is not applied yet, waits at its path or above: when its look comes back, so a cloud folder expands no more, and right before its request, in the pass that sends it. Each pass reads those questions once. Only a deletion whose request is out ends its one file. Such an end counts no try, leaves no failure, and logs no warning. A row from the look lives only while a deletion of the answer at its path uses it. A row from the look is known by two things: it has no local time, and it was written at the moment when the answer acted. The deletion that ends (done, refused, or failed for good) takes the row at its path, and the last deletion of the answer takes every row from the look that is left. The rows go too when the question opens again, when every deletion leaves the queue, and when the rows move to another path. A row from the look is evidence for one thing only: the removal that the answer ordered. A deletion goes by it while a deletion that the answer queued waits or is in work at its path or above it, also a deletion that waited since before the answer: it removes what the answer removes. Every other work reads the row as no row, so it replaces, removes, and moves no file by it (coordinator, 2026-12-10). The look starts as a deletion starts: not under a pause, not without the cloud root, not under `Suspended` (coordinator, 2026-12-07). |

### Round 9, 2026-12-07

The review of the three commands for the trash of a cloud folder on a
disk found that two devices, or two profiles of one device, on one
cloud folder act on the file of a comparison of the other: the purge,
a take of room, an empty, and a restore. Each one kept the files of
its own records only. The coordinator answered.

| # | Decision |
|---|---|
| D39 | A compared deletion in a cloud folder on a disk takes its object into the comparing area, `.vapor/cloud-trash/comparing/<install>/<profile>/`, with the `<install>` and the `<profile>` of the trash folder of an install on another volume (D25, D26). No reader of the trash reads that area: the list, a restore, an empty, the purge, and a take. At the first poll after a start, the owner ends everything in its own folder. With a record, the record decides. With no record (the database was set aside, the profile was made again), the object goes back to its path with no replace, and next to it, by the rule of a restore, where the path is taken. Keeping data wins. An install makes entries, and looks for the ones that a stop left, only in its own folder there, and the scan of it runs on a worker. A record ends its entry in the folder of any install of its profile, because it comes from the state database of that profile and the device id can change between two runs. Every rename refuses a taken name. The cost is one more rename for each compared deletion (coordinator, 2026-12-07). D39 replaces the days in use of the build of D4: no reader of the trash reads a record now. |
| D40 | The format of the record and the schema version do not change. A record whose place is in a day of the trash ends at the next poll, and its file stays there, listed and restorable. Every item that has no case left goes, tests included (coordinator, 2026-12-07). |
| D41 | An install that cannot store a `deviceId` gets a new id for each run, so it has no stable folder in the comparing area. A record still ends its comparison at the next start: the place that it noted decides when it is under the comparing area and names this profile, whatever its install part is. The put-back with no record runs only for a stored id. An object that such an install leaves with no record stays in the comparing area: no device lists or removes it, and a person can move it back by hand (coordinator, 2026-12-07). |
| D45 | `vapor trash restore` and `vapor trash empty` act directly on the files of the trash of the cloud folder for every profile, also one that the daemon runs. The route through the daemon goes, because the comparing area leaves it no case: the IPC method, the two provider functions, the check that the runtime still holds the profile, and the hold of the runtime lock for the read of the records (coordinator, 2026-12-07). D45 replaces the route that the build of the three commands chose under D4. |

### Round 10, 2026-12-07

The HTTP transport on a network that inspects TLS, and a proxy that a
script names. The coordinator took the recommendations, and added D46
after a test on a contributor's Mac showed what a script that never
ends costs: the system ran it at one full core for some minutes, and
nothing that Vapor does stops it.

| # | Decision |
|---|---|
| D42 | On macOS Vapor follows a proxy that a proxy auto-configuration (PAC) script names. Vapor reads the script with a cap and a timeout, and the system runs it for `https://<host>/` only. A script that cannot be read, or that does not end, gives direct requests and one WARNING. WPAD, where the device finds the script by itself, is not followed (coordinator, 2026-12-07). D46 bounds the case of a script that does not end. D50 replaces the last sentence, the one about WPAD. |
| D43 | Two limits are stated, not built. Linux and Windows run no script until their tasks. No proxy sign-in is followed other than a user and a password in the address of the proxy (coordinator, 2026-12-07). |
| D44 | After a certificate of an unknown issuer, Vapor reads the certificate authorities of the system again, at most one time each 10 minutes. An authority that an administrator adds while the daemon runs is then trusted with no restart (coordinator, 2026-12-07). |
| D46 | Vapor bounds what it starts in the process of the system that runs a script, because it cannot stop a script there. (1) At most one run is in flight in the process, and the other requests wait for its answer. The answer for each host is kept for the recheck time of 30 seconds, so a normal script runs one time for each host and interval. (2) With no answer in 5 seconds, requests go directly, with one WARNING when that state starts and one INFO when it ends. No lock is held while a run is open. (3) A script text that gave no answer is not run again in that process, and no script at all runs for one hour after it. So a server that gives a new looping text at each read starts at most one run each hour. (4) A run with no answer in 5 seconds stays open, because the system still delivers the answer to a client that waits for it. A late answer ends the mark of its text, the pause, and the WARNING state, so a script that was only slow works again with no restart. A late failure keeps the mark and the pause. Measured in a Tier VM guest: a script that ended after 12 seconds answered at 12 seconds; a script that never ends kept one core of the system process busy for about 2 minutes, then the system ended that process for its CPU use, the open run got a failure (CFNetwork error 308), and the next script answered at once. The same script with the run abandoned after 5 seconds also kept a core busy for about 2 minutes in the guest, with no failure to the client, and for 6 to 7 minutes on a Mac host. The thread of a run that the system never answers ends the run after 10 minutes, which counts as a late failure, so one run thread at most exists in the process. The read of the script gets one deadline of 30 seconds, the name lookup of its host included, and a read that ends later counts as a script that cannot be read. (5) No test and no tool of the repository runs a script that loops or waits on a host or on a CI runner (coordinator, 2026-12-07). |

### Round 11, 2026-12-07

Two devices that make the same new cloud root in Google Drive at the
same moment make two folders of that path (`core.md` P-25). The owner
ruled on the merge on 2026-12-06 (D31). The coordinator settled the
details on 2026-12-07.

| # | Decision |
|---|---|
| D31 | When two devices make one new cloud root in Google Drive at the same moment, the device of the folder that Drive made later merges it into the folder made first, and takes that folder as its root. An empty later folder goes to the trash of Drive. The files of a later folder move into the folder made first by the merge of two folders, and the later folder then goes to the trash (owner, 2026-12-06). A child whose name the folder made first holds goes to the trash with the later folder only when this device made it and it still holds what this device sent. Any other such child stops the merge: nothing goes to the trash, and the profile asks `root-replaced` as before. No child gets the name of a conflict copy. The switch drops the sync index, as every change of root does. A later folder with more than one page of children is not merged, and the profile asks `root-replaced`; that is a stated limit (coordinator, 2026-12-07). |
| D47 | The engine learns the new root by a question to the provider at the probe of the cloud root, and the state in Drive is the record. While the merge runs, the profile holds with no question: the status shows the hold with its reason, the daemon logs one INFO line at its start and one at its end, and no try is counted. The hold always ends: in the folder made first, or in the question `root-replaced`. The provider moves files only while no work of the profile is in flight. A pause by the user stops the merge, as it stops each other write to the cloud, and a pause that outlasts the time of the record ends it: the profile then asks (coordinator, 2026-12-10). A `push-only` profile switches with no new confirmation: its confirmation is for the folder at that path (coordinator, 2026-12-07). D31 and D47 make the one exception to the rule of `AGENTS.md` §1 that a root that is present without the adopted identity is put to the user as a decision. |

### Round 12, 2026-12-11

A device with automatic proxy discovery on, on a network that has no
proxy script, got a WARNING from each start of the daemon. The system
itself names an address there, `http://wpad/wpad.dat`, and Vapor
followed it as an address that the user set.

| # | Decision |
|---|---|
| D50 | D50 replaces the last sentence of D42. On macOS the system can name a script address that automatic discovery gave, and Vapor follows it. The address is a discovered one when the system reports discovery as on: it does so only with no script that the user set. A discovered address that cannot be read, or that gives a page that is no script, gives direct requests, no WARNING, and one INFO line for each change of that state. A request waits at most 1 second for the first read after a start or a change of the setting. The read goes on, and a script that arrives late is used from the next request on. No request waits for a later read. A script that the user set keeps its warning and its wait (coordinator, 2026-12-11). |

A link in the local folder is no part of the sync, but the scan went
into one, and a removal could read a link as the file that had its name.
The rule "a link is never followed and never synced" needed an answer
for a link that has the name of something in the cloud.

| # | Decision |
|---|---|
| D51 | In `two-way`, a link or a special file here that has the name of a cloud folder asks the `type-mismatch` question, with index rows for the folder or with none. The question offers `keep-both` and `prefer-cloud` only, and its text says what the entry is: a link never goes up, so `prefer-local` would remove the cloud folder and put nothing in its place. While the link is there, nothing under the name is read as removed, and no file leaves the cloud, so a user who moved a folder to a larger disk and left a link to it loses nothing. A user who wants the folder gone from the cloud removes it with no link. A link that takes the name after the question opened makes it another name than the question showed. Then no answer moves anything: the answer is recorded, the question about the link opens at once, and the cloud folder stays (coordinator, 2026-12-11). |
| D52 | The mirrors ask nothing, and a link counts as the file of their written rule. Nothing goes through it, and it never goes up. In `pull-only` the link itself goes to the trash, then the cloud folder comes down. In `push-only` the cloud folder is removed, and nothing goes up. Both sides are then equal for sync, with no work that repeats (coordinator, 2026-12-11). |
| D53 | A download never replaces a link. `two-way` asks the question of D51 with its two answers. In `pull-only` the link itself goes to the trash, and the file comes down. In `push-only` the cloud file is removed, as the mirror removes a file that this device does not have (coordinator, 2026-12-11). |

### Round 13, 2026-12-11

The Mac app gets a pane for the decisions, and it must ask for a
confirmation before an answer that has no undo. The payload gave a key
and a label only, so the app would have had to guess the danger.

| # | Decision |
|---|---|
| D54 | Each option of a question says what it loses: `none`, `trash` (an undo exists), or `permanent`. The core computes the value when the question is read, from the settings of that moment, and stores none. A surface asks for a confirmation before an option that loses data for good (coordinator, 2026-12-11). |

### Round 14, 2026-12-11

The Mac app gets a pane for the trash, and it calls `vapor trash` with
`--json`. A disk that was away left its place out with no word. An
empty could remove items that came after the list that the user saw. A
refused restore gave a text of the system, and no cause that an app
can name.

| # | Decision |
|---|---|
| D55 | `vapor trash list` names each place that it could not read, with its profile, its folder, a code (`away` or `unreadable`), and the reason, and still succeeds. A folder with no marker is `away`, and so is a local folder that a profile adopted and that is not there. The reason says only what is known: the disk may not be connected. The list gives a count, a size, and a mark for each profile and place. `vapor trash empty --yes --mark` removes the set that has the mark, or refuses with the code `trash-changed` and removes nothing. With no mark, `empty` does what it did, but leaves a file whose name no list can show. A refused `vapor trash restore` gives a code too, and a code names a cause only where Vapor checked that cause itself: `trash-in-use`, `trash-gone`, `trash-blocked`, and `trash-restore-failed` for the rest, with the text of before (coordinator, 2026-12-11). |

### Round 15, 2026-12-11

The review of the decisions pane of the Mac app found that an answer
names a number, not the question that the user read. The daemon
rewrites a question under its number, so an answer could remove a
version that no list had shown. An answer that said `trash` could also
remove for good, when the trash went off before the daemon applied it.
An app on macOS could not answer about a name with an accent, because
the system decomposes the accents of each argument. And with a
`vapor.json` that cannot be read, the list of the questions was empty
and the command succeeded.

| # | Decision |
|---|---|
| D56 | `vapor decisions` gives each question a mark over what the user reads and what decides what an answer does: the text, the options, what each option loses, and the evidence, and no time. `vapor decisions resolve --mark` answers the question that has the mark, or refuses with the code `versions-changed` and does nothing. An answer with a mark keeps the loss that the user saw. When it would lose more at the moment when the daemon applies it, the daemon does not apply it, opens the same question again with its new loss, and says why in the timeline. It does not apply that answer later. With no mark, nothing changes for a terminal (coordinator, 2026-12-11). The rule holds for the folder that a `root-replaced` question is about too: when another folder takes its place, the question names that one and its mark changes, and `reattach` adopts only the folder that its question named, with a mark or with none. |
| D57 | A command compares a name that it takes with the stored names in one Unicode form: the option of a question, and the id of an item in the trash of a cloud folder. Two stored names with the same text are refused, also when one of them is the given name byte for byte, because an app on macOS cannot say which one it means. The message names both and says that they differ only in the Unicode form (coordinator, 2026-12-11). |
| D58 | A command fails when it can give nothing, and it names the problems when it can give a part. With a `vapor.json` that cannot be read or that is empty, `vapor decisions`, `vapor ignored`, and `vapor auth status` fail with a code and the reason, and `vapor trash list` and `vapor profiles list` succeed and name the reason. `vapor profiles add` still repairs an empty file (coordinator, 2026-12-11). |

### Round 16, 2026-12-11

The owner decided the onboarding of the Mac app: "In the onboarding the
sign-in comes before the profile, in the app and in `vapor init`. The
CLI can sign in for a profile that does not exist yet. A sign-in stays
when the user stops, and the next start of the onboarding goes on at
the folders. Nothing exists on the device before Start." (owner,
2026-12-11; D21 in the spec of the Mac app.) `vapor init` signed in
first already. But it wrote the profile before its last question, and
a running daemon then made the folders. Its question about a one-way
mode came before the start, and no command signed in with no profile.
The owner decided the folder steps too: "even if we have a default, i
want to show to the user a browser of directories so the user can
select (or create a new folder) for the cloud folder, btw for the
local folder we also must show a browser of directories" (owner,
2026-12-11; D22 in the spec of the Mac app). `vapor init` took a typed
path for each folder, and no command listed the folders of an account.

| # | Decision |
|---|---|
| D61 | A sign-in with no profile is stored under the id that the first profile gets. `vapor auth login --provider` makes it, `vapor auth status` lists it as `pending`, and the first profile takes it. `vapor init` asks for the provider, the sign-in, the two folders, the mode, and the start at login, shows a summary, and asks `Start now`. Before that yes it writes the sign-in and nothing else. The question of a one-way mode comes right after the start, also in a terminal: "Enable <mode>", and after a no the profile syncs nothing and `init` offers `two-way`. `init` finds the question of the daemon or opens it, in one write, so there is one question. `init` never writes the acknowledgement: a yes on the terminal is the answer of `vapor decisions resolve --mark`, and with `--json` the question is in the report (coordinator, 2026-12-11). |
| D62 | Both folder steps show the folders of one place, in the app and in `vapor init`. A new folder is a path until the start: the daemon makes it at its first contact, as it makes `/Vapor`, so a user who stops leaves no folder. `vapor folders list` gives one level: folders only, sorted by name, at most 5 000. Two folders of one name are one row, and its path stands for the folder that the cloud made first. A name that no path can name, such as a `/` in a Google Drive name, cannot be chosen. A look into an account runs in `vapord cloud`, because only `vapord` reads a stored sign-in on every build, and it writes its lines in the log and no other file, the secret store included. `vapor profiles check` says what is at each folder and what would stop the profile, with the rules of `profiles add`, and `vapor auth account` names the account. A path from an app comes on `--stdin`, which keeps its letters. A path on the command line takes the letters of the folder that the cloud has, and it is refused when the cloud has the text in two Unicode forms (coordinator, 2026-12-11). |

### Round 17, 2026-12-23

A run on `main` showed that a mirror could empty the other side at its
first contact. The user has `Photos`, types `Photo` as the local folder
of a `push-only` profile, and confirms the mode. Vapor made the folder
`Photo`, empty, and two seconds later the cloud folder was empty too. A
disk that is not connected gave the same. The owner decided: "it must
behave similar as the pull-only sync on the 'cloud folder does not
exist' case, where vapor does not make it and waits and asks" (owner,
2026-12-23). The build then found that `pull-only` kept D9 for a cloud
path that changes later, and not at a first contact: there it made the
cloud folder, and the mirror moved every file of the device to the
trash.

| # | Decision |
|---|---|
| D63 | Vapor never makes the folder that a mirror copies from: the device folder of a `push-only` profile, the cloud folder of a `pull-only` one. D63 completes D9, D17, and D19: it holds for both mirrors, and for the first contact too. The profile waits and asks `root-missing`, with no `recreate`, and nothing is removed on the other side. A first contact that finds no folder ends the confirmation of the mirror, and the profile asks for it again when a folder is there, because nobody can tell that folder from another disk or from an empty one. (Replaced by D68: the confirmation keeps what tells the folder.) The setup names the missing folder before Start, in the app and in the CLI. No profile makes a local folder that the enabled `push-only` profile of the same device copies from (owner, 2026-12-23; the confirmation and the shared folder: coordinator, 2026-12-23). D63 narrows D62: a new folder is made at the start, but not that one. |

### An empty source, 2026-12-23

D63 stops Vapor from making the folder that a mirror copies from. The
reviews of that change found other ways to an empty folder at the first
contact, with a yes from before: another profile that makes the folder,
a swap while the daemon is stopped, a path in another spelling, a state
database that takes no write. A guard for each of them left a new one
each time. The owner decided the rule for all of them, by the card:
"Vapor stops and asks one more time: 'This folder is empty. The mirror
removes every file in the cloud. Continue?' Also for pull-only, with the
cloud folder. Only at the first start of the profile with that folder."

| # | Decision |
|---|---|
| D66 | A mirror whose source is empty at its first contact with that folder asks one more time, whatever the user confirmed before. The question says that the folder is empty and that the mirror removes every file on the other side. It holds for the device folder of a `push-only` profile and for the cloud folder of a `pull-only` one (owner, 2026-12-23). (Narrowed by D99: a yes to a question that already said so is enough.) A folder that holds only what Vapor or the system puts there (the marker, `.vapor`, `.DS_Store`) is empty. The confirmation of a mirror names the provider too, because one path can name a folder in two clouds. `vapor trash restore` puts no file into a missing folder that a `push-only` profile copies from, and says what helps (coordinator, 2026-12-23). |
| D68 | The confirmation of a mirror is for the folder that was there when the user gave it. The first contact compares: the mirror runs only when it is the same folder, and a file in it syncs now and synced at the yes. It asks one more time for another folder, for a folder that was empty at the yes, and for one in which nothing syncs (only empty folders, or only files that the rules hide). (Narrowed by D99 for the last two: not when the user read that in the question.) When the same folder with such a file comes back after a start without it, the mirror runs with no question. D68 replaces the part of D63 about the question that comes back with the folder, and completes D66 (owner, 2026-12-23). A yes that could look at no folder asks, and so does a look that reached its bound (coordinator, 2026-12-23). |
| D99 | A mirror asks one question, and the question says the truth at that moment (owner, 2026-12-26). The owner set up a `pull-only` profile on an empty folder, confirmed it, and was asked the same thing again. Each surface that asks looks into the folder that the mirror copies from first. When nothing in it syncs, or the look could not read all of it, the question says so. A yes to that question is enough for exactly that: the same folder, still so at the first contact, or with files in it by then. All else asks as D66 and D68 say: another folder at the path, no folder, a folder that nothing tells from another one, a folder that was full at the yes and is empty at the first contact, and a yes of a caller that does not name the text that the user read. The case that the owner accepted with it: a disk is away and leaves an empty folder at its place, the question says that nothing is in the folder and asks for the disk, and the user confirms all the same. Then Vapor does what was confirmed, and empties the other side. On this device the files go to the trash of Vapor, or are gone when the trash is off. In the cloud they go to the trash of the provider; a cloud folder on a disk keeps none with the trash off. |

### The rows of synced files, 2026-12-11

A user who saves a file looks at the activity for its name, and no
entry named it. The timeline had an event for a removal in the cloud
and for a mirror revert, and one for each scan of a folder. Those
events grew with the size of a sync, in the one list that also holds
the conflicts and the failures.

| # | Decision |
|---|---|
| D59 | Each file that synced gets a row. The daemon keeps the last uploads, downloads, and removals in a list of their own, apart from the other events of the timeline, with the same limit (`timelineLimit`). So a large sync never pushes a conflict or a failure out of the timeline. `vapor timeline` shows these rows under a kind of their own. The Activity pane of the Mac app shows both lists as one, by time, and a run of many files as one group that opens (owner, 2026-12-11). |
| D60 | The `cloud-delete` and `mirror` events go, and the scan of one folder gives no event. Each of them grew with the size of a sync, so a large sync could push a conflict out of the list of events. A removal has its row with the cause, and `vapor status` still counts the mirror reverts and the mirror removals (coordinator, 2026-12-11). |

### A file that a rule hides, 2026-12-23

A file syncs, and later an ignore rule hides it on this device. Another
device removes it from the cloud in that time. Then the rule goes. The
scan read the row of before the rule, found the cloud file gone, and
moved the file on this device to the trash. In the other direction the
rule was no deletion already: a file that is removed here under a rule
comes back from the cloud. The owner decided:

> if i ignored that file with an ignore rule, then it just stays locally,
> because it was already locally, and we dont sync it because it is
> ignored no? we treat it as it didnt exist no?

| # | Decision |
|---|---|
| D65 | For the sync, a file that a rule hides is as if it did not exist (owner, 2026-12-23). A removal in the cloud in that time removes nothing here. When the rule goes, the file goes up as a new file, alone or with its folder. The row from before the rule is evidence for no deletion, in neither direction. It still says which side changed a file that both sides have, so one edit is no conflict. The same holds for a file that a disk covered, mounted over a synced folder: both were out of sight, and in doubt a file stays (coordinator, 2026-12-23); replaced on the same day, below). A `pull-only` and a `push-only` mirror keep their rules (coordinator, 2026-12-23). |

A disk is no ignore rule (coordinator, 2026-12-23). This replaces the
part of D65 about a disk. The owner's words are about a file that the user
chose to ignore, and nobody chose that with a disk. A disk hides what
happened on this device, not what the cloud did. So the row of a file
under a disk stays evidence for a removal in the cloud. When the disk
leaves, a removal or a rename that another device made in that time is
made here, and the copies go to the trash. That is what scenario S97
records since the first build of the rule for disks.

What follows from it (coordinator, 2026-12-23):

- A file that another device removed on purpose comes back there when the
  rule goes here.
- A file that got another name in the cloud under the rule is two files
  after it: the new name comes down, and the old one goes up. Vapor does
  not compare them. Where the provider has an id for the object, and the
  rule hid the new name too, it can be one rename.
- A hidden folder that left the cloud goes up again with all its files.

A removal on this device right after the rule, 2026-12-24. A synced
folder got a rule, and the user removed it here to free space. While the
cloud was away or slow, no scan had marked the rows as hidden, so the
removal was made in the cloud too. By D65 the row from before the rule is
no evidence for that.

| # | Decision |
|---|---|
| D72 | When a rule comes into force, the rows of all that it hides get the mark of a hidden file before the profile does anything else. So what leaves this device under a rule stays in the cloud, whatever the scan saw, and comes down when the rule goes, also when the rule goes before any scan. No order in time is compared: a folder that the user removed first and hid then, before the removal reached the cloud, stays in the cloud too, and comes down when the rule goes. In doubt a file stays. A `push-only` mirror still removes a whole folder with what is hidden in it, and an answer of the user still removes the hidden files that its question named (coordinator, 2026-12-24). |

### Round 17, 2026-12-23

A cloud folder on a disk that folds case holds `Photos` or `photos`, not
both. A name of this device can have no place there, and each upload
into it was tried again without end. The owner decided the question for
two local names already (D60 of `2026-11-14-full-review.md`): it reuses
`unsyncable-name`, the file stays on this device, and a rename fixes it.

| # | Decision |
|---|---|
| D64 | That question covers each name that the cloud folder holds under other capitals: two names on this device, and one name here against a folder in the cloud that an ignore rule hides. It names both, and a folder is one question with all that it holds. It has the one answer `skip`, and its label is "Skip This Name; Stop Asking" for each question of the kind, because the name can be of a folder. When one of the two names goes, the question closes and the name syncs, also after `skip`. No upload is tried again meanwhile (coordinator, 2026-12-23). |

### A file with the name of a hidden cloud folder, 2026-12-23

The cloud holds a folder `build/`, and an ignore rule hides it here. The
user makes a file `build` on this device. The upload found a folder in
the cloud and asked for a scan. The scan did not see the hidden folder
and queued the upload again. The two followed each other with no pause,
the file never went up, and nothing told the user. The rules that Vapor
starts with hide `build/`, `dist/`, `out/`, `target/`, and `vendor/`, so
each of these names could cause it.

| # | Decision |
|---|---|
| D67 | A file whose name a hidden cloud folder has is a question, as a file against a folder is (owner, 2026-11-25). It is the `unsyncable-name` question that exists, with its one answer `skip`. The question names the hidden folder as the reason. No answer removes, renames, or shows that folder: the user hid it. The file does not go up until the user renames it, the rule changes, or the folder leaves the cloud, and the question then goes by itself with the next scan (coordinator, 2026-12-23). |

### Capitals in ignore rules

The rule `*.LOG` did not hide `app.log`, and the built-in `build/` did not
hide `Build`. git on a Mac hides both, because `git init` sets
`core.ignorecase` on a disk that ignores capitals. The question to the
owner was whether Vapor does the same, and whether it holds for the
built-in rules too.

| # | Decision |
|---|---|
| D69 | Capitals count in an ignore rule as they do in git: on a volume that ignores them, `*.LOG` hides `app.log`, and the built-in `build/` hides `Build`. On a volume that keeps them apart, they count (owner, 2026-12-23). |

What follows from it (coordinator, 2026-12-23):

- The volume of the local folder decides. A volume that gives no answer
  counts as the default of its OS.
- Vapor folds more than git, which folds A to Z only: a rule takes each
  spelling that the volume takes for one name, with accents and the two
  Unicode forms. So one entry gets one answer under each spelling.
- An ignore rule never hides less than before or than in git. It takes the
  widest folding, so on a volume that folds less it can hide one name too
  many. A rule with a wildcard is asked with the name as it is written too.
- So a rule with some wildcards can hide one spelling of a name and not
  another (`Cafe*/` and `CAFÉ`), and so can a `!` rule (`/*` with
  `!/Strasse/`, and `Straße`). There the spelling of the disk decides.
- A `!` rule shows only what is the same name on each such volume, so
  `!Masse/` does not show `Maße`. On exFAT the two are two folders. In
  doubt a file stays hidden.
- `.GitIgnore` is an ignore file on such a volume, as in git.
- Two readings of git are not taken over: with `ignorecase`, `[A]x` hides
  neither `ax` nor `Ax`, and `[!A]x` hides both.
- A folder that synced before and that a rule hides from now on stays on
  both sides.

### A disk with no safe rename, 2026-12-24

A new name comes with a rename that refuses a taken one. exFAT and FAT32,
the filesystems of most cards and sticks, do not know that call on macOS.
So no new file went up to a cloud folder there, and no removed file left
it. The system says at least that the name is free, and then a plain
rename can follow. Between the two calls another program can make a file
under the name.

| # | Decision |
|---|---|
| D70 | On an exFAT or FAT32 disk of this device, a plain rename follows right after the system said that the name is free. A file that another program makes under the name in that instant is replaced, and no trace of it stays. The owner accepts this limit (owner, 2026-12-24). A folder that holds something is never replaced. Two moves of Vapor through that rename do not meet there, because each one locks the folder first, unless another program replaces the folder between their steps. A network share is not covered, because another device writes there. |
| D74 | On a network share a new file claims its name before it takes it: an exclusive create, a short text that says so, a look, and the rename over it. Two gaps of one round trip to the server stay there, and a file of another device can be lost in each of them with no trace. First, what another device writes under the name between the look and the rename is replaced (owner, 2026-12-24). Second, a changed file replaces what another device saves between the last look at the old file and the rename; Vapor asks the server for that look (owner, 2026-12-24). The document about the settings tells the user both. A claim that nobody ends goes when it is 24 hours old by the time of the server, so a device that restarts each day removes it too (coordinator, 2026-12-24). |

An empty file that claims the name first was looked at and not taken. The
claim and the rename over it are two steps too, and a stop between them
leaves an empty file under a name of the user.

That holds for a disk of this device, where the system knows at each
moment which names are taken. A network share is another case. A Mac
remembers what a folder of a share holds, for up to a minute. So the
answer that a name is free can be a minute old, and a file that another
device saved in that minute was replaced. The call that makes a file only
when the name is free asks the server.

| # | Decision |
|---|---|
| D75 | Not built, replaced by D84. The decision was: in a local folder on a network share, an empty file claims a free name before a file takes it, with the call that asks the server. A review of the build found seven orders of events in which a claim that stays goes up as an edit of the user, and then the version in the cloud is empty. A look that asks the server right before the plain rename leaves the same gap of one round trip and no empty file (coordinator, 2026-12-24). |
| D84 | In a local folder on a network share, Vapor asks the server whether a name is free, and a plain rename follows right after. The question is the one that a removal in the cloud folder needs, for the folder of the name only: a look at a name that nothing has, then an open of the wanted name and a flush. The rename goes into that same open folder. A volume that refuses the question gets a plain look, as before. It was right 48 of 48 times on SMB and on NFS. No empty file ever exists. It holds for a download, a restore, a rename that follows one in the cloud, and an answer to a conflict. The answer takes a name that was free before, and it is undone when the trash refuses a version; Vapor asks the server which file has the name first. What another device saves under the name between the answer and the rename is replaced, one round trip to the server: about 1 ms with no network between, and 42 ms at most in 800 renames (coordinator, 2026-12-24; the gap: owner, 2026-12-24, as in D74). |
| D77 | On a disk whose files keep no change time (HFS+, exFAT, FAT32) nothing shows a write through a mapping that ended. So an old version that a new one from the cloud replaced goes to the trash there at each landing, as on a share where nobody can be asked: by a rename on the same disk, and with the retention window from there. With the trash off, or on a volume that refuses a folder for the trash, the look at the size and the modification time decides. A full read of each replaced file would close that gap, and costs too much. That the old version goes to the trash loses nothing (coordinator, 2026-12-24). The look alone is one of the limits of D78. |

Some small gaps are left around a program that has an old version open, and
one around the `._` files:

- the look alone on HFS+, exFAT, and FAT32, with the trash off or on a
  volume that refuses a folder for it: a write through a mapping that ended
  before the question is lost
- the look alone in a local folder on a network share, with the trash off or
  where the share refuses a folder for it: what a program writes into an old
  version that it still has open is lost
- a second write through one mapping on Linux, when the program ends the
  mapping before the question
- a program that opens a file of a folder in the moment in which that folder
  goes for good
- a program of another user
- a file with a name that starts with `._`, which macOS removes with a
  folder that looks empty, when it comes in that instant

A conflict copy has a name of its own. So a rule that names exactly one file
did not hide its copies, and a copy of a file that the user hid could go to
the cloud.

| # | Decision |
|---|---|
| D76 | A rule that hides a file or a folder hides its conflict copies too, known by the name that Vapor gives a copy, because a copy holds what the original held (owner, 2026-12-24). A copy that is in the cloud when the rule comes stays there and syncs no more, as the file itself. A `!` rule brings no copy of a hidden file back, because `!*.txt` before `secret.txt` names each copy and was not written for one. A question that is open stays open, and its answer changes this device only. |
| D78 | The six small gaps above are accepted limits (owner, 2026-12-24). The way out that was not taken: with the trash off, a conflict copy for each old version, after each change that the cloud sends. |
| D79 | A folder with no marker at the path of a missing root gets a second look 10 seconds later (the cloud folder with the next check after that), before anybody is asked which folder to sync. macOS makes the folder of a mount point a moment before the disk is there. The profile is held for the missing root all that time, and the status says that Vapor looks again. It holds for both roots, whatever is in the folder. An answer to the question about the missing root never waits for that look (coordinator, 2026-12-24). |
| D81 | A file that was left under a temporary name with no room for its own name stays on this device until the user gives it a name. A crash can leave one, and so can a conflict on a file whose name has no room for the one of a copy. A rule can hide the file that it was, nobody can tell, and an upload of a hidden file cannot be undone. `vapor ignored` lists it with a rule that no user rule changes (coordinator, 2026-12-24). |
| D82 | The provider for a cloud folder on a disk gives each folder an id made of its volume and its number, and files none (coordinator, 2026-12-24). It builds on D8. After a whole Mac came back from a backup, a file that was removed on one side just before can come back: a stated limit, because no file is lost (coordinator, 2026-12-24). |
| D86 | On exFAT, FAT32, and a network share nothing tells two cloud folders at one path apart. Another device can remove a cloud folder and make a new one with the same name while Vapor does not run. When the user then puts a copy of the old folder from a backup at its place on this device, the copy counts as the old folder. A file of the copy gets the content of the new cloud file with the same name, and its own content is gone. The other files of the copy go to Vapor's trash on this device. The owner accepts this limit (owner, 2026-12-24). The way out that was not taken: a question each time, also after normal changes. |

### The `._` files of macOS

On a volume that keeps no extended attributes (exFAT, FAT32, NFS), macOS
writes those of a file into a file `._<name>` next to it. Vapor synced
these files like files of the user, and the cloud got one for each such
file of a card. Vapor syncs no extended attributes.

| # | Decision |
|---|---|
| D73 | The `._*` files are ignored by default, and the user can take that rule out as each other default one (owner, 2026-12-24). A folder that the cloud no longer has, and that holds only such files on this device, goes as it does with `.DS_Store`. They count as files of the system only while a rule hides them, because without the rule they can be files of the user. A `._` file that macOS did not write stays, and its folder with it (coordinator, 2026-12-24). |

### A sync folder copied to another kind of disk, 2026-12-24

The user can copy a sync folder, root marker and all, to another disk at the
same path. A disk that takes `A.txt` and `a.txt` for one name holds one file
of the two, with the name of one and the content of the other. Read against
the sync index, the missing name is a removal and the content is an edit, and
the other side loses a file.

| # | Decision |
|---|---|
| D80 | A sync folder or a cloud folder on a disk that takes names in another way starts from an empty index, with no question to the user (coordinator, 2026-12-24). The profile notes whether the disk joins capitals, and the type of its file system. A disk that does not answer changes nothing. |
| D83 | Two network shares of one type can differ in rarer names: the server of one keeps `Straße.txt` and `Strasse.txt` apart, and the server of the other joins them. The note does not see that. When the user copies the sync folder from the first to the second, at the same path, Vapor can send the content of one file over the other one in the cloud, and the other name goes to the trash of the cloud. The owner accepts this limit (owner, 2026-12-24). |
| D85 | The sync index keeps the number of each local file next to its size and time (coordinator, 2026-12-24). npm, `tar`, and other tools give each file one fixed time, so a new version can have the size and the time of the old one. Another number makes Vapor read the file on this device. It asks the cloud only when the content differs. |
| D87 | On a network share, the step from "keeps capitals apart" to "joins them" is another disk (coordinator, 2026-12-24). That is the step that can cost a file of two. The step back is another disk only when the server says it. A Mac says "nothing there" from its memory for a minute and more, of a name that it finds before and after. So "nothing there" from the Mac says nothing against a share that joined capitals one time, and "nothing there" from the server does (coordinator, 2026-12-24). "Joins" has a proof: the share finds the marker under both names. Measured on SMB with 100 files in the cloud folder: a profile took its cloud folder for lost 480 times in five minutes and dropped its index five times. |
| D88 | The sync index keeps the time of the last change of each local file, next to its number (coordinator, 2026-12-24). A program can write into a file and set its old date again, and no program can set this time back. So the file carries the mark itself, wherever its folder is by then, and also when Vapor did not run. Another time makes Vapor read the file on this device, one time. It asks the cloud only when the content differs. The price: a file that the user opened in the Finder, or whose permissions changed, is read one time too. Not taken: to look for the row of a write by the names and the numbers of its folders, because after two renames nothing at the path says any more which file it was. |

The address of the share could be a part of the note. It was looked at and
not taken: a server can change its disk under the same address, so the gap
would get smaller and not close.

### A removal, and a save with no answer, 2026-12-25

The random search and the days of a person found these cases. In each one
Vapor cannot know what the user meant, so it keeps the file.

| # | Decision |
|---|---|
| D89 | A removal in the cloud takes only the exact object that the row of the sync index names (owner, 2026-12-25). The other choice was to remove what is at the path, and that took files that this device had never seen. The price: when another device replaces a file or a folder by a copy, and the user removed, renamed, or moved the old one here just before, the copy comes back under the old name one time. |
| D90 | In `two-way`, when a save to the cloud got no answer and the user saved the file again after it, Vapor keeps the newest text for a day or two, also when another device removes the file or gives its name to another one (owner, 2026-12-25). The other choice was to follow the removal at once, and that could lose the newest text. The price: a file that was really removed in that time can come back one time. The user removes it again, and it stays away. It can also happen when both saves arrived and only the answer to the first one was lost. |
| D91 | When a move in Google Drive got no answer, Vapor keeps what moved, also when the folder that it went into is in the trash by then (owner, 2026-12-25). The other choice was to follow each removal at once, and that could lose a save that another device made a moment before. The price has two parts. A file or a folder can come back although another device removed the folder around it in the same seconds. And an old folder that the user had removed can come back next to the real one, with `~conflict-replaced` in its name. It can hold files that the user had removed from it in the last 30 days, because Google Drive brings them back with the folder. The user removes it again. |
| D94 | Vapor puts a new file of this device into the trash of Google Drive as a double only when the other file with that name and that text was made while the upload ran, or up to 10 minutes before it, had that name from the start, and came there by no move of Vapor (coordinator, 2026-12-26). In a merge of two folders the folder decides, as before. Before, each equal file with an earlier time counted. Two cases look the same to Vapor: another program made a new file and gave it an old time, and somebody gave the name to an old file. In both cases both files stay now, and Vapor asks about the name. The other choice was to keep the old rule for files that another program made, and the file of the user could go with the old one. The price: a question about two equal files. |
| D95 | A file leaves this device on the word of the cloud only when its object is gone, or when the path that the object has now stands for it (coordinator, 2026-12-26). Google Drive lets two folders or two files have one name, and Vapor syncs the one that was made first. The files of the other one stay here. When both hold a file of one name, both texts stay. A name that no path can carry, such as one with a `/`, is the same case: the file is alive and comes down nowhere, so it stays (coordinator, 2026-12-26; it left this device before). The other choice was to join the two folders, as Vapor does for two that devices made at the same moment. But a person made this name, so Vapor asks and joins nothing. The price: until one of the two has another name, a file that the user removes here, or moves to another folder, stays in the cloud, in the folder that does not sync, and it comes down again when that folder gets a name of its own. |
| D96 | An edit of a file whose folder shares its name waits until one of the two folders has another name, and the status says why (coordinator, 2026-12-26). The other choice was to send it up by its path. It would be a new file in the other folder then, next to its own object with the older text. |
| D97 | A save that landed in the backup of another program, and that comes back when the backup goes, is a second version of the file that the user saved: a conflict copy with the usual question (owner, 2026-12-26). Before, it came back under the name of the backup, with no word about it. The other choice was a notice that names the file with the save. The notice needs new words on each surface, and it leaves the save under a name that looks like a file to remove. When a conflict copy of the file, or the file itself, holds exactly that save already, no second copy comes and the backup goes to the trash of this device (coordinator, 2026-12-26). The contents are compared on both sides, and the word of an index row alone is not enough. |
| D98 | When somebody removes the first of two cloud folders of one name while Vapor joins them, each file that the join moved into it comes back into the other one, also a file that moved before the removal (coordinator, 2026-12-26). So does a file of this device that gave way in the join, because the first folder had one with the same text. It holds in every join, also in the one of two cloud roots. Google Drive does not say which of the two came first, so Vapor cannot know whether the person saw that file in the folder. Keeping the text wins. The other choice was to bring back only what moved after the removal, which Vapor can only guess. The price: somebody who wanted the folder gone with everything in it sees it come back one time, and removes it again. It holds only while a join runs. A file that they put into the trash by itself stays there, and a folder that only gets another name in the synced folder keeps what came into it. |

## Design

Each decision is built as one change with its own pull request.

D73 is built with the default rules in `core/shared/src/constants.rs`.
Built 2026-12-24.

D77 is built in `core/daemon/src/files_aside.rs`. Built 2026-12-24.

D84 is built in `core/platform/src/fs_ops.rs`
(`noclobber_rename_on_this_device`). Built 2026-12-24.

D76 is built in `core/daemon/src/path_filter.rs`
(`with_the_names_of_originals`), and D79 in `core/daemon/src/runtime.rs`
(`waits_for_the_disk_at`). Built 2026-12-24.
D81 is built in `core/daemon/src/path_filter.rs` (`waits_for_a_name`).
Built 2026-12-24.

D7 is built with two crates. The crate that `cargo-fuzz` builds on the
nightly (`tools/fuzz/libfuzzer`) is outside the workspace. It builds
with a copy of the workspace's lock, so it fuzzes the versions that
ship. The four targets are plain functions in a workspace crate
on stable (`tools/fuzz`, `vapor-fuzz`), so Tier 1 replays their corpus
and `./scripts/fuzz.sh --stable` runs them on any host. The date of the
nightly and the version of `cargo-fuzz` are pinned in
`scripts/fuzz.sh`, and only the `fuzz` job of `perf.yml` installs them.
Built 2026-12-05. The first runs found faults in the ignore rules, the
IPC session, and the loader of `vapor.json`; each is fixed with a
test in the same change.

D24 is built as the coordinator approved it on 2026-12-07. Built
2026-12-07.

- Both providers keep such files (coordinator, 2026-12-07). On Google
  Drive they are the files that a listing leaves out. In a cloud
  folder on a disk they are the names that cannot be a sync path: not
  valid UTF-8, or with a backslash in it.
- The question has the kind `cloud-only-files` and the options
  `remove` and `keep`. One question opens for each folder, and it
  names its folder and the files (coordinator, 2026-12-07).
- A removal on the word of the user names what it removes. An object
  that is a folder is named as a folder, in the text, in the options,
  and in the evidence of `--json` (`"kind": "directory"`), and no
  folder is removed under the word "file". The question gives the
  number of items in such a folder only when the listing gives it at
  no extra call (coordinator, 2026-12-07). Neither provider's listing
  gives it, so the question gives no number.
- `remove` sends to the trash of the cloud the files that the question
  named, at the place that it named, and no other object (coordinator,
  2026-12-07). The folder then goes on both sides, when neither side
  holds anything more. A file with another name or another
  modification time since the question stays, and a new question names
  it. A file that moved away stays where it is now. When its new place
  is under another folder that this device removed, it is a
  cloud-only file of that folder and gets the question of that folder.
- A `remove` answer waits as a deletion waits (coordinator,
  2026-12-07). Every answer about a path already waits while a root is
  held. This one also waits in a pause, while the cloud root is not
  ready or in question, and under `Suspended`, and then goes.
- A second removal of the folder while its question is open joins that
  question. A removal after an answer asks again (coordinator,
  2026-12-07). Changed by the notes of the second review, below.
- `keep` leaves the folder and its files in the cloud. The folder
  stays on this device, empty.
- A `push-only` mirror asks nothing: the folder leaves the cloud with
  all that it holds (coordinator, 2026-12-07). In a cloud folder on a
  disk, a file whose name cannot be a sync path goes to the trash of
  that cloud folder under its own name, as the other files do, and
  waits there until the retention ends. `vapor trash` does not list it.
- Every call to the provider for the question runs on a worker thread.
  The app shows the question as it shows the other kinds, so the app
  has no change.

The review of the build gave these notes (coordinator, 2026-12-07):

- An object that is a folder goes with all that it holds, to a trash,
  on the answer of the user. Only the folder itself is compared: a
  change deep inside it does not change its time. The question and its
  option say "with all that it holds". With the trash of a cloud
  folder on a disk turned off, the object is removed for good, as a
  compared file is.
- The question names ten objects, counts the rest, and says that the
  evidence in `vapor decisions list --json` names each one.
- The evidence and the match hold the size of a file where the backend
  gives one. A shortcut and a folder have none.
- An open question, and an answer that was not applied yet, are
  withdrawn when the profile leaves `two-way`, to `pull-only` or to
  `push-only`.
- The deletion writes the question before its intent completes.
- A second removal adds only the objects that the open question did
  not name. The question keeps the version that it named of the
  others, so `remove` never takes a version that the user did not see.
  Changed by the notes of the second review, below.
- Each provider keeps a follow-up record of each removal until its
  comparison ends, so a lost answer leaves no changed object in a
  trash. An object that a listing shows by then is left to sync. An
  object that the backend refuses stays, and the summary of the answer
  names it. In a cloud folder on a disk, an object that holds a
  mounted disk is named and never taken, and a mirror waits for the
  disk to leave.
- On Google Drive, a compared deletion whose answer was lost ends at a
  poll, and a poll cannot ask the user. A warning says so, the folder
  and its files stay in the cloud, and the next removal asks
  (BACKLOG E-155 in `docs/tasks/core.md`).

The second review of the build gave these notes (coordinator,
2026-12-07):

- An answer covers only what the user saw. A second removal that
  finds an object that the open question does not name withdraws that
  question and opens a new one that names every object. An answer to
  the old question fails, says that the question changed, and removes
  nothing. A second removal that finds nothing new opens no second
  question. This replaces the two notes above about a second removal.
- The worker of a `remove` answer checks a stop flag before each
  object, and never between the request for an object and its record.
  A withdrawal for a change of mode or for another cloud folder sets
  the flag, and so does a stop of the daemon. A stop and the end of a
  profile wait for the object in work, within the wait of the compared
  deletions.
- On Google Drive, a lost removal whose object is another version puts
  it back as a compared deletion does: into the folder of its path,
  made again under the cloud root when its folder is in the trash or
  out of the root, and under the name of a `~conflict-replaced-<ms>`
  copy when another object has the name.
- The listing that finds such objects on Google Drive asks for the
  size, so the first removal compares the size that the question named.

The review of those notes gave these (coordinator, 2026-12-07):

- A hold of the cloud root, missing or in question, sets the stop flag
  too. The answer stays resolved and waits behind the hold. The answer
  about the root then withdraws it or lets it run again.
- On Google Drive, an object of a lost removal that another act moved
  out of the folder of the question comes out of the trash where it is
  now, with no move. Vapor's own request can have put it there, and it
  is not the version that the question named, so keeping it wins.
- The walk to the folder of the path of a put-back takes only folders.
  A file that has the name of a folder on the way is passed over, and
  the folder is made next to it. The walk of an upload does not
  change.
- A profile that the engine suspended after a failure does not wait
  for its worker, and a record that the worker reports after the
  suspension is not stored. Its compared deletions have the same gap.
  The fix touches the end, the stop, and the new start of a suspended
  profile, so it was TODO E-161 in `docs/tasks/core.md`. D36 closes
  it (2026-12-07). The build found two more gaps of the same kind and
  closes them too. A tick whose commit failed lost the records that
  it took from the provider, and that failure is one of the causes of
  a suspension: a tick now keeps them until a commit holds them. The
  retry of a suspended profile dropped the old runtime on the tick
  thread, and that drop waited for a deletion that still ran, so every
  profile stopped: the retry now waits for the end of the workers.
  The review found that every other job of the worker pool, such as a
  probe or a step of a transfer, held that drop in the same way, so
  the thread now waits for those jobs too (coordinator, 2026-12-07).
- A file that took the name of the folder here (a swap) stays, and no
  folder is made at its path. The question has a second text that
  says so. One question at a time: while the question is open, or
  its answer is not applied, the walk asks no `type-mismatch`
  question at that path. After `remove`, the cloud folder goes
  through the compared removal of a folder, and the file goes up in
  its place; a folder that holds anything then stays, and the walk
  asks. After `keep`, a walk of the path at once asks the
  `type-mismatch` question. The part "the walk asks no
  `type-mismatch` question" is replaced by the note of 2026-12-24,
  below.
- The grace before a second `type-mismatch` question clamps its time
  to the epoch: on Unix a time before the epoch is valid, and the
  state database refuses it.
- The review of the swap gave five more rules (coordinator,
  2026-12-07). After `remove`, the one-question rule holds until the
  deletion of the folder that the answer queued has ended; `keep`
  still asks at once. A link or a special file at the path gets a
  third text: it stays, the folder stays in the cloud while the name
  is taken here, and `remove` moves only the named files. The text of
  a swap says "your file" for the file on this device. The texts and
  the summaries of this kind agree with the count: one item, it
  stays; many, they stay. The test of a file on the way runs on every
  OS, and only its part with a link is for Unix.
- There is still one question at a time for a file here that has the
  name of the folder, or of a folder above it. When the cloud folder
  holds a file that this device never compared, the `type-mismatch`
  question takes the place of the open question about the files that do
  not sync (coordinator, 2026-12-24). The cloud folder stays for that
  file whatever the user says about the others. With `keep-both` and
  `prefer-cloud` the others need no question. With `prefer-local` the
  removal comes to them and asks before it removes them. This replaces
  the part about the walk in the note on a swap, above.
- A removal asks the cloud one time about each folder with such files,
  and leaves alone what the cloud kept since the removal was queued. A
  removal that Vapor queues again, for an answer or for a scan, takes
  only the folders in question, the folders above them, and what this
  device synced (coordinator, 2026-12-24).

D23 is built as the coordinator approved it on 2026-12-05. An install
or a bootstrap with no `VAPOR_SECRETS_COMMAND` keeps the command of the
installed job, so the app at its start never moves the daemon to
another store; an empty value takes it out; another value replaces it;
the install writes the program by its full path. `vapor service
status` names the store of the installed daemon (`secretStore`), and
the `secret-store` row of `vapor doctor` warns when the shell and the
service of the same runtime directory use different stores. Both show
the program by its file name only. The `ServiceInstaller` trait reads
the environment of an installed job back from its file
(`installed_environment`).

D22 is built as the coordinator approved it on 2026-12-05.

- One function serves every door: `vapor config set autoLaunch`,
  `vapor service install` and `uninstall`, and `vapor init`. It writes
  the key last. A step that fails leaves the key as it was and puts
  back what that call registered or removed.
- `vapor service bootstrap` removes nothing (coordinator, 2026-12-05).
  A key that is off at the start of the app leaves the jobs as they
  are. `vapor service status` (`autoLaunchAgrees`) and the
  `auto-launch` row of `vapor doctor` show a key and a service that
  disagree, as a hand edit leaves them.
- Every install of an account uses the same labels, so two guards come
  before any write. The native installer needs `HOME` to be the home
  of the account. A job whose definition names another runtime
  directory, or that has no definition on disk, refuses every write. A
  definition with no `VAPOR_DIR` serves the default directory: every
  released definition carries the variable, and only builds that were
  never released wrote none.
- With `false`, the door of the key writes the key over the job of
  another install or a service manager out of reach, and says that the
  job stays. `true`, and the `service` commands, refuse.
- A refused toggle in the app shows the key, not the value that was
  asked for (coordinator, 2026-12-05). At its start with the key off,
  the app removes its own login item, which only the app can do
  (coordinator, 2026-12-05). After `false` from a terminal the app
  opens one more time at the next login.
- A debug build never falls back to `~/.vapor`, and
  `.cargo/config.toml` sets the two variables for a cargo run in the
  checkout (coordinator, 2026-12-05). No release binary holds the path
  of the checkout.

- D1: the answer to the root question clears the index rows and the
  queued intents of the profile in one write, before the scan that
  the answer starts. Where no question opens, because the folder at
  the new path carries the mark of the profile, the same write
  happens when the profile takes that folder.
  The build of D1 found that a row of the index that an answer kept
  read as a deletion at a later scan, while the transfers of the
  merge still waited: files went to the trash on the device after a
  cloud `recreate`, and in the cloud after a local `reattach`. So
  every answer to a root question, for either root, drops the sync
  index in the write that records the new identity, and so does the
  first contact with a new cloud folder. Only a local folder at
  another path drops the queue too, as D1 says.
- D2: the command that moves the first profile removes the two keys
  in the same write that makes the list.
- D3: the key is a constant with its Swift mirror, classified as live
  reload, read by the idle source of each platform.
- D4: the purge by need runs on a worker, never on the tick thread,
  and removes whole days, oldest first.
  Built 2026-12-06 for the trash of this device. Choices of the
  build, not rulings of the owner: a day is the UTC day of each
  discard. The download takes from the trash of every profile on its
  volume, and only when the sum of the days makes it fit with the
  reserve of the device; it stops at the first day that does. With the
  trash off, the entries that it kept before still give room. One
  download at a time takes from the trash. An INFO line and a
  `trash-room` timeline entry name the days and the bytes. When the
  download still does not fit and the volume got back less than half
  of the room that the take was for, as under a local snapshot that
  keeps the blocks, the trash of that volume gives no room for 24
  hours. A take and a purge pass over an entry that a discard still
  fills. A count of the trash holds for 5 minutes while downloads
  wait. On a volume, the take and the purge first acted only in the
  folders of the profile ids that `vapor.json` names; D25 to D28
  replace that.
  Built 2026-12-07 for the folder of each install (D25 to D28). Choices
  of the build: an install with no `deviceId` keeps no location on
  another volume, and a discard there is a copy to the trash of the
  runtime directory. `vapor trash` reads the device id from
  `vapor.json`. A copy to the trash of another volume takes a link as a
  link, removes only what it read, and says what stays. The work then
  waits with no attempt spent.
  Built 2026-12-06 for the trash of a cloud folder on a disk. Choices
  of the build, not rulings of the owner: "fits" is the payload alone,
  the bar that the upload has to pass. The upload reads the room before
  it writes and takes from the trash of its own cloud folder only. A
  day that holds the file of a deletion whose comparison did not end
  stays and counts for nothing; no take removes part of a day. A take
  and a compared deletion share one lock, so a take never removes a
  file whose place is not in its record yet. [The day in use and the
  shared lock are replaced by D39.] When the other days do not
  make the file fit, nothing goes, and the upload fails as a full cloud
  before it writes. A file whose size cannot be read gets no check. The
  same 24-hour pause holds. The purge of that trash runs with the purge
  of the local trash: through the provider for a profile with a
  runtime, and from the records in its state database for a disk
  profile with no runtime, only in the cloud root that the profile
  adopted. [The purge reads no record since D39.] After the review of the pull request: the uploads of a
  profile hold claims on their room, as the downloads do; an upload
  makes the checks that read no content before it takes, and compares
  the hash of a target after it, since a differing hash still sends
  this version as a conflict copy; the purge removes one day for each
  hold of the lock, and the purge and a take act only while the marker
  of the folder holds the identity that the provider took, never in a
  root taken with no identity. A marker with an empty id is no marker.
  The three commands for the trash of a cloud folder come in a third
  pull request.
  Built 2026-12-07 for the three commands. Choices of the build, not
  rulings of the owner: each entry of `vapor trash list` has its place
  (`location`: `device` or `cloud`), and `--location` narrows each
  command to one place. A cloud entry is a file; its id is its path in
  the trash, and its time is the start of its UTC day. For a profile
  that the daemon runs, a restore and an empty go through the daemon
  (one IPC method, inside version 5) under the lock of the provider.
  With no daemon, or for a profile that no runtime holds, the CLI acts
  with the records that the profile stored. A daemon that does not know
  the method is an error that says to restart it, and a daemon that
  does not answer is an error, never the direct path. [These four
  sentences are replaced by D45.] `empty` asks once
  for each place, this device first; `--yes` takes every place. An id
  that more than one profile holds needs `--profile`. A day of the
  trash of a cloud folder that holds a disk mounted in it stays: it
  gives no room, the purge passes over it, and no walk of the trash
  enters the disk. The commands act only in a root adopted with an
  identity, as the purge and a take do.
- D5: the provider reads where the file is at the time of the copy.
- D6: the contract body is built as a test program that the Tier VM
  harness runs inside a guest.
- D7: the fuzz crate stays outside the workspace build of the other
  tiers.
- D8: a pair needs the inode and the content to agree, so a reused
  inode number pairs nothing.
  Built 2026-12-06 as the coordinator approved it. The changes feed
  keeps one digest for each folder that a listing or the feed read:
  the path, the device and the inode of the folder, and its first 16
  entries by name, the number that the engine reads on the local side.
  A file counts with its size and modification time, a folder with
  its inode, and a file that an OS writes by itself does not count. A
  folder that appears while the removal of a folder still waits in
  the feed, and that has the digest of that folder at its path, is
  one move. A folder with no entry pairs on its inode alone. The map
  holds two 64-bit numbers for each folder, 22 bytes measured on
  100 000 folders. Windows reads no inode yet (`core.md` PL-14), and a
  rename made while the daemon is stopped stays file by file (P-56).
  The coordinator set the bounds at the review of the first build: one
  poll reads 32 folders and 4 096 names at most for the digests, and
  the feed keeps 200 000 digests at most. After a move the feed reads
  the folders of the moved tree under their new paths.
  At the review of the second build the coordinator chose a chain in
  place of a drop of every digest when a moved tree is larger than the
  bound. Each digest also keeps the inode of the folder that held it,
  and a removed folder pairs only when each folder above it, up to the
  cloud root, still has a digest with that inode. A folder that moved,
  left, or was replaced breaks the chain of every digest under it, so
  a digest that is true of its folder and no longer of its path pairs
  nothing. A folder that a poll cannot read keeps its place in the
  chain. A look at a folder that appeared reads 65 536 names at most,
  apart from the names of the poll. The map holds 33 bytes for each
  folder, measured on 100 000 folders. The review of the chain found
  that another folder at the path of a digest (under another spelling,
  or with entries that cannot be read) must take the place of that
  digest, and that the moves of one poll go in an order in which a
  folder leaves a path before another takes it; folders that took each
  other's places go file by file. It also found that a folder that
  comes back to its path joins the digests that stayed under it to the
  chain again. The coordinator chose a placement number for that: a
  folder that takes a path gets a new number, and a digest keeps the
  number of the folder that held it in place of its inode. The map
  holds 43 bytes for each folder, measured on 100 000 folders.
- D17: one table by side and mode gives the options of a `root-missing`
  question. The cloud row of `pull-only` has none, and a `recreate`
  that still reaches the daemon is refused and opens the question
  again.
- D19: the local row of `push-only` in the same table has no option,
  for a profile that runs and for one that a start parks.
- The answers of D1 and D11 in a one-way mode. The build of D17 and
  D19 found that a `reattach` in a one-way mode let the mirror run over
  the new folder with no question. An empty source emptied the other
  side into a trash, and a target with files of its own lost them, and
  its other version of a synced file was overwritten. The merge with
  no deletion that an answer asks for is a rule of `two-way`, and a
  mirror ignores it. The confirmation of a one-way mode is for that
  profile, that mode, and that pair of roots (owner, 2026-11-14,
  `AGENTS.md` §4), and a folder with another identity is another root.
  So every answer that adopts a folder ends the confirmation in the
  write that records the new identity, with the question about the
  pair before and an answer to it that is not applied yet, and the
  profile holds behind a new one-way question until the user confirms
  again. A cloud folder of another provider at the same path ends it
  too, since the confirmation names the paths and not the provider.
  This applies the rule of 2026-11-14; it is no new decision.
- A removal acts on a look of that moment. Four gaps had one cause: a
  removal that acted on an answer of an earlier moment. The build
  applies two rules of 2026-11-14 (`AGENTS.md` §1 and §4): a missing
  root is never mirrored as deletions, and Vapor never deletes a cloud
  object that it did not compare. It is no new decision.
  A cloud root that was removed with all its files changed this
  device before the root counted as missing. The task for it proposed
  a check of the identity of the cloud root before a cloud deletion
  is applied. That check was in the code already, and it passed in
  the run that failed: the files of a root go first and its marker
  last, so the root was still the adopted one when the first deletion
  was applied. The build waits for a quiet cloud before it applies a
  cloud deletion (`docs/architecture/data-flow.md` §Remote to local).
  Its two numbers are design values of the build, not decisions of
  the owner. The quiet is 3 seconds: three reads of a watched feed,
  which is read each second. Then every feed gets one read more that
  starts after the quiet, and the removal waits for its answer
  (coordinator, 2026-12-07). The bound is 60 seconds, so a cloud that
  never stops removing slows a deletion and does not stop it. It
  counts from the moment this run of the daemon took the removal from
  the feed, or read the feed again after a pause, and not from the
  time of the change in the cloud. The daemon keeps that moment in
  memory, so a restart starts the count again (coordinator,
  2026-12-07). Two cases stay outside the rule, and
  in both the files go to the trash of the device: a remover that
  pauses for more than 3 seconds between two files of a root, and the
  removal of a root that takes more than 60 seconds.
  A deletion in the cloud removed whatever the path held when the
  request landed. The request now carries the object that the probe
  read, and each provider removes that object and no other
  (`docs/architecture/provider-onboarding.md`, `delete()`).
  A local folder was removed on an answer of the cloud that was older
  than an upload into the folder. The removal now compares the time
  of the question with the sync index and asks again.
  The rows of the sync index under a folder that left both sides
  stayed until the next scan, and a file that came back in the folder
  went to the trash. The planner now removes them with the row of the
  folder.

The speed of small files through Google Drive (`core.md` P-9) is
built in two changes. The first counts the requests of each profile,
by kind and by answer, in `vapor status --json`. Three runs of 400
small files measured it before any fix: about 7 requests for each
file on the device that sends, 6 of them lists, and no rate-limit
answer. The second change sends fewer lists and paces the lanes of
small work by the rate-limit answers of the account. The coordinator
approved the pacing on 2026-12-07 with these rules, and the owner can
change any of them:

- The engine reads a capability of the provider and the count of the
  rate-limit answers of the account through the `Provider` trait. It
  names no provider (coordinator, 2026-12-07).
- A `403` with a rate-limit or quota reason of the user and a `429`
  both count as rate-limit answers, as the retry policy already
  classifies them (coordinator, 2026-12-07).
- The count is of the account and not of the profile: two profiles
  on one Drive account read one count. The key is the account id of
  the sign-in, read with one request at a check of the cloud root on
  a worker. It stays in memory, never in a log, a status, diagnostics,
  the timeline, or a report. When the read fails, the profile counts
  its own answers and reads the id again at the next check of the
  root, with no timer of its own (coordinator, 2026-12-07).
- A lane starts at the slots of the throttle state and is never
  narrower. A change to a lower throttle state cuts it to the cap of
  that state at once. A rate-limit answer halves it, at most one time
  a second, and the daemon logs each halving at INFO (coordinator,
  2026-12-07). Replaced for the halving by D17 of
  `2026-12-29-the-first-sync-ends-soon.md`: one time for each moment.
- The cap is the lane of a provider that shares a commit, six times
  the slots. It is a bound of the engine, and the documents say so and
  name the limit that Google documents with its source. The width
  follows the answers and never a figure, because the limit is shared
  with the other devices of the user (coordinator, 2026-12-07).
- The retry policy and its backoff do not change, also for an answer
  of a daily limit (coordinator, 2026-12-07).

D39 to D41 and D45 are built as the coordinator approved them on
2026-12-07. Built 2026-12-07. Choices of the build, not rulings of the
owner:

- A provider names its entries with a token that is random for each
  run, and the daemon keeps the tokens of the providers that live. A
  sweep takes no entry of a live provider: a runtime of the profile
  that still ends can still run its deletion. Such an entry goes back
  at a later start.
- The sweep runs once in the life of a provider, in the changes poll,
  after the records of that poll. A folder whose name is a folder at
  the path goes into it, by the same rule for what it holds. The
  sweep removes the op-ids of what it put back, so the object syncs as
  a file that is new in the cloud.
- The empty folders of an entry go up to the cloud folder, so a
  deletion with the trash off leaves no folder. A take that finds its
  folder gone makes it again.
- A path in the comparing area is longer than one in a day of the
  trash, by about 36 bytes and the length of the profile id. A path
  that is too long for the OS keeps the deletion waiting, and
  `vapor status` shows it as blocked with that reason (coordinator,
  2026-12-10: no other handling; the documents give the limit).
- A take and the purge of a day hold one lock. A restore and an empty
  of the CLI hold none: a take that counted a day before a restore
  moved a file out of it gives less room than it counted, and the
  upload waits as it does on a full volume.

D31 and D47 are built as the coordinator approved them on 2026-12-07.
Built 2026-12-07.

- The walk that makes the cloud root leaves one follow-up record for
  the folders that it made, and each of them carries a token. Its
  check runs at the first poll after the walk, and when the feed shows
  a folder at the place of one of them, for 10 minutes (`TWIN_GRACE`).
  The record lives 20 minutes (`ROOT_RECORD_LIFE`, two times
  `TWIN_GRACE`). These are design values of the build.
- The folder made first is one that Vapor made, at most `TWIN_GRACE`
  before the own one. Any other folder at the path asks, as it did
  before D31 (coordinator, 2026-12-10). Each folder of the path below
  it follows the same rule: one that has no twin stops the merge.
- The check only starts the merge, and the merge acts from the next
  poll or call on, when the engine has stored its record. A merge has
  64 requests in a poll or a call, next to the 8 of the other checks:
  a path of four new folders takes more than those 8 for one pass.
  Both came out of the review of the build (2026-12-11).
- A merge whose time is over gets one last step, which takes a folder
  back out of the trash when files in it moved nowhere. When Drive
  does not answer that step, the record stays and the step runs again:
  an outage never leaves such a folder in the trash (coordinator,
  2026-12-10).
- In the common case the read after the creates shows the folder made
  first, the profile adopts it, and the provider puts its own empty
  folders in the trash with no part of the engine. In the rare case
  the profile adopted its own folder. The provider then reports a
  change of the cloud root, and the probe asks
  `Provider::root_merge`, whose default answers that no merge runs.
- The provider moves files out of the adopted root only while the
  engine holds the profile for the merge and no work of the profile
  runs. Work that runs 120 seconds after the hold began
  (`ROOT_MERGE_DRAIN_SECONDS`) is stopped, and its rows go back to the
  queue. That bound is a design value of the build too. A worker that
  is at a request ends it before the provider moves a file.
- `pull-only` makes the cloud root at a first contact as the other
  modes do, so it can be the later device too. It keeps its
  confirmation across the switch for the same reason as `push-only`.
- Two facts of Google Drive came out of the build. A walk names the top
  of My Drive by the alias `root`, while the `parents` of an answer
  hold its real id, so the record keeps the id that a listing gave.
  Drive can read a folder inside a folder in the trash as not in the
  trash, so the read of the end of a merge goes up to the first folder
  in the trash.

D59 and D60 are built as the coordinator approved them on 2026-12-11,
but for one part of D59: the Activity pane shows a row for each file,
and not yet a run of many files as one group. Built 2026-12-11.

- Each profile has a list of its own, so a busy profile takes no row of
  a quiet one. A disabled profile keeps its list, and a profile that
  leaves the configuration takes its list with it (coordinator,
  2026-12-11).
- A row takes no look at the disk and no request: the transfer, the
  move, or the removal that landed writes it from what it read already.
- An answer of the daemon has room for 2 MiB of events and 1.5 MiB of
  files. The newest rows that fit go in, and `truncated` and
  `olderFiles` say what stayed out, so each `timelineLimit` that Vapor
  accepts gives an answer. These are design values of the build.
- At the default limit, with two profiles of 1000 files each and 1000
  events, one answer took 0.7 MiB and about 13 ms of CPU in the CLI and
  the daemon together (measured 2026-12-11).
- A failure names the first path of its tick. It named none before.
- A folder that the user removed here has no row of its own. Each of
  its files has one (coordinator, 2026-12-11).

D61 and D62 are built as the coordinator approved them on 2026-12-11.
Built 2026-12-13.

- A look into an account is one request of a person, a few calls that
  end, so no throttle state holds it. It runs in a process of its
  own, never on the tick thread of a daemon. A look ends after 60
  seconds, a page has 1 000 folders, and a level 5 000. These are
  design values of the build.
- The folder on this device has the same list in a terminal: hidden
  folders and links are left out, and a typed path reaches them. The
  app uses the folder panel of macOS, and `profiles check` for the
  rest.
- A `vapor` with no `vapord` next to it looks in its own process. A
  `vapord` that is only on the `PATH` is never asked, because it can be
  of another build.

D66 is built 2026-12-23.

- The worker that adopts the folder looks into it, and the write that
  records the adoption ends the confirmation. When that write does not
  land, the folder is not adopted either, and the next look finds it
  empty again. So no earlier event has to be remembered.
- A folder that cannot be listed counts as empty on the device: the user
  gets one question more. In the cloud the probe is tried again.
- What the system puts there includes the folders that it keeps at the top
  of a volume (`.fseventsd`, `System Volume Information`, `lost+found`): a
  new, empty disk has them.
- Every change of the mode ends a confirmation, also from one mirror to
  the other one: the other mirror can adopt the empty folder without a
  look, because it does not copy from it.
- The record of a missing source (`one_way.source_missing`) stays. A
  folder with other files that comes later is not empty, and D63 asks for
  it. (Replaced by D68.)
- (Replaced by D68.) Two cases stay as they are. Another profile can already have begun to
  fill the folder, and a folder with other files can take the place of
  the right one while the daemon is stopped. Neither is empty.

D68 is built 2026-12-23.

- One look serves both moments: the yes and the first contact. It gives
  what tells the folder, and whether a file in it syncs.
- One comparison in the write that adopts the folder takes the place of
  every record of what happened before. The record of a missing source
  (`one_way.source_missing`) and the checks that read it are gone.
- A command looks at the folder itself when the user says yes. For a
  folder in an account it runs `vapord cloud`, because the daemon binary
  alone can read the stored sign-in, and it waits 10 seconds at most
  (coordinator, 2026-12-23). With no answer the first contact asks, and
  the question says that Vapor cannot tell if it is the same folder.
- The rule holds after the first contact too (coordinator, 2026-12-23): a
  yes is compared with the folder that the profile adopted, and it is
  refused when another folder, or none, is at the path. A yes for an
  empty folder counts only when the question said that it is empty. The
  table is in `docs/architecture/sync-modes.md`.

D99 is built 2026-12-26.

- A yes keeps what the user read about the folder next to what tells it, in the one state
  entry that the first contact compares. `is_what_the_user_read_about` in `one_way.rs` is
  the one place that accepts it.
- The daemon does not look when it opens the question itself: the first contact comes a
  moment later and says it. A yes to the plain question looks, and asks with the reason at
  once when nothing in the folder syncs.
- The first contact leaves an open question that says already what it found. Before, it
  withdrew each one and asked again, so a user who was reading it answered one that was
  gone.
- A number stands for one text, because a number alone can be an answer too. A question
  whose text changes is withdrawn, and the new one has another number. The reason goes
  when the profile leaves the mirror.
- The question is short. What a trash keeps is in `docs/architecture/sync-modes.md`.

D63 is built 2026-12-23.

- One table (`offers_recreate`) says by side and mode whether Vapor
  makes a folder. The start, the first look, the tries after a refusal,
  the probe of the cloud root, and the answer `recreate` read it.
- (Replaced by D68.) The state database keeps the mirror whose first contact found no
  folder (`one_way.source_missing`), by the mode and the two paths. So
  a restart, and a yes that another surface records while the folder is
  missing, end the confirmation too.
- A `pull-only` profile makes no cloud root any more, which replaces a
  sentence above. It can still have adopted the later one of two
  folders, when Google Drive did not show the first one yet.
- Two profiles on one local folder: the runtime of the other profile
  knows the mirror too, from the profiles of the moment. A folder that
  leaves after the start is made by nobody.
- A folder that the system does not show keeps the confirmation. It is
  no proof that the folder is missing.
- The first look at a local root resolves the configured path, as each
  later look does. A link that got another target between the start and
  that look left the profile on the old folder until a restart.
- `vapor profiles set` refuses a missing folder only when it changes
  that folder or the mode. A disk that is away blocks no other setting.
  `vapor profiles check` judges a profile that exists the same way, so
  the Settings of the app refuse such a change too, and so does a
  change of the provider.
- Two profiles can share a cloud folder too (D66 covers it). There the check would need
  the folders of the other profiles in each of three ways, and two
  paths that are equal as text can be two accounts. It is left as an
  idea in the backlog of `docs/tasks/core.md`.

D70 is built 2026-12-24.

D74 is built 2026-12-24. The looks at a share, which tell this device what
another one changes there, are built the same day: one pace of 35 seconds
for SMB and NFS (coordinator, 2026-12-24).

D80 is built 2026-12-24, with a change for each of the two folders.

D85 is built 2026-12-24.

- A volume that keeps no such number (FAT32, exFAT, a network share,
  Windows) gives the index none, and the check there is the one of size
  and time as before.
- The first number of a row compares nothing. A restore of a disk gives
  each file another number, so another mark of the sync folder takes all
  numbers off the index before the scan.
- The limit: a program that writes into the same file and then sets the
  old time back changes neither the time nor the number. Vapor does not
  see that edit until the next change of the file. The change time of the
  file would show it, but a backup, a Finder tag, and a change of the
  mode set it too, and each of them would cost a read of every file.

D87 is built 2026-12-24.

- A Mac answers a `stat` from its memory after a listing of a folder with 60
  files or more. Measured on SMB: a `stat` missed the name in capitals in 47
  of 76 looks, and an open in none. So the check of the root opens the name.
- When the note says "joins" and the open finds nothing, a worker asks the
  server. When nothing has the name there either, the share is another one,
  and the note changes. That ends the state in which the worker asks. Without the question, a copy to a share
  that keeps capitals apart and back could put the content of one file over
  another one.

D89, D90, and D91 are built 2026-12-25.

D95 and D96 are built 2026-12-26 (`docs/architecture/data-flow.md` §Two objects of one
name in the cloud).

D97 is built 2026-12-26.

D98 is built 2026-12-26 (`docs/architecture/data-flow.md` §Two objects of one
name in the cloud, "Two folders").

D64 is built as the coordinator approved it on 2026-12-23. Built
2026-12-23.

- The provider names the first name on the way that is taken, so every
  file of a folder names the folder.
- A walk decides whether the user is asked, not the refusal: another
  device that gave the folder other capitals a moment ago causes the
  same refusal, and that is a rename.
- An upload waits, with no try spent, only while this device is about to
  take the other name away. It looks again after 2 seconds, then after
  twice as long each time, up to 5 minutes. These are design values of
  the build.

D69 is built 2026-12-23.

- The rules know each spelling themselves. The check that looks at how the
  disk spells a path stays only for rules that tell two spellings apart. The
  built-in rules do not.
- A removal of the old capitals of a name that waited in the queue when a
  rule came ends, because the entry is still here.

## Verification

Each change proves its part: Tier 1, a Tier E2E scenario that fails on
the base commit, a Tier VM scenario for D6, and a run with the Google
Drive test account where the provider changes.

## Open points

None.
