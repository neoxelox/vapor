# Vapor core task list

Plan reference: `docs/plans/core.md`
Related task lists: `docs/tasks/macos.md`, `docs/tasks/cli.md`

Status legend:

- `[ ]` pending
- `[~]` in progress
- `[x]` complete

This file holds open work only. A task that is done leaves the file:
`CHANGELOG.md` and the git history record what landed, and
`docs/specs/` records the decisions behind it. Task ids are stable and
are never reused.

## Sync engine

- [ ] E-7 Ask when a case-sensitive local root holds `a.txt` and
      `A.txt` and the cloud folder folds case. Today the second upload
      waits for the name to go and is tried again without end; it needs a
      decision, like the name collision in the other direction. It takes
      a local volume that keeps the two spellings apart and a cloud
      folder that folds them: the filesystem provider on such a volume.
      A local root on the default macOS volume cannot hold the two
      names, and Google Drive keeps them apart.
      The owner put this off (2026-11-22), because no shipping setup
      reaches it; when it is built, the question is the one a name that
      cannot be synced gets today.
- [ ] E-9 Follow a sync root whose own spelling changes while the
      daemon runs (`vapor` renamed to `Vapor` on a volume that folds
      case). Names below the root compare right; not checked is whether
      the watcher still delivers events under the path the daemon holds.
      The filesystem provider refuses every path under a cloud root that
      was respelled, until a restart.
### Left open by the rename in one step (2026-11-25)

A file or a folder that gets another name or place in the cloud is one
rename on the device now, where the provider has an id for it
(`docs/specs/2026-11-25-cloud-folder-rename.md`). What that change
found and did not build:

- [ ] E-48 Pair a name that both sides changed when this device also
      moved the entry into another folder. The engine looks for the
      entry that this device renamed in the folder of the old path
      only. An entry that this device moved elsewhere, while the cloud
      gave it another name, is not paired: the device works file by
      file, and the folder can end under both names, each with every
      file, as before the change. A look by content at the upload gate
      (the hash of a file under the new path is the hash of an index
      row whose path is gone) finds the pair in any folder. The same
      end when a scan has no feed entry for the move and compares the
      folder of the old path before the folder that holds the entry in
      the cloud: the old name is on neither side there, so its index
      rows are forgotten before the id could pair the two names.
- [ ] E-50 A leftover folder stays when its volume takes a copy for
      the trash. A folder that the cloud no longer has, and that holds
      only files an OS wrote by itself (`.DS_Store` and the like), is
      removed with them. On a volume that refuses a trash folder the
      discard of such a file needs a copy, which only a worker makes.
      The file then stays, and the folder with it. Read from the code;
      no run showed it.
- [ ] E-52 The daemon remembers a rename that it made for 30 seconds
      (the life of a self-write record). A watcher that reports the
      rename later than that is not recognised: each file under the
      new name then gets one remote lookup and one hash, and nothing
      is transferred. A burst that the watcher folds into a scan can
      take longer than 30 seconds to arrive. Inside the 30 seconds the
      record hides too much: a file that the user removes under the
      old path in the moment of the rename, and a folder that the user
      moves in at that moment, read as the echo of the rename and wait
      for the next scan. In `pull-only` a file that the user changed
      around the rename gets no restore until that scan.
- [ ] E-53 Measure what the Google Drive provider does at a start
      with the ids of a large index. Before the first tick the runtime
      reads the id of every synced file and folder and hands the list
      to the provider, on the thread that starts the profile. The
      engine's part is measured (2026-11-26, a release build on the
      contributor Mac, with a soak on the host): 105 000 ids, of
      100 000 files and 5 000 folders, are read and handed over in
      45 ms to 50 ms. The provider then builds its maps from the list
      under its lock; that part was not measured.

### Left open by the folder rename as one move (2026-11-29)

A folder that this device renames or moves is one move of the cloud
folder now (`docs/architecture/data-flow.md` §A name or a place that
this device changed). What that change found and did not build:

- [ ] E-63 Pair a folder that moved into another folder before a new
      file of it is sent. A folder that got a new name next to its old
      one is paired by the deletion of the old name, before anything
      under the new name is looked at. A folder that moved into
      another folder is paired by the first synced file of it that
      reaches the upload gate. A file that is new, or that changed,
      has no index row to pair the folder with. When such a file is
      sent first, it makes the folder in the cloud, the move of the
      folder is refused, and the files go one by one, each as a move.
      Nothing is lost. An upload into a folder that is new to the
      index could wait while the deletion of a folder is queued whose
      index rows describe that folder.
- [ ] E-64 A folder goes file by file when one of the first sixteen
      files of its index rows changed or left before the rename. The
      evidence that a folder under a new name is the folder of the
      index is the one of the rename in the cloud: the first sixteen
      rows, each at the same place with the same size and time. A
      folder of sixteen files or fewer with one edited file is so
      never one move. An evidence that takes most of the rows, and
      not each one, changes what counts as the same folder, so it
      needs a decision of the owner first.
- [ ] E-65 After a kill between the move in the cloud and its record,
      each file of the folder is compared by its hash. The restart
      finds no folder under the old name, gives the move up, and a
      scan compares each file under the new name: one hash on this
      device for each file, and no transfer. Where the provider has
      ids, the id of the folder under the new name says that it is
      the folder of the index, and the rows could follow at once;
      they do so already when the feed of the provider reports the
      move before the scan compares the folder.
- [ ] E-66 A deletion waits 9 seconds for the other half of a rename,
      and no longer. Where the files of a renamed folder still go one
      by one (E-63, E-64, a move that the cloud refused), the
      deletion of each old name waits three times 3 seconds while an
      upload of the same size is queued. When no file of the new name
      reached the upload gate by then (the first files are large, the
      device is throttled), the cloud files are removed and sent
      again. The trash of the cloud keeps them. A deletion could wait
      for as long as an upload that could be its new name is in work.
      Read from the code; a Tier 1 run with a clock that jumps showed
      it for a folder of 20 files.
- [ ] E-67 The deletion of a folder whose cloud folder is gone already
      leaves the index rows under it. The planner forgets the row of
      the path of the deletion, and a folder has its rows under the
      path. They stay until a scan removes the rows of names that
      neither side holds. In that time a file that comes back under
      such a path with the content of its row reads as a file that
      the cloud deleted, and goes to the trash of this device. Read
      from the code; no run showed it.
- [ ] E-68 A pair of folders whose move was given up is not tried
      again until the daemon starts again. A move is given up when
      the cloud refuses it, when an upload is on its way to the new
      name, and when the folder is no longer what the index describes
      at the moment the move is sent. The pair is kept in memory, so
      that a refusal costs one request and not one for each file; the
      memory holds 1 024 pairs and starts again when it is full. A
      second rename of the same folder to the same name in one run of
      the daemon goes file by file.
- [ ] E-87 The removal of a local folder that the cloud deleted acts on
      an answer of the cloud that can be out of date. The planner asks
      the cloud whether the folder is gone, and a later tick removes
      the local folder on that answer: each file in it that is exactly
      what its index row holds goes to the trash. Content that reaches
      the folder in the cloud between the answer and the removal (an
      upload of this device that completes, a file that is moved in)
      has an index row by then, so it goes to the trash too, while the
      cloud holds it. The next scan fetches it again. The move of a
      whole folder waits for such a removal since 2026-11-29; an
      upload and the move of a single file do not. A second look at
      the cloud right before the removal would close it. Found by the
      review of the folder move, 2026-11-29. Read from the code; no
      run showed it.
- [ ] E-88 On a volume that folds case, a rename that both sides made
      can pair a copy of the folder. The look for the entry that this
      device renamed takes a folder as gone when it is stored under
      another spelling. When this device changed the capitals of a
      folder, edited a file in it, and holds a copy of the folder next
      to it with the times of the files kept, and the cloud gives the
      folder another name before a sync, the copy is the one entry
      that holds what the index rows describe. The cloud folder then
      goes to the name of the copy, and the real folder is sent as a
      new one. No file is lost. Found by the review of the folder
      move, 2026-11-29, in the pairing of a rename in the cloud. Read
      from the code; no run showed it.

### Found by the heavy-user session in a Mac guest (2026-11-22)

The release installer of `0.2.0-alpha.3` (`d18a288`), installed in a
Tier VM guest and used through `vapor` between two folders (the
filesystem provider, two-way): about 200 edge cases in both
directions, conflict and race cases, lifecycle faults, a coding
workload with a real git repository, real `npm ci` and
`rm -rf node_modules` cycles, and a workload that moves folders. What
passed is in the description of the pull request that added these
tasks. Each task below was seen in the installed product, and E-37 in
a CI run of that pull request. A second run on 2026-11-23 used the
build of `80c842a`, after the engine change of that day; where a task
says nothing else, the second run showed the same. E-24, E-29, and
E-37 were not run again. `docs/tasks/README.md` has the order by what
a task costs a user.

- [ ] E-31 Small files move at about 530 a second to a cloud folder on
      this device, and the tick thread is the limit. Measured on
      2026-11-24 with a release build in `Idle` on 12 cores: 6 000
      files of 100 bytes reach the cloud folder in 11 s, the first
      after 2.5 s (310 a second and 19.3 s before, on the same host).
      Three changes gave that: small transfers run 30 at a time next
      to the 6 transfer slots and share each flush of the drive
      (`F_FULLFSYNC`), every write of a tick is one write to the log of
      the state database, and a status snapshot is built four times a
      second under load and not at each tick. With every stage at 32
      at a time the same burst ran at 610 a second, so the stages
      before the upload (the probe of the planner and the hash, 6 at a
      time each) hold a little, and the rest is the tick thread: one
      commit and one harvest for each wake-up, and the checks of a
      name's spelling on the volume (`stored_spelling`). Left to try:
      fewer wake-ups under load, so a tick harvests more than a few
      outcomes, and the planner and hash stages wider for small files.
      The removal of a folder of 6 000 files is one deletion in the
      cloud and takes 3 s.
- [ ] E-44 The first look for another spelling of a folder still
      reads every index row under the folder when all of them are
      spelled as the folder is (`sync_index_row_spelled_otherwise`): 8
      ms for a folder of 100 000 files, in a release build, on the
      tick thread. The answer is now remembered until the index gets a
      new path, so a folder removal that is planned again while it
      waits costs no second read. A seek that needs no read at all is
      still to find: no index answers "in this range of folded keys
      and outside that range of paths". A table of the folder
      spellings the index holds would, at the cost of a write for each
      new folder. Found by the review of the pull request, 2026-11-23.
- [ ] E-57 A folder on another volume is named in the daemon log only.
      `vapor status` and `vapor ignored` do not list it, so a user who
      asks why a folder does not sync has to read the log. The walk
      already hands the folders to the runtime
      (`take_other_volume_dirs`); a field of the profile status next to
      `ignoredPaths`, and a line in `vapor ignored`, would show them.
      It changes the IPC payload, so the app follows in the same
      change.
- [ ] E-62 Two Google Drive profiles on one local folder with nested
      cloud folders run for a moment before the later one is held.
      The pair is known only when each provider found the ids of the
      folders on the way to its root, so a profile is composed, can
      transfer in the ticks before that, and is then held. Each change
      of `vapor.json` composes a held profile again, with the same
      moment. To close it: keep the ids that a profile found in its
      state database, and judge the pair from them before the profile
      is composed. Open point 9 of the spec
      `docs/specs/2026-11-26-core-runtime-round-three.md`.
- [ ] E-73 A scan of everything fails each second without end when
      the listing of one cloud folder keeps failing. Seen in a run on
      2026-11-29, with the `filesystem` provider and a cloud subfolder
      with mode 000: the listing of that folder fails (`Transient`,
      "Permission denied"), the walk ends with that error, and the
      runtime queues the whole scan again after one second
      (`BLOCKED_INTENT_REQUEUE_DELAY_MILLIS`), with one `WARNING` for
      each try: 12 tries in 12 seconds, for as long as the folder
      cannot be read. No other folder of the profile is compared in
      that time, so a change that only a scan finds waits. The same
      holds for every listing error of every provider that is not
      "no such folder", "the cloud root is away", or "sign in": a rate
      limit of Google Drive too. The retry is in `runtime.rs` (the
      branch for a walk that failed). To close it: a delay that grows
      with each failure, and a walk that sets one folder aside when
      its listing fails for good and goes on with the others, as it
      does for a folder of this device that it cannot read
      (`unreadable_dirs`).
- [ ] E-74 Nothing asks for a scan when a disk that was mounted inside
      a sync folder leaves. The files that the disk hid are in sight
      again, and no event says so: on this device the watcher reports
      one event for the mount point, which is still a folder, and the
      feed of a cloud folder on a disk drops the same event. So the
      files under that folder sync again at the next scan of
      everything (at a start, one time a day, or `vapor reconcile`).
      A change made on this device while a disk covered the cloud copy
      ended with no action, and goes to the cloud only then. For a
      disk on this device, the index rows of the files that it hid
      keep the mark of a row that is no evidence for a deletion until
      that scan, so a file that the user removes after the disk left
      comes back. To close it: an event for a path that was a mount
      point at the last look, and is none now, asks for the walk of
      the folder above it, on both sides. The mount and the unmount
      both give such an event on macOS (seen in the runs of
      2026-11-29); what inotify gives on Linux is not checked. Found
      with the cloud side of the volume boundary, 2026-11-29.
- [ ] E-75 On Linux the look for a disk inside a folder that a
      `pull-only` mirror removes still walks the folders under it on
      the tick thread. A btrfs subvolume that is not mounted on its
      own has a device of its own and is in no list of mounts
      (`/proc/self/mountinfo`), so the list alone would let the mirror
      move the folder to the trash with what the subvolume holds. The
      mount table of Linux says that it does not cover every volume
      (`MountTable::covers_every_volume`), and the volume boundary
      then compares the device of each subfolder, as before
      2026-11-29. macOS reads no folder. The same subvolume inside a
      cloud folder on a disk is left out of the listings by its
      device, but the provider does not name it for the planner
      (`leaves_out`, `leaves_out_under` read the mounts): an intent
      for a path in it is refused for good and not ended with no
      action, a mirror does not wait for it, and the removal of a
      cloud folder that holds one is queued again at each scan (the
      provider answers each one, so nothing loops). The look at each
      folder also passes over a subfolder that it cannot read. To
      close them: a way
      to find a subvolume with no walk (`STATX_MNT_ID` does not find
      one either, PL-11), or the look on a worker. Not checked on a
      real btrfs volume.
- [ ] E-76 A disk that is mounted inside a folder between the look
      for a disk and the removal of the folder by a `pull-only`
      mirror goes to the trash with the folder. The look and the
      rename into the trash are one step of the planner, microseconds
      apart. When the trash is on another volume, the copy runs on a
      worker later and looks at the mounts no second time. The purge
      of the trash then removes the files of the disk. Older than the
      mount list: the walk that it replaced had the same gap. Found
      by the review of the pull request, 2026-11-29.
- [ ] E-69 An answer about the cloud root calls the provider on the
      tick thread. `reattach` and `recreate` for the cloud side run
      `ensure_cloud_root` and `adopt_root` in the tick that applies the
      answer, which on Google Drive is one request for each folder of
      the path. A provider that answers late holds that tick. The
      first contact with a new cloud folder path already makes and
      adopts the folder on the worker that checks the root. The answer
      can take the same way: record that the user answered, and let
      the next check of the root do the provider calls. Older than
      2026-11-29; read from the code.
- [ ] E-70 A cloud folder path that is another spelling of the adopted
      one reads as another place. The engine compares the path as
      text, because only the provider knows what a path means. On a
      volume that folds case, `/Volumes/Disk/cloud` and
      `/volumes/disk/cloud` are one folder of the `filesystem`
      provider, and so are a link and the folder that it names. When
      that folder is missing (a disk that is not plugged in) and the
      user gives the profile the other spelling, the profile takes it
      for a path that the user set and makes the folder. Nothing is
      deleted, and the files of the device are copied there. A
      provider call that says whether two paths name one folder would
      close it. Read from the code; no run showed it.
- [ ] E-71 A local root that is a link, and that gets another target
      while the daemon runs, keeps syncing the folder of the start.
      The runtime resolves the link one time, when the profile is
      composed, and checks that folder from then on. The new target is
      taken at the next start or the next change of the profile, where
      it asks as a folder that the profile did not adopt. Read from
      the code; no run showed it.
- [ ] E-72 The failures that `vapor status` lists keep the paths of a
      local folder that the profile left. A change of the local folder
      drops the sync index and the queue. The rows of intents that
      failed for good stay for 30 days, as the record of what
      happened, and they name files that are no longer part of the
      profile.
- [ ] E-80 In `pull-only`, the `root-missing` question for the cloud
      root offers `recreate` with words that are not true for that
      mode: "re-create it empty and let this device fill it: nothing
      is deleted on either side". A `pull-only` profile sends nothing.
      After `recreate`, and after the confirmation of the mode for
      the new pair of folders, the mirror moves every file of the
      device folder to the trash, because the empty cloud folder is
      the source of truth. A user meets the question when the cloud
      folder of a `pull-only` profile goes missing, and since
      2026-11-29 when such a profile gets a cloud folder path that
      names no folder. It takes two answers, and the trash keeps the
      files for the retention time. Two ways to fix it: offer no
      `recreate` in `pull-only`, or keep it with a true text that
      warns of an action that removes the files of the device.
      Decided: owner, 2026-11-29: no `recreate` in `pull-only`. The
      question offers to wait, and the user can change the path or
      the mode (`docs/specs/2026-11-29-core-cli-round-four.md`). Not
      built yet. Older than 2026-11-29; seen with the test account.
- [ ] E-98 Two fixes of the review of the change of a profile's
      folders (2026-11-29) have no test of their own. One: an answer
      about a sync root lifts the hold only after its last step that
      can fail. A test needs a fault in the state database in the
      middle of an answer, after the one write of the answer landed.
      Two: an answer drops a scan that is in progress, and a check of
      the cloud root that is on its way. A test needs a scan that
      spans ticks and a check that runs on a worker, and the tick
      harness of the tests runs both inside one tick.
- [ ] E-99 Two gaps in the check of the cloud root, older than
      2026-11-29. One: a cloud root that holds as replaced is not
      checked again. The periodic check leaves the cloud alone while
      the hold is on that side, and the retry of an unavailable root
      does not run, because the root counts as there. So the original
      folder that comes back does not lift the hold, as it does for a
      root that is missing: only an answer does. Two: a check reads
      the identity of the root and then ensures the root, so that the
      provider holds it. A root that is deleted between the two calls
      is made again, empty, and counts as the adopted root until the
      next check finds no identity in it. Found by the review of the
      pull request; read from the code.
- [ ] E-111 A cloud root that is removed with everything in it can
      change this device before the root counts as missing. The
      removal reaches the changes feed of the `filesystem` provider
      one file at a time. The deletion of a file can arrive in a poll
      before the deletion of the root's own mark. The daemon then
      applies that deletion on this device, and the file goes to the
      trash. It sees the root as missing only at a later poll. A
      missing root is never mirrored as deletions (`AGENTS.md` §1).
      The trash keeps the file, so nothing is lost, but the device is
      changed. Seen on 2026-11-30 in CI, on Linux, in scenario S45
      (`cloud-root-deleted-recreate`), "this device is untouched":
      https://github.com/neoxelox/vapor/actions/runs/46383184980/job/141726944251.
      The daemon log of the scenario says, at 1796027934157, "Moved a
      file Vapor removed on this device to the trash ...
      reason=cloud-delete" for `kept.txt`, and at 1796027936413 "Cloud
      root became unavailable". `main` passed S45 in its last five
      runs, so the race does not show each time. A large folder makes
      the window longer on every OS: the removal of a large tree
      takes seconds, and the feed is polled each second. A proposal,
      not a decision: before the daemon applies a deletion that came
      from the cloud, it checks that the cloud root still carries its
      identity, and it holds the profile when it does not.

### Found while the pace of the daemon was measured in a Mac guest (2026-11-29)

- [ ] E-92 The status shows a throttle state with the reason of
      another state. The daemon holds a state for 5 seconds before it
      leaves it, and for that time it reports the held state with the
      reason of the state that it wants next
      (`ThrottleController::evaluate` in `core/daemon/src/throttle.rs`,
      which says that the pairing is intended for an operator). `vapor
      status` and the app show the two as they come: the Dashboard of
      a Tier VM run read "Throttled" with "idle, plugged in, and cool"
      under it. A user reads a contradiction. Decide what a held state
      gives as its reason.
- [ ] E-93 An upload that waited for room in the cloud folder stayed
      queued after a smaller file took its place. Seen one time, in a
      manual Tier VM guest with the `filesystem` provider, and not
      verified. The steps: the volume of the cloud folder had 3.7 GB
      free; a sparse 6.4 GB file was made in the local folder; the
      daemon hashed it, and `vapor status` said `error (uploads wait:
      the cloud folder's volume is full)` with one queued; the file
      was removed and a sparse 1 GB file with the same name was made;
      for the next 190 seconds the queue stayed at one and the daemon
      used no CPU. `resourceLimits.cpuPercent` was 50 and
      `resourceLimits.bandwidthPercent` was 1 at that time, and no
      `vapor reconcile` was tried. Find out whether the wait ends by
      itself and when, and whether a new version of the file should
      end it at once.

### Found with a slow writer into a cloud folder (2026-11-30)

- [ ] E-108 `vapor status` says nothing about a file that waits for
      its writer, on either side. A file that a program writes in a
      cloud folder on a disk waits in the changes feed of the
      `filesystem` provider until its size and its time stay the same;
      a file on this device whose writes never pause waits in the
      debounce. Neither has a queue row, so a file that changes more
      often than its transfer takes never lands, and the status gives
      no reason. What exists: the log gets one INFO line when a file
      of the cloud folder has waited 60 seconds for its writer, and one
      when the feed reports it; a download that a scan asked for and
      that the provider refused shows in `vapor diagnostics` with its
      reason. The device side has no line. The status line needs a
      Provider method that counts the paths that wait (memory only, on
      the tick thread), the count of the debounce, both in the status
      of the runtime, an IPC field, and its `--json` shape test.

### Left open by one writer with no conflict copy (2026-11-29)

The engine records each upload of a path before it goes out, and a
save that follows an upload with no recorded outcome goes over it
(`docs/architecture/data-flow.md` §Conflict handling). A `push-only`
mirror sends only what the cloud does not hold. What that change found
and did not build:

- [ ] E-95 Count a mirror revert when the mirror changes the cloud. A
      scan in `push-only` counts a revert for each upload that it
      queues, and `vapor status` reports the count. The upload now
      sends nothing for a file whose bytes the cloud holds, so a first
      sync onto a folder with the same files counts each file as a
      revert. The executor knows when an upload replaced other bytes;
      the count could come from there. The e2e scenario S130 asserts
      it and fails: `KNOWN-GAP S130: the mirror sent nothing, and
      status counts 3 reverts`. Found while the mirror comparison was
      built, 2026-11-29.
- [ ] E-119 Delete in the cloud only the object that the probe saw. A
      deletion reads the cloud object, decides on what it read, and
      the delete job runs later. A writer that replaces the object in
      that time loses its version to the deletion, and only the trash
      of the provider keeps it. This holds for every deletion of the
      engine. To close it: the request that removes an object answers
      with the object as it went, and an object that is not what the
      probe showed comes back, as the check after a Google Drive
      create does for a twin (`take_out` and `put_back` in
      `core/providers/src/gdrive/twins.rs`). On a cloud folder on a
      disk, the same check runs after the move into the trash. Found
      by the review of the pull request, 2026-12-05.

## Providers

- [ ] P-26 An upload that is in flight when a disk is mounted over
      its folder in a cloud folder on a disk leaves its staged file
      behind. The upload fails as transient before its last step, and
      writes nothing under the mount (2026-11-29). The staged file is
      under the mount point, out of sight, and nothing removes it when
      the disk leaves: no listing shows it, and only the removal of
      its folder takes it away. Read from the code by the review of
      the pull request, 2026-11-29; no run showed it.
- [ ] P-27 Two small gaps of the `filesystem` provider next to a disk
      in the cloud folder, found by the review of the pull request,
      2026-11-29. Read from the code; no run showed either.
      (1) When the list of the mounts of the host cannot be read, the
      provider says that every folder holds a disk
      (`leaves_out_under`). That keeps a mirror from a removal, as
      meant. In `two-way` it also turns a file that this device put
      in the place of a synced folder into a question to the user,
      for one failed read. The answer has no way to say "not known".
      (2) An upload makes the folders on the way to its target before
      its temp file. A disk that is mounted in that instant gets
      those empty folders. The look at the scope that follows removes
      the temp file and not the folders.
- [ ] P-3 Check the HTTP transport on a network that inspects TLS, and
      follow a proxy that an auto-configuration script names. The
      transport now trusts the system's root certificates next to the
      shipped ones, and reads the proxy from `HTTPS_PROXY`,
      `ALL_PROXY`, and `NO_PROXY`, or from the network settings of
      macOS. A stand-in for a proxy proves in Tier 1 that a request
      asks it for a tunnel. Nobody ran it on a network that inspects
      TLS or behind a real proxy, and no test may use the network. A
      proxy that needs a sign-in other than a user and a password in
      its address, and a script that names the proxy (PAC), are not
      followed.
- [ ] P-14 A young folder that is moved into the synced folder of
      Google Drive can still wait for the next scan of everything.
      Drive has one entry for a folder that moved and none for what it
      holds. The provider takes a folder that it never saw and that
      was made in the last two minutes for a new one, whose files come
      with entries of their own, unless the feed showed that folder
      or a file in it outside the synced folder a moment before. Two
      cases are left: a folder that was made and filled while no
      daemon polled, and a young folder that holds only folders at its
      top. An older folder gets its walk. Checked with the test
      account on 2026-11-24: a folder that left and came back, and a
      young folder that got a file outside and was moved back, each
      held all its files on both devices within seconds.
- [ ] P-15 Where a device still works a cloud rename file by file, it
      can put the files in the trash and download them again. A folder
      or a file that gets another name in Google Drive is one rename
      on the device since 2026-11-25, with no transfer. The
      file-by-file path stays for a rename that is not paired: work is
      queued under the old path, the new name is taken on the device,
      or the index has no id for the entry. There the removal of the
      old path waits for the download of the new one only when that
      download is queued before the removal is first planned, and only
      for 9 seconds. Both devices end right, and the trash keeps the
      files. Seen with the test account on 2026-11-24, before the
      rename in one step. A second way into the same result: an upload
      of the old path that is planned between the rename in the cloud
      and the report of the feed (a watcher event that the daemon
      still held back, a scan). It finds the old name gone and the
      local file as it was last synced, so it removes the local file,
      and the rename is then a download. Seen on 2026-11-26 in the
      end-to-end scenario of a cloud rename, on the `filesystem`
      provider, about one run in six until the scenario waited longer.
      Seen with the test account on 2026-11-29, in one of four tries:
      a folder got another name in the cloud one second before the
      second device started, the scan of that start had a removal in
      work under the old path, and the rename was refused ("work is
      queued under the old path"). 20 files were renamed one by one,
      and 9 went through the trash and were fetched again.
- [ ] P-16 A folder signal costs a walk of everything under the folder
      that holds the path. A folder that gets another name in Google
      Drive is one rename since 2026-11-25 and costs no walk. The
      signal (`FolderMoved`) stays for a folder that left the synced
      folder, for one that moved in from outside, for one whose new
      name another folder has, and for a rename that the device could
      not make in one step. Its walk enters every folder under the one
      that holds the path: one request for each folder of the tree. A
      move between two folders asks for two walks, also when one of
      them holds the other. A walk that pairs one level of names, and
      then enters only the folder that moved, would cost a few
      requests. Found by the review of the change, 2026-11-24.
- [ ] P-20 Pair a renamed folder on the `filesystem` provider. It has
      no id for a folder or a file, so a folder that gets another name
      in such a cloud folder is one folder that is gone and one that
      is new. The device moves the files one by one, with no transfer,
      and removes the old folder when nothing of the user is left in
      it. A name that both sides changed ends as two folders there,
      each with every file. An id that the volume keeps for a file and
      a folder (the inode on a local volume) would let the provider
      report one move, where the volume keeps it across a remount.
- [ ] P-21 Give a folder that this device makes in the cloud its id in
      the index at once. The index gets the id of a file when its
      transfer ends, and the id of a folder when a scan compares the
      folder on both sides: at the next start at the latest. Until
      then the provider holds the id in memory only. A stop of the
      daemon in that time loses it, and a rename of that folder made
      while the daemon is stopped is applied file by file, by the ids
      of its files, with no transfer.
- [ ] P-25 Two devices that make the same new cloud root folder in
      Google Drive at the same moment make it twice. A first contact
      looks for the folder and then creates it, and Drive lets two
      folders in one place have one name. That holds for two fresh
      profiles on one path, for a cloud folder path that the user sets
      and that names no folder, and for two devices that answer
      `recreate` in the same moment. Since 2026-11-29 a folder that an
      upload makes on its way leaves a record, and the device whose
      folder Drive made later merges it into the first one
      (`data-flow.md` §The check after a Google Drive create). The
      cloud root is made with no such record. What happens now: each
      device adopts its own folder, the path names the one that Drive
      made first on every device, and the device of the later one
      holds with a `root-replaced` question. Nothing is mirrored and
      nothing is lost. To close it: give the create of the root a
      record, and let the device of the later folder take the first
      one as its root when its own folder is empty. Read from the
      code; no run showed it.
- [ ] P-42 A daemon that is killed in the tick of a Google Drive create
      stores no record of it, so the check after the create never
      runs. When another device made the same name first, the later
      object stays next to that one, and the listing asks the user
      about the name after 10 minutes. The engine has no call that
      hands the provider a create with no recorded outcome:
      `note_unrecorded_write` needs an index row, and a new file has
      none. Proof: `a_create_whose_record_a_kill_lost_leaves_its_pair`
      in `core/providers/src/gdrive/tests/twins.rs` holds the outcome
      of today. With the assertion that the next run reads the name,
      it fails: "no request read the folder of n.txt, where this
      device made the later object", and the only request is the
      changes feed. To close it: the engine is to write a record
      before each upload and to take over the cloud object from it
      after a kill. At that moment it can tell the provider that the
      object is its own and was never checked. Found while the check
      was built, 2026-11-29.
- [ ] P-17 The check of the cloud root costs Google Drive requests all
      day. Each profile checks its two roots every 15 seconds
      (`ROOT_CHECK_INTERVAL_SECONDS`), and on Google Drive one check
      is two requests for each folder of the cloud root's path: 11 520
      requests a day for `/Vapor`, on a device where nothing changes.
      The changes feed already reports a root folder that moved, got
      another name, or went to the trash. A check that follows the
      feed, with the timer as a fallback at a longer interval, costs
      nothing while nothing changes. Seen with the test account,
      2026-11-24.
- [ ] P-23 The trash of a cloud folder on a disk holds its room until
      the retention ends. A deletion there moves the file into
      `.vapor/cloud-trash` of the cloud folder since 2026-11-29, so it
      frees no room on that volume for `trash.retentionDays` (7 by
      default). On a small volume an upload then waits for room that
      the user thinks was freed. The trash of a device has the same
      limit. A trash that gives its oldest days up when an upload
      finds the volume full would close it. `vapor trash` does not
      list or restore what is in the trash of the cloud folder; the
      user moves a file out by hand.
- [ ] P-24 The purge of the trash of a cloud folder on a disk runs
      only as a part of the changes poll of the `filesystem` provider.
      A profile that does not poll (paused, held behind a question,
      disabled) keeps the days that are past the retention until it
      polls again, and the purge shares the worker of the poll, so a
      trash with many files makes one poll late. The local trash is
      purged by the daemon for the profiles that do not run; the cloud
      trash has no such caller. Found by the review of the pull
      request, 2026-11-29.
- [ ] P-34 The service that `vapor service install` registers does
      not carry `VAPOR_SECRETS_COMMAND`. Its definition holds
      `VAPOR_DIR`, `VAPOR_ENV`, and `VAPOR_THROTTLE_INPUTS`
      (`service_environment` in `core/cli/src/commands/service.rs`).
      So a daemon that launchd or systemd starts keeps the store of
      the OS, while `vapor auth login` in a shell with the variable
      writes to the program: the profile asks for a sign-in that the
      daemon never finds. Decide with the owner: the install carries
      the variable (its value, arguments included, then stands in the
      plist or the unit), or the store becomes a key of `vapor.json`.
      Until then the environment of the service manager has to hold
      it (`launchctl setenv`, a systemd environment file). Linux had
      this gap before; macOS has it since the variable works there.
      Found on 2026-11-29.
- [ ] P-35 On macOS, `vapor auth login` waits for ever when the home
      directory of the process has no keychain. The write goes to
      `vapord secret set`, which may ask the user, and macOS answers a
      write with no default keychain with a dialog, not with an error.
      A real user has a login keychain, so this needs a home directory
      that is not the real one: a test, a tool, a service account. The
      fix is a keychain store that never shows a dialog: a write that
      would need one fails with a reason, as a read of the daemon does.
      Build it and test it in a Mac guest only, never on a host: the
      failure it removes is a dialog on the screen. Found on
      2026-11-29, when a test with a home directory of its own reached
      that write.
- [ ] P-36 A program that `VAPOR_SECRETS_COMMAND` names is waited for
      with no time limit. One that never answers (a GPG wrapper that
      waits for a passphrase, a vault client on a dead socket) holds
      the worker that asked and, through the lock of the token, every
      other worker of that profile. An answer to a question about the
      cloud root runs its provider calls on the tick thread, so there
      it holds the whole daemon. The fix is a time limit after which
      the program is stopped and the store counts as one that cannot
      be asked. The limit is a decision for the owner: a program may
      wait for a person on purpose. Found on 2026-11-30 by the review
      of the secret command on macOS.
- [ ] P-12 Finish the Drive check for a replaced version. The check
      outlives the daemon: the provider gives the engine a record of
      each check, the engine stores it with the outcome of the
      transfer, and the next start hands it back (`data-flow.md`
      §Conflict handling; the follow-up rows of the contract in
      `provider-onboarding.md`). A stop that left no record is covered
      too. Drive committed the write and the daemon stopped before the
      record was saved: a kill before the answer came, a kill after it
      and before the tick that follows it ended, a tick whose writes
      the database did not take, or a clean stop while the commit was
      on its way. At the next start the engine knows that write by its
      tag: the cloud object carries an op-id of this device and this
      profile that the index row does not hold. The engine tells the
      provider (`note_unrecorded_write`), whatever the local file
      holds, and the provider owes the check from there. Closed on
      2026-11-29: a list with no version of the upload, a base that is
      listed after the upload, a check that runs late, the place of a
      late copy, the time of a slow commit (the upload reports its
      check before the commit), the order of the checks of one file
      across a stop, and a tag that came from a move. The limits of
      the Drive API and what a database that is set aside drops are in
      `data-flow.md` (§The check after a Google Drive overwrite) and
      `provider-onboarding.md` (§What the Drive version list says).
      What is still open:
      - The object was written again before this device started. When
        another device that runs Vapor wrote it, its tag replaced the
        tag of this device: nothing marks the lost write, and no check
        is made. When a program that keeps the tag wrote it (the Drive
        website), the check takes the newer content for the write of
        this device, and finds a replaced version only in the 50
        seconds before that content. In both cases a version that the
        lost write replaced unseen is only in the version history of
        the file in Google Drive. The record of the upload, with the
        hash that it sent, could tell the content of that program from
        the write of this device and give the check the version to
        look for.
      - The copy of a replaced version moves its bytes inside the
        changes poll, one step for each poll, outside the transfer
        caps and the bandwidth ceiling. With the record stored, the
        copy can run as a transfer.
      - The copy is made by the device whose upload holds the name,
        so the other device's edit is only in the version history
        until that device polls: a device that goes to sleep right
        after its upload keeps the copy waiting.
      - A profile that is composed again in a running daemon (a
        change of its settings, a retry after a failure) gets a new
        provider, and that provider takes the stored records. A poll
        of the old provider can still be at work for a moment. If
        both copy the same version in that moment, Drive holds two
        files of one name: one syncs, and the other is reported as a
        duplicate. Reasoned from the code; no run showed it.
      - A slow commit that left no record. The daemon stores the
        record that an upload reports before its commit at the end of
        the tick. A tick whose writes the database did not take, or a
        tick that ends later than the commit lands in a daemon that
        is then killed, leaves none, and 10 seconds stand for the
        commit. The same 10 seconds count when the answer of the last
        look carried no time and the clock of this device is ahead of
        the clock of Drive. A version that a slower commit replaced
        unseen is then only in the version history of the file in
        Google Drive. Reasoned from the code; no run showed it.
      - A file that moves between two tries of one copy. The daemon
        made the copy next to the file and stopped before it stored
        the end of the record, or the answer of the request that made
        the copy did not come, and the file got another folder or
        another name before the next try. The check then looks for
        the copy where the file is now, finds none, and makes a
        second one there. No data is lost. Found while the place of a
        late copy was built, 2026-11-29.
      - The check knows a version by its content, and the same
        content can be in the list two times. When the user goes back
        to the content of an upload later, the check takes the last
        version with that content for the upload, and a write of the
        moment of the first one is not found. When another program
        puts the content of the base back in the moment of the
        upload, the check sees no other version, and the version of
        this device is not kept. A late check that finds the content
        of a write of the moment under the name, written again later,
        takes it for that write. To close it: read `headRevisionId`
        with the answer of the commit and with the file, and compare
        versions by their ids. Found by the review of the pull
        request, 2026-11-29.
      - After a stop the provider knows the saves of this device
        whose checks are still owed, and no others. With a base that
        carries a time its writer set, an earlier save of this device
        that is inside the window of the check is kept as a copy. A
        check that knows its file by the path and one that knows it
        by the id are not held in one order. The records that come
        back are put in the order of the clock of the device, so a
        clock that was set back between two saves reverses them. No
        data is lost in any of the three. Found by the review of the
        pull request, 2026-11-29.
- [ ] P-5 Decide the Google verification path again before other
      people use Vapor. The owner decided on 2026-11-29 (D16 of
      `docs/specs/2026-11-29-core-cli-round-four.md`): Vapor keeps the
      full `drive` scope, the Google client stays in Testing with the
      owner as a tester, and no verification is asked from Google for
      now. A sign-in then ends after 7 days
      (`docs/operations/provider-auth-operations.md`). The scope is
      restricted: Google requires app verification and a yearly
      security assessment before more than 100 users can sign in. The
      choice then is verification, or a narrower scope with what it
      costs. The task stays open: it gates general availability of the
      Drive provider.
- [ ] P-9 Small files move through Google Drive at about 2 a second.
      400 files of 1 KB took 214 s from one device to the other (the
      upload, the changes poll, and the download together), and 31
      files with one of 20 MiB took 110 s. On `80c842a` the 400 files
      took 301 s (1.3 a second), their removal 286 s, and the 31
      files 64 s. One save took 9 s to 12 s from device to device. On
      the build of 2026-11-24 the 400 files took 208 s (1.9 a second),
      their removal 82 s, the 31 files 32 s, and one save 5 s to
      11 s. The later runs of that day timed the upload apart:
      the 400 files took 154 s with a quiet host and 181 s with a soak
      on it, and the queue of the sending device was empty after 63 s
      and 73 s (about 6 uploads a second). So more than half of the
      way is the changes poll and the downloads of the other device.
      Measure those two apart, then
      raise what runs in parallel within the rate limits of the API.
      The engine has a lane for small transfers since 2026-11-24, five
      for each transfer slot, and Google Drive leaves it off
      (`small_transfers_share_a_commit`): each of its transfers is a
      request that counts against the rate limit, so the width for
      Drive has to come from a measurement with the account.
      Found with the dedicated test account in a Mac guest,
      2026-11-22.
- [ ] P-46 Commit only the bytes that the planner hashed. The engine
      records the hash that the planner read for each `two-way`
      upload, and the proof of an upload whose outcome a stop left
      unrecorded needs the cloud object to hold those bytes. A
      provider sends the file as it is when the upload reads it. A
      file that changes after the hash lands other bytes. The
      `filesystem` provider commits the version that it found when the
      upload began: its check of the size and the time stops a change
      made during the read, and does not see one made before the
      upload began. Google Drive lands the bytes that it read, a mix
      of two versions when the file changed during the read, and
      reports the MD5 of that mix. The record then proves nothing: one
      writer gets a conflict copy after a stop, and a deletion of the
      file after the stop brings it back. To close it, `UploadRequest`
      carries the planned hash, and no provider commits other bytes:
      the upload fails with `SourceChanged`, and the next plan reads
      the file again. An executor test that writes the file between
      the hash and the upload, and loses the answer of that upload,
      fails today (`one writer gets no copy`). Found by the review of
      the pull request, 2026-11-30.

## Platform layer

- [ ] C3-11 Remaining throttle inputs. macOS: a disk-pressure source
      (none is public; evaluate free space on the sync-root volume as a
      proxy). Linux: the display-server idle query and PSI (the
      interface speed is PL-3). Windows: the full sampler and idle
      notifier listed in
      `docs/architecture/platform-abstractions.md`, when that surface
      ships (C6-4, C6-5).
- [ ] PL-3 Read the interface speed on Linux, into
      `ThrottleInputs::link_speed_kbps`
      (`core/platform/src/metrics/linux.rs`). It is the starting figure
      of the bandwidth ceiling: macOS has it, so the ceiling holds from
      the first byte there. Linux reads none today, so the first
      transfer step of each direction runs with no limit, and the
      ceiling holds from the first measurement on.
      - Wired: `/sys/class/net/<interface>/speed`, in Mbit/s, for the
        interface that carries the default route (`/proc/net/route`).
        A value of `-1` or a read error means "not known", as today.
      - Wi-Fi: `/sys` has no figure. The rate of the current link
        comes from an nl80211 station query over netlink. Until that
        is built, Wi-Fi stays "not known".
      - Done when: the sampler's test reads a plausible figure or none
        on the Linux CI job, as the macOS test does, and
        `docs/architecture/platform-abstractions.md` no longer says
        "with no interface speed".
- [ ] PL-1 Check in Finder that a file which Vapor moved to the macOS
      trash offers Put Back. The move goes through
      `NSFileManager.trashItem` now, and a contract test proves the
      file is in the trash of its volume; only a person at Finder sees
      the menu item. Needs the owner, in a guest window.

### Windows (deferred, optional)

Gated on the project owner opting into a Windows surface. Nothing in
the primary path is blocked by it. See `docs/tasks/README.md`.

- [ ] C6-1 `core/platform/fs_watch/windows.rs`: `ReadDirectoryChangesW` with
      IOCP. Prefer `notify` as MVP; switch to direct `windows` crate when
      buffer sizing or rename-pair semantics need tuning. Rename pair
      handling (`FILE_ACTION_RENAMED_OLD_NAME` + `_NEW_NAME`) verified.
- [ ] C6-2 `core/platform/service/windows.rs`: Task Scheduler impl
      (per-user, `AtLogOn` trigger, `RestartOnFailure`) via `ITaskService`
      through the `windows` crate.
- [ ] C6-3 `core/platform/secrets/windows.rs`: Credential Manager via
      `keyring` or `windows` crate (`CredWriteW` / `CredReadW`).
- [ ] C6-4 `core/platform/metrics/windows.rs`: `GetSystemTimes` +
      `GetProcessTimes`, `GetSystemPowerStatus`,
      `CallNtPowerInformation(SystemPowerInformation)`, the interface
      speed, and metered connection awareness via
      `NotifyNetworkConnectivityHintChange`. The interface speed is
      the transmit and receive link speed of the interface that
      carries the default route (`GetIfTable2`), into
      `ThrottleInputs::link_speed_kbps`: the starting figure of the
      bandwidth ceiling, as in PL-3. Without it the first transfer
      step of each direction runs with no limit.
- [ ] C6-5 `core/platform/idle/windows.rs`: `GetLastInputInfo` polled on
      the 1s throttle cadence.
- [ ] C6-6 `core/platform/fs_caps/windows.rs`: NTFS Alternate Data Streams
      via `CreateFileW` with `filename:streamname`; side-file fallback on
      ReFS/FAT; case sensitivity read for the directory.
- [ ] C6-7 `core/platform/process/windows.rs`: `SetConsoleCtrlHandler` for
      interactive; `SERVICE_STOP` via `windows-service` for service runs;
      `WM_ENDSESSION` for logout.
- [ ] C6-8 Windows distribution trust chain doc:
      `docs/operations/windows/distribution-trust-chain.md` + task-scheduler
      policy in `docs/operations/windows/scheduled-task-policy.md`.
- [ ] C6-9 The named-pipe IPC transport, with the user and the hash of
      the runtime directory in the pipe name
      (`docs/architecture/windows/ipc-transport.md`).
- [ ] C6-10 `vapor report` redaction for Windows paths: drive letters
      and backslash separators in the configuration, the logs, and the
      live state. The redactor splits a path at `/` today, and its
      tests with path fixtures run on Unix only.
- [ ] C6-12 `core/platform/proxy` on Windows: the WinHTTP proxy
      settings of the user, into `ProxySettings::https_proxy`. It
      reports none today, so only `HTTPS_PROXY` in the environment is
      followed there.
- [ ] C6-13 A rename of a folder that refuses a taken name, native on
      Windows (`MoveFileExW` with no replace flag). The portable
      fallback of `fs_ops::atomic_noclobber_rename` claims the name
      with an empty folder, gives the claim up, and renames: a folder
      never takes the place of a file or of a folder with content
      there, but an empty folder that appears in that instant can be
      replaced. A rename that fails removes nothing at the name. macOS
      and Linux rename in one call.
- [ ] C6-14 `vapor run` on Windows starts `vapord` as a child and
      waits for it (`vapor_platform::process::become_program`), because
      Windows has no call that replaces a process. A `vapor run` that
      is ended from outside leaves its `vapord` running, and a signal
      for the one does not reach the other. A job object that ends the
      child with the parent closes it. macOS and Linux replace the
      process, so one process is the daemon. Found by the review of
      the pull request, 2026-11-29.
- [ ] C6-15 `core/platform/mounts` on Windows: the volume mount
      points of the host (`FindFirstVolumeMountPointW`,
      `GetVolumePathNamesForVolumeNameW`), into
      `MountTable::mount_points`. It reports no mount today. With
      none, a `pull-only` mirror does not wait for a volume that is
      mounted inside a folder it removes, and the `filesystem`
      provider leaves out no folder of the cloud folder that a volume
      is mounted at: Windows metadata carries no volume either
      (`fs_ops::volume_of_metadata`), so the two checks of the volume
      boundary are both off there.
- [ ] C6-16 `VAPOR_SECRETS_COMMAND` on Windows. The external program
      as the secret store (`core/platform/src/secrets/command.rs`) is
      chosen on macOS and Linux. Windows does not read the variable,
      and the contract test of the store runs a shell script, which
      Windows cannot run. With it, a Windows host has a store before
      the Credential Manager one lands. Found when the store came to
      macOS, 2026-11-29.
- [ ] C6-11 The Windows installers, `Vapor-windows-x64` and
      `Vapor-windows-arm64`, as a `package (windows)` entry of
      `release.yml`. One installer holds the app, `vapord.exe`, and
      `vapor.exe`; the CLI gets a directory of its own, because
      `Vapor.exe` cannot share one with it on a filesystem that ignores
      case, and the installer puts that directory on the `PATH`. Open
      with it: `.msi` or `.msix`, which follows the UI toolkit of the
      app, and how the supervisor hands over to a new build after an
      update (`docs/specs/2026-11-21-platform-release-assets.md`).

### Linux (native traits in; not a shipping surface yet)

Every `core/platform` trait has a Linux implementation that the daemon
and the CLI consume, verified by Tier 1 and the e2e harness on Linux
runners. What remains before Linux ships a surface:

- [ ] C7-7 Linux distribution trust chain doc:
      `docs/operations/linux/distribution-trust-chain.md` + systemd unit
      policy in `docs/operations/linux/systemd-unit-policy.md`.
- [ ] C7-10 The Linux packages: a `.deb` and an `.rpm` for x64 and for
      ARM64 (`Vapor-linux-<arch>.<ext>`), as a `package (linux)` entry
      of `release.yml`, each with its GPG signature inside. A package
      puts `vapor` in `/usr/bin` and installs on a host with no
      desktop: the desktop libraries are optional dependencies, so a
      server gets the CLI and the daemon and `vapor init` sets it up.
      The first packages may hold `vapor` and `vapord` only; the app
      window joins the same packages later, under the same names. The
      package check installs it on the runner and finds `vapor` on the
      `PATH`, as the macOS one does. Open with it: where `vapord` goes
      (`/usr/bin` or a private directory), and a distribution with
      neither format, which builds from source.
- [ ] PL-10 Check on a Linux desktop what `secret-tool` answers for a
      secret in a keyring that is locked. The store takes `lookup` with
      exit code 1 and no output for "could not ask" when `search` still
      lists the item, and for "not there" when it does not. That is
      what the source of libsecret says, and a stand-in for the tool
      proves the store's side of it in Tier 1. Nobody ran it against a
      real locked keyring. The same run settles whether `secret-tool
      search` prints the attributes on stdout or on stderr: the listing
      of the store reads stdout only.
- [ ] PL-11 Know a mount by more than its device number on Linux. The
      volume boundary of a sync root compares `st_dev`
      (`core/daemon/src/volumes.rs`). A bind mount of a folder of the
      same filesystem has the device of its parent, so it syncs, and
      its absence after an unmount reads as deletions. A btrfs
      subvolume inside the root has a device of its own and is left
      out, though it is no disk that can go away. The mount id of
      `statx` (`STATX_MNT_ID`) tells a mount from a subvolume.
- The `vapor service` round-trip against a real `systemctl --user`
  session (`cli.md` L2-6) and the rest of the Linux soak (TR-10).

## Tests and tools

- [ ] CT-9 Add a `cargo-fuzz` harness for parsers: ignore-rule parser,
      IPC frame parser, JSON config loader, path normalization. Short
      corpus committed in-tree; long runs ride the Tier-2 release
      gate. Not a PR gate.
- [ ] CT-12 A Tier 1 test of a profile that ends while the daemon
      runs with transfer workers on. The end of a runtime on its own
      thread, and a profile with the same id that waits for that end
      (`retiring`, `awaiting_retirement`), run in Tier E2E only: the
      Tier 1 test of the live profile set runs every provider call on
      the tick thread. Found by the review of the pull request,
      2026-11-24.
- [ ] CT-15 A daemon test cannot build a Google Drive provider on the
      scripted transport. `ScriptedHttpTransport` is compiled for the
      tests of the providers crate only
      (`core/providers/src/http.rs`), so no test of another crate can
      script Drive. What the engine does with an answer of the Drive
      provider is tested on other providers and on fakes: for one,
      that the object under a path is another one now. To close it:
      show the scripted transport to the tests of other crates, behind
      a feature that no shipping build turns on, and add daemon tests
      that run the Drive provider on it. Found while the check after a
      Google Drive create was built, 2026-11-29.
- [ ] CT-16 Run the contract of `ServiceInstaller` against the systemd
      user unit of Linux. The Tier VM program `vapor-service-contract`
      (`tools/vm`) builds on Linux and drives the native installer
      through the trait. It needs a Linux arm of its guard (a container
      or a virtual machine, as `systemd-detect-virt` reports it) and a
      host with a user systemd: a container whose first process is
      systemd, with a user session, or a Linux guest. Read from the
      code and not run: the point `not-installed` probably fails.
      `systemctl --user stop` of a unit that is gone exits with an
      error, and the trait says that a stop of a job that is not
      installed succeeds. `vapor service uninstall` stops the daemon
      after the uninstall, so a user meets the same error. The point
      `environment` may fail too: systemd reads `%` and `$` in
      `Environment=` and `ExecStart=`, and the contract gives values
      with both.
- [ ] TR-8 The Google Drive leg of the soak: the soak driver against
      the dedicated test account, in a folder of its own for each run,
      with the cloud side that the e2e harness has
      (`tools/e2e/src/cloud.rs`) as its second device. The e2e half is
      done: `./scripts/e2e.sh --provider gdrive`
      (`docs/development/e2e-verification.md`, "Google Drive mode").
- [ ] TR-10 The rest of the Linux soak: a `tmpfs`-backed cloud volume
      for the disk-full fault (the only cell still macOS-only in
      `soak.yml`), cgroup CPU and memory limits, Linux budgets for
      `perf.yml`, and the Google Drive soak mode once TR-8 lands.
- [ ] TR-12 The Google Drive leg of the release gate has not run
      inside the gate yet. Its scenarios are there and ran by
      themselves (`./scripts/e2e.sh --provider gdrive`); the first
      release after 2026-11-29 runs `./scripts/release.sh` with the
      leg for real. The gate stops at its start when the sign-in of
      the test account is missing or over.
- [ ] TR-18 Run the Google Drive mode of the e2e harness on Linux.
      The sandbox store of the harness reaches the product through
      `VAPOR_SECRETS_COMMAND` on macOS and on Linux, so nothing is
      known to be missing there. No Linux host has run the mode: it
      was built and measured on a Mac. Run `./scripts/e2e.sh --provider
      gdrive` on Linux one time, fix what it shows, and take "not run
      on Linux yet" out of `docs/development/e2e-verification.md`.
- [ ] TR-19 A scenario for the answer to a rate limit, through the
      real binaries. Google gives a rate limit only after a flood of
      requests, which the shared test account cannot take, and the
      transport checks the certificate of Google, so a proxy cannot
      make one. It needs a stand-in for the Drive API that a daemon
      can be sent to, and the product has no setting for that. The
      answer is tested on the scripted transport
      (`core/providers/src/gdrive/tests.rs`).
- [ ] TR-20 Run on Google Drive the scenarios that hold for every
      provider. The scenarios from before the Drive mode write into
      the cloud folder with `std::fs` and declare the `filesystem`
      provider. `CloudSide` (`tools/e2e/src/cloud.rs`) takes any
      provider, so a scenario that uses it runs in both modes. Each
      one costs requests of the shared account and seconds of a run,
      so choose by what the Drive provider does in its own way: ids,
      the changes feed, the trash of the account. First candidates:
      S25 (renames and moves made on this device), S26 (a tree
      removed), S36 (nested folders), S47 (a local rename is a move),
      S73 (a folder renamed in the cloud while Vapor does not run).
- [ ] TR-21 The e2e sandboxes get the `VAPOR_SECRETS_COMMAND` of the
      person who runs the suite. A scenario that needs a secret store
      then asks that person's own program, under the scope of the
      sandbox. On Linux the harness counts the variable as a store on
      purpose: a host with no desktop has no other. Since the variable
      works on macOS too, a Mac that exports it does the same. Decide
      whether a sandbox gets a store of the harness instead (as a
      Google Drive scenario does), so no run reaches a store of the
      person. Found on 2026-11-30 by the review of the Drive mode.
- [ ] TR-24 Count the requests that a daemon sends to a cloud. The
      e2e harness counts its own requests to Google Drive and prints
      the sum at the end of a run. It cannot say what the daemons under
      test sent, because the product counts none and logs no line for
      a request. A count for each kind of request (a feed poll, a root
      check, a listing, a transfer, a token request), kept on the
      device only and shown by `vapor diagnostics --json`, gives that
      figure to the suite, to the perf gate, and to the tasks about
      the cost of a root check and of a poll. With it, S106 can also
      prove that a daemon refreshes an access token that is past its
      time before it sends a request, and not after Google refuses
      one. Found on 2026-11-29: the first Drive run could give its
      cost only as an estimate.
- [ ] PT-3 Measure in the perf gate what a user waits for, so a slower
      build fails the gate. `scripts/perf.sh` checks CPU and memory of
      a soak cell today and no latency. `tools/vm/workloads/latency.py`
      times one change at a time in both directions; the gate needs
      the same on the CI runner, with budgets set there and not from a
      guest. The cases, with what a Mac guest of 4 CPUs measured on
      `80c842a` between two local folders (this device to the cloud
      folder, then the other way): a new file 1.5 s and 3.6 s, an
      edit 1.4 s and 3.6 s, a 5 MB file 4.3 s and 3.3 s (E-41), a
      rename 1.5 s and 2.8 s, a deletion 5.3 s and 6.7 s (E-40); with
      a user at the device a new file 1.4 s and 58 s (P-11); one save
      next to a busy project 54 s to 248 s (E-19); the first file of a
      burst of 1 500 after 33 s and the last after 39 s (E-38); small
      files a second up, 160 (E-31); one large file 96 MiB/s up and
      124 down; the catch-up after a pause 33 s and after a stop 22 s
      (17 s and 16 s on `d18a288`, one run each); the restart after a
      kill 21 s (PL-6); and the memory and CPU of a daemon with an
      open question (E-39). The same cases for Google Drive join with
      its leg (TR-8); measured on `80c842a` from device to device: a
      new file 9 s to 12 s, an edit 9 s, a 5 MB file 23 s to 27 s, a
      rename 11 s, a deletion 16 s, and 31 files with one of 20 MiB
      64 s.
- [ ] PT-1 Tune the soak cell `scripts/perf.sh` gates on (duration,
      seed, load) using release baseline history once per-OS baselines
      exist; gate SLO-1 on the `quiet` phases. Give the thresholds that
      the budgets document marks "not measured" a measurement.
- [ ] PT-2 Tier-2 perf fixtures: a 10k-file provider-backed fixture
      within engine budgets, a remote-apply linear-scaling measurement,
      and provider-adapter overhead microbenches. Belongs to the
      `scripts/perf.sh` release-gate suite; Tier-1 guard-rails (storm
      bounds, burst admission) already cover the regression-catching
      role on every PR.

## Backlog

Ideas that may be done: an entry here never holds work back, and it
is not counted as open work (`README.md`).

- [ ] CT-3 Audit the current `core/*` test corpus for trivial-test
      smell per `AGENTS.md §9.3` (defaults that mirror constants,
      Debug/Display string equality, serde round-trips of trivial
      structs). Remove or replace with behavior-level assertions.
      Document any kept legacy trivial test with a one-line rationale.
- [ ] CT-4 Adopt `insta` for the `--json` shape locks in `core/cli`;
      today every command has an explicit field-by-field test in its
      module and `core/cli/tests/binary.rs` locks the shell contract
      of the built binary on every CI OS. Document the `cargo insta
      review` flow in `docs/development/runbook.md` when it lands.
- [ ] TR-11 Scenarios through the real binaries that nothing runs yet:
      a backward wall-clock step while the daemon runs, which needs a
      host whose clock a test may set, and the CLI of one build against
      the daemon of a build with another IPC version, which needs two
      builds. The skew matrix is in-process, and
      `core/cli/tests/fake_daemon.rs` runs the built CLI against a
      stand-in that answers as a daemon of another version. The
      upgrade of the state database has its scenario (S84).
- [ ] TR-13 Make the heavy-user session of 2026-11-22 a run that
      anyone can repeat. Its workloads are in `tools/vm/workloads/`,
      as they ran: scripts for a manual guest, started by hand, with a
      README. They are edge-case batteries (names, file types,
      operations, conflicts, lifecycle faults), a coding workload on a
      real git repository that checks each file before it touches it
      again, a probe that times single saves next to a busy project,
      real `npm ci` and `rm -rf` cycles from an offline cache, a
      workload that moves folders, and the Google Drive cases. Needs a
      short design: whether they stay scripts or join the harness, how
      a run reports, and which of them gate a release. Each fix of a
      finding of the session adds its case to Tier 1 or Tier E2E
      first; the soak model does not produce any of them today.
- [ ] D-1 One owner for each fact that several documents repeat: the
      crash-loop schedule (four documents and one skill), the bundle
      layout (six documents), and the test tiers (five places). The
      other places link to the owner. The toolchain baseline and the
      script list have one owner each already.
- [ ] TR-25 Run `./scripts/e2e.sh --provider gdrive` one time on a
      Linux host. Idea from the Google Drive e2e work, 2026-11-30.
- [ ] TR-26 Run S25, S26, S36, S47, and S73 through `CloudSide`, so
      that each one runs with both providers. Idea from the Google
      Drive e2e work, 2026-11-30.
- [ ] TR-27 A rate-limit scenario through the binaries. It needs a
      product setting that sends a daemon to a stand-in Drive API.
      The risk: such a setting can send the tokens to another
      address. Idea from the Google Drive e2e work, 2026-11-30.
- [ ] P-47 A count for each kind of request in `vapor diagnostics
      --json`. With it, the token refresh scenario of the Drive leg
      (S106) can prove that the refresh comes before the first
      request. Idea from the Google Drive e2e work, 2026-11-30.
- [ ] E-120 Read the hash of a cloud object with no tag one time in
      `two-way`. When the planner prepares an upload over a cloud
      object that carries no tag (a file that came from the cloud, or
      that another program wrote there), it reads the hash of that
      object, and it does so for each upload of the path until an
      upload of this device tags the object. On Google Drive the stat
      carries the hash, so there is no cost. On a cloud folder on a
      disk, each such upload costs one read of the object. `push-only`
      has the other half already: a row that recorded no tag stands
      for an object with no tag, so the quick check of the row
      decides, and the hash is read one time. Found while the mirror
      comparison was built, 2026-12-05.
- [ ] E-121 Give a copied runtime directory a new device id. A
      restored backup or a migrated Mac copies `~/.vapor`, and then
      two installs have one device id. What was checked: the echo
      check of the changes feed compares exact op-ids, and an op-id
      holds the intent id and the time in milliseconds, so one install
      does not take a write of the other for its own echo. The record
      of an upload is in the state database of each install, so no
      install proves an object by the record of the other. Only the
      call that tells the Google Drive check of a write with no record
      trusts the device part of a tag, and no run showed a wrong copy
      or a lost version from it. The idea: Vapor notices that its
      runtime directory was copied to another device and gives the
      copy a new device id. Found by the review of the pull request,
      2026-11-29.
