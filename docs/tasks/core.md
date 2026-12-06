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
- [ ] E-9 Follow a local sync root whose own spelling changes while
      the daemon runs (`vapor` renamed to `Vapor` on a volume that
      folds case). Names below the root compare right. On macOS the
      watcher delivers no event for a file under the root after the
      rename, under either spelling, so a change waits for the next
      scan of everything. The cloud root of the `filesystem` provider
      is followed.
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
- [ ] E-68 A pair of folders whose move was given up is not tried
      again until the daemon starts again. A move is given up when
      the cloud refuses it, when an upload is on its way to the new
      name, and when the folder is no longer what the index describes
      at the moment the move is sent. The pair is kept in memory, so
      that a refusal costs one request and not one for each file; the
      memory holds 1 024 pairs and starts again when it is full. A
      second rename of the same folder to the same name in one run of
      the daemon goes file by file.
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
- [ ] E-135 With Google Drive, a file that the user saves in a folder
      can go to the trash of this device, or make a second cloud
      folder, while the folder has other capitals in the cloud. The
      condition: another device gave the folder a name in other
      capitals (`docs` to `Docs`), a transfer runs under the folder on
      this device, and the user saves a file under it in that time.
      This device still names the folder `docs`, and Google Drive
      matches names exactly, so the cloud has no object at the path
      of the saved file. A file that was saved with no change reads
      as a file that the cloud deleted: it goes to the trash of this
      device, and a download brings it back after the rename. A file
      with new content is sent, and the upload makes a second cloud
      folder `docs` next to `Docs`. The gap was there before, for the
      seconds from the rename in the cloud to the walk that renames
      the local folder. Since the walk waits for the work under the
      folder (`docs/architecture/data-flow.md` §Directory and symlink
      semantics), the gap lasts as long as that work, and new work
      makes it longer. Two directions of a fix. The Google Drive
      provider holds an upload whose parent folder exists in another
      spelling, as the filesystem provider does. Or the planner holds
      new work under a folder whose change of spelling waits. Found
      by the review of that wait, 2026-12-05. Read from the code; no
      run showed it.
- [ ] E-136 A folder that both sides give other capitals, each in its
      own way, while an upload runs under its old name, can leave an
      index row under a spelling that is gone. This device renames
      `docs` to `DOCS`, the cloud renames it to `Docs`, and a file
      under `docs/` is on its way. The walk moves the index rows to
      the cloud's spelling with no wait for that upload (the rule for
      a third spelling in `settle_spellings`). The check for work in
      the way of the move to the cloud compares names exactly, so it
      does not see work under `docs` for a move from `Docs` to
      `DOCS`. The upload then records its row under `docs/`. A fix
      needs both halves: the walk waits as it does for a rename that
      only the cloud made, and the check folds the names. It needs a
      recipe of its own first. Found by the review of that wait,
      2026-12-05. Read from the code; no run showed it.
- [ ] E-137 A folder that the user renames on this device while a file
      in it downloads ends in two parts on both sides. The recipe,
      with a cloud folder on a disk: a synced folder `docs` holds five
      small files. A 24 MiB file comes into `docs` in the cloud; in
      the manual sandbox of the e2e harness its download takes about 7
      seconds. About 4 seconds after the file came in, the user
      renames the folder on this device to `papers`. A run shows three
      things. The large file is under `docs` and the five small files
      are under `papers`, on both sides. The 24 MiB come down two
      times. The staged file of the first download stays in `papers`
      on this device. No file is lost, and no conflict copy is made.
      The cause: a download keeps its staged file in the folder of its
      file, so the staged file goes with the renamed folder. At its
      end the download makes the old folder again, and then it fails,
      because the staged file is not there. The old name is on this
      device again, so the move of the folder to the cloud is given
      up, and the second try of the download lands under the old name.
      A fix has two parts. Part 1: a download whose staged file is
      gone fails before it makes a folder. Part 2: the next try of
      that download waits for the move that the cloud is owed, and
      after the move the file under the new name gets a download. Part
      1 alone is a race between the next try and the move, and where
      the move goes first, the file under the new name has no download
      until a scan finds it. Part 2 has more than one answer and needs
      a design. The walk of the local folder removes the staged file
      after 24 hours. A change of only the capitals does not show this
      on a volume that folds case, because the old path still names
      the folder. The result was seen in a run, 2026-12-05; the two
      parts of the fix are read from the code.

### Found by the review of a removal that stays removed (2026-12-06)

A download no longer brings back a file that this device removed: a
scan of its folder decides what the removal does
(`docs/architecture/data-flow.md`, step 13 of Local to remote). Its
review found these states in older code:

- [ ] E-141 Decide what a removal made under `pull-only` does after
      the profile changes to `two-way`. Under `pull-only`, a synced
      file that the user removes on this device gets a download that
      puts it back. When the mode changes to `two-way` before that
      download runs, the profile is composed again on the same state
      database, and the index row and the queued download stay. The
      download of a removed file asks for a scan of its folder, and
      the walk of `two-way` reads the removal as one made on this
      device: the cloud copy goes to the trash of the provider.
      Before the scan, the download brought the file back when it ran
      before a walk. Read `docs/architecture/sync-modes.md` first: a
      mode change mid-run converges to the steady state of the new
      mode. One reading is that the work in the queue follows the
      mode of now, so a revert planned under `pull-only` does not run
      under `two-way`, and the removal reaches the cloud. If the
      documents do not settle it, it is a design question
      (`vapor-design`) before any code. Found 2026-12-06. Read from
      the code; no run showed it.
- [ ] E-142 Make each apply of keep both safe at a failure or a crash
      between its steps. Three places take the file away from its
      path before the new file or the change of the database is
      there. A path that is absent while its index row still matches
      the cloud copy reads as a removal made on this device: the next
      walk moves the cloud copy to the trash of the provider, and the
      bytes of the user stay only under a conflict name.
      1. `conflict::keep` (the answer to a `conflict` question) moves
         the file at the path to the trash, then renames the kept
         version onto the path. A rename that fails, or a process
         that stops between the two, opens the question again with
         the path absent.
      2. `apply_downloaded_payload_keep_both` moves the local file
         aside, then renames the downloaded file into place. After a
         crash between the two, the start makes the file that was set
         aside a conflict copy, and the path stays absent. The cloud
         copy has other bytes than the row, so a walk downloads it,
         unless another device put the bytes of the row back in the
         meantime.
      3. `resolve_upload_conflict` renames the local file to a
         conflict name, and removes the index row and the upload
         record in the database batch of the tick. A crash before that
         batch commits, or a removal of the row that fails (it only
         logs a warning), leaves the path absent with its row. The
         same exception holds: the cloud copy must hold the bytes of
         the row again.
      Each place needs an order of steps where the path is never
      absent while its row stays, or a start that finds the step half
      done. Found 2026-12-06. Read from the code; no run showed it.
- [ ] E-143 Keep the approval of an answer when its intent joins a
      pending one. `enqueue_intents_coalesced_with` (`state_db.rs`)
      finds a pending row of the same path and kind, raises its
      priority, and leaves its approval as it was. The `Delete` of a
      `prefer-local` answer to a `type-mismatch` question carries the
      approval of the answer, because no index row vouches for the
      cloud side. When an unapproved `Delete` of the path waits
      already, the answer joins it and loses the approval. The
      deletion planner then keeps the cloud side, as for any deletion
      with no index row, and the answer has no effect. The doc
      comment of the function states the rule that a row keeps its
      own approval; the fix changes the rule (an approval is added,
      never removed) and the comment. Found 2026-12-06. Read from the
      code; no run showed it.
- [ ] E-144 Make a deletion with no index row wait for the quiet
      window too. `plan_delete` (`executor.rs`) holds a deletion while
      events of this device are still in their quiet window, or while
      an upload of the same size waits, so that an atomic save or a
      rename lands first. That wait runs only when the path has an
      index row. A deletion with no row does something only for a
      file whose upload outcome was never recorded: the record of the
      upload is the evidence. For such a file, an atomic save (the
      program removes the file, then writes the new one) or a rename
      sends the cloud object to the trash of the provider before the
      new file lands. Nothing is lost: the new file goes up as a new
      object. A rename loses the move of the cloud object, and the
      trash holds a version that the user did not remove. Found
      2026-12-06. Read from the code; no run showed it.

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
- [ ] E-75 On Linux the look for a disk inside a folder that a
      `pull-only` mirror removes still walks the folders under it on
      the tick thread. A btrfs subvolume that is not mounted on its
      own has a device of its own and is in no list of mounts
      (`/proc/self/mountinfo`), so the list alone would let the mirror
      move the folder to the trash with what the subvolume holds. The
      mount table of Linux says that it does not cover every volume
      (`MountTable::covers_every_volume`), and the volume boundary
      then compares the device of each subfolder, as before
      2026-11-29. The trash makes the same look again on its worker,
      before and after the move, and a disk that it finds makes the
      mirror wait. macOS reads no folder. The same subvolume inside a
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
      one either, PL-11), or no walk in the planner, which the look of
      the trash makes safe for a mirror. Not checked on a real btrfs
      volume.
- [ ] E-74 On Linux, nothing may ask for a walk when a disk that was
      mounted inside a folder of this device leaves. On macOS the
      watcher reports the mount point at the unmount, and the daemon
      reads it as a folder that appeared: it reports each file in it,
      which takes the mark off its index row, and the files sync again
      at once (e2e S135). inotify probably gives no event in the
      parent folder at an unmount, so the files that the disk hid
      would wait for the next scan of everything, and a file that the
      user removes meanwhile would come back. Not checked on Linux. To
      close it: a run of S135 on Linux, and, when it is red, a walk of
      the folder above a mount point that the list of the mounts no
      longer names.
- [ ] E-71 A local root that is a link, and that gets another target
      while the daemon runs, keeps syncing the folder of the start.
      The runtime resolves the link one time, when the profile is
      composed, and checks that folder from then on. The new target is
      taken at the next start or the next change of the profile, where
      it asks as a folder that the profile did not adopt. Read from
      the code; no run showed it.
- [ ] E-117 An answer about a root whose try fails can turn into a
      second question about the folder that the answer made. Nothing
      is deleted; the user answers twice. Two cases, each shown on
      2026-12-05 by a Tier 1 probe:
      1. A local `recreate` whose write does not land. The worker makes
         the folder and writes a fresh marker, and the write of the
         answer fails (a full drive, a stop before the tick that
         harvests the worker, a tick that is not saved). The next look
         finds a marker that the profile never recorded and asks
         `root-replaced`; the `recreate` closes. Probe: the write of
         the local identity fails once, then 60 ticks. To close it:
         the tick records the id of the marker before the worker
         writes it, as the cloud side records that it makes a folder
         (`root_identity.cloud_pending`), and a look that finds that id
         adopts the folder as the answer's.
      2. A cloud `recreate` whose tries keep failing after the folder
         was made. The record that the profile makes the folder counts
         for `CLOUD_ROOT_CREATION_RECORD_SECONDS` (210 s), and the
         waits between tries are 5 s, 60 s, then 600 s. Probe: with
         three failed adoptions the answer closes after about 685 s
         and a `root-replaced` question opens; with two it lands. To
         close it: a try that ends with the folder at the place
         renews the record, and the record counts until the next try
         ends, not for a fixed time.

### Found while the pace of the daemon was measured in a Mac guest (2026-11-29)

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

## Providers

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
- [ ] P-37 A file that gets another name in a cloud folder on a disk
      reaches this device in one of two ways, and mostly in the same
      way for one start of the daemon. The perf gate on 2026-11-29,
      one rename at a time, seven for each start. The fast way: the
      log says `Renamed the local file instead of downloading a moved
      cloud object` (0.3 s to 0.9 s). The slow way: it says `Moved a
      file Vapor removed on this device to the trash` with
      `reason=cloud-delete`, and the new name comes down as a new file
      (4.2 s to 4.7 s). Of three starts on the runner, two took the
      slow way for six and seven renames, and one took the fast way
      for all seven. What differs: both slow starts log `The cloud
      root watcher asked for a rescan; the next poll expires the
      cursor` and `Remote changes cursor expired; scheduling
      whole-scope reconcile and re-baselining` about 1.2 s after the
      start, while the tool writes its first files, and the fast start
      logs neither. So a re-baseline of the changes feed is a likely
      cause, which three starts do not prove. The `filesystem` provider
      has no id for a file, so a rename arrives as a removal
      and a new file, and the removal waits `MOVE_SETTLE_DELAY_SECONDS`
      for its other half when the two are not paired. Make every start
      pair. The perf gate holds the figure as `rename-down`, with a
      wide budget that spans both ways; after the fix, measure its
      budget again.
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
- [ ] P-52 Bring back a cloud object that a compared deletion took out
      and did not put back. A deletion takes the object out of its
      name first (Google Drive moves it to its trash, a cloud folder
      on a disk to the trash of the cloud root), compares it with what
      the engine saw, and puts back an object that is another one or
      holds other content. When the request that puts it back fails,
      or the daemon stops between the two steps, the version of the
      other writer stays in that trash. The next try of the deletion
      finds no object at the path and reads the deletion as done, so
      nothing brings the version back. Drive keeps it for 30 days, and
      a user can restore it by hand. It takes another writer and a
      fault in the same moment. The fix: a follow-up record that
      outlives the daemon, as the check after a create has
      (`take_follow_up_changes`, `resume_follow_ups`), written before
      the object leaves its name and ended when the comparison is
      done. Found by the review of the pull request for removals on a
      look of that moment, 2026-12-05.
- [ ] P-54 A folder that a user deletes on the device takes to the
      trash of Google Drive what the device never showed. A Google
      Doc, Sheet, or Slide, a shortcut, and a file with `/` in its
      name are no entries for the engine: no listing gives them to it,
      and the device has no file for them. When the user deletes the
      folder on the device, Vapor removes the folder in the cloud, and
      they go to the trash of Drive with it. The user never saw them
      on the device, and Vapor compared none of them (`AGENTS.md` §4).
      The owner decided what Vapor does: D24 of
      `docs/specs/2026-11-29-core-cli-round-four.md`. To build: the
      removal of a cloud folder keeps the folder when a listing shows
      such a file, and the files that sync go to the trash as they do
      today. Vapor asks one question about the folder, with two
      answers: remove these files too, or keep them. Until the user
      answers, the folder is back on the device, empty. The test that
      states what the provider does today
      (`a_folder_goes_with_what_no_listing_shows_the_engine`) changes
      with it. Found by the review of the pull request for removals on
      a look of that moment, 2026-12-05.

## Platform layer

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

### Windows (deferred, optional)

Gated on the project owner opting into a Windows surface. Nothing in
the primary path is blocked by it. See `docs/tasks/README.md`.

- [ ] C6-1 `core/platform/fs_watch/windows.rs`: `ReadDirectoryChangesW` with
      IOCP. Prefer `notify` as MVP; switch to direct `windows` crate when
      buffer sizing or rename-pair semantics need tuning. Rename pair
      handling (`FILE_ACTION_RENAMED_OLD_NAME` + `_NEW_NAME`) verified.
- [ ] C6-2 `core/platform/service/windows.rs`: Task Scheduler impl
      (per-user, `AtLogOn` trigger, `RestartOnFailure`) via `ITaskService`
      through the `windows` crate, with `installed_environment`, which
      reads the environment of the installed task back.
- [ ] C6-3 `core/platform/secrets/windows.rs`: Credential Manager via
      `keyring` or `windows` crate (`CredWriteW` / `CredReadW`). Windows
      also reads `VAPOR_SECRETS_COMMAND` then, as macOS and Linux do
      (`core/platform/src/secrets/command.rs`), with a stand-in for its
      contract test that Windows can run.
- [ ] C6-4 `core/platform/metrics/windows.rs`: `GetSystemTimes` +
      `GetProcessTimes`, `GetSystemPowerStatus`,
      `CallNtPowerInformation(SystemPowerInformation)`, the interface
      speed, and metered connection awareness via
      `NotifyNetworkConnectivityHintChange`. The interface speed is
      the transmit and receive link speed of the interface that
      carries the default route (`GetIfTable2`), into
      `ThrottleInputs::link_speed_kbps`: the starting figure of the
      bandwidth ceiling, as in PL-3. Without it the first transfer
      step of each direction runs with no limit. The free room of a
      volume (`core/platform/volume_space/windows.rs`) comes from
      `GetDiskFreeSpaceExW`: the bytes free to the caller, as
      `f_bavail` gives them on macOS and Linux. Until then a download
      checks nothing before it starts, and only a write that finds no
      room makes it wait.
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
- [ ] PL-14 The NTFS file id of a folder on Windows, into
      `fs_ops::node_of_metadata`. It reports none today, so the
      `filesystem` provider pairs no folder that gets another name in
      a cloud folder on a disk there: the device moves the files one by
      one, with no transfer, and a folder with a file that only this
      device holds stays under the old name. macOS and Linux read the
      device and the inode.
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
      of the store reads stdout only. It also tells whether the store
      can answer `ready_for_write`, which a sign-in asks before it opens
      the browser: it answers yes today, so on a locked keyring the
      consent comes first and then the write refuses it.
- [ ] PL-11 Know a mount by more than its device number on Linux. The
      volume boundary of a sync root compares `st_dev`
      (`core/daemon/src/volumes.rs`). A bind mount of a folder of the
      same filesystem has the device of its parent, so it syncs, and
      its absence after an unmount reads as deletions: in `two-way`
      and `push-only` the cloud files that it held go to the trash of
      the provider, though the user removed none of them. The status
      and `vapor ignored` do not name it, and `data-flow.md` names the
      limit. Not checked on Linux. A btrfs
      subvolume inside the root has a device of its own and is left
      out, though it is no disk that can go away. The mount id of
      `statx` (`STATX_MNT_ID`) tells a mount from a subvolume. The
      trash compares devices too (`core/daemon/src/trash.rs`), so a
      bind mount at a folder above an item, made between the look at
      the item and its move, puts an item of another folder in the
      trash.
- [ ] PL-12 Say once that the host has no inotify watch left. With
      `fs.inotify.max_user_watches` spent, the watcher does not start.
      A local watch that does not start stops the start of its
      profile, and the changes feed of a cloud folder on a disk fails
      at each poll with a WARNING each time. The user sees one message
      that names the sysctl to raise, and sync goes on by the scans
      until the watcher starts. Found while the watcher learned to leave out a folder
      that it may not read, 2026-12-05.
- [ ] PL-13 Watch the rest of a tree that arrives with a folder that
      may not be read in it (a move into the sync folder, an archive
      that a tool unpacks). `notify` adds the watches of a new folder
      itself and stops at the first folder that inotify refuses, with
      no error, so the folders after it in that tree get no watch. The
      scans still compare them. Found while the watcher learned to
      leave out such a folder at its start, 2026-12-05.
- [ ] PL-15 Read the last two throttle inputs of Linux.
      - Idle time: on a desktop the notifier reads zero today, so with
        `userActivity` at `auto` idle boost never runs there
        (`core/platform/src/idle/linux.rs`). The display server knows
        the real figure: the XScreenSaver extension on X11, the idle
        notify protocol in a Wayland session. Each is a client library
        of its own.
      - Pressure stall information: `/proc/pressure/cpu`, `memory`,
        and `io` tell how long tasks waited for each resource. The
        sampler reads none of it (`core/platform/src/metrics/linux.rs`),
        and `ThrottleInputs` has no field for it. Which state a stall
        moves the throttle to is a question for the owner when the
        task starts.
      - A host with no display server, or a kernel with no PSI, keeps
        the input it reads today. The interface speed is PL-3.
- The `vapor service` round-trip against a real `systemctl --user`
  session (`cli.md` L2-6) and the rest of the Linux soak (TR-10).

## Tests and tools

- [ ] CT-12 A Tier 1 test of a profile that ends while the daemon
      runs with transfer workers on. The end of a runtime on its own
      thread, and a profile with the same id that waits for that end
      (`retiring`, `awaiting_retirement`), run in Tier E2E only: the
      Tier 1 test of the live profile set runs every provider call on
      the tick thread. Found by the review of the pull request,
      2026-11-24.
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
- [ ] TR-8 The Google Drive leg of the soak. It needs the soak driver
      (`tools/soak`) with the cloud side of the e2e harness
      (`tools/e2e/src/cloud.rs`) as its second device, a folder of its
      own in the test account for each run, the secret store of the
      harness for the sign-in, and an oracle over cloud listings.
      Hours of churn also need a budget of requests for the shared
      account.
      The perf gate joins this leg with its cases for Google Drive (one
      change at a time from device to device, measured in a Mac guest
      on `80c842a`: a new file 9 s to 12 s, an edit 9 s, a 5 MB file
      23 s to 27 s, a rename 11 s, a deletion 16 s), and with the
      failed-attempt rate after a network recovery that the budgets
      document lists as not measured.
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
- [ ] PT-8 Eleven figures of the perf gate have no budget: `new-file-down`,
      `edit-down`, `file-5mb-down`, `rename-down`, `delete-down`,
      `in-use-new-file-down`, `catch-up-pause`, `remote-apply-8k`,
      `large-file-down`, `large-file-down-ratio`, and
      `supervisor-restart`. Since 2026-12-05 the changes feed of a
      cloud folder on a disk reports a file when it stays the same, so
      each change in the cloud folder reaches this device about one
      second later, and the supervisor looks again soon after it
      restarts the daemon. Their old rounds left
      `tools/soak/src/perf/budgets.json`. Measure them with three
      rounds on `main`, on a runner of the class `github-macos-arm64`
      (3 CPUs), after the change to when a deletion in the cloud folder
      is applied, which moves `delete-down` and its neighbours again.
      That change is in since 2026-12-05: a deletion that the cloud
      made waits until the cloud removed nothing for three seconds, so
      the measurement can run.
      Then adopt the run and run the gate once. The procedure is in
      `docs/performance/acceptance-budgets-and-benchmark-harness.md`.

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
- [ ] TR-28 Remap the registry path in the release build of every
      platform, and check each package for it. Fact: about 230 panic
      locations of dependencies (regex, rustls, ring) in `vapord` and
      `vapor` hold the path of the cargo registry of the build machine,
      `$HOME/.cargo/registry/src/...`. A release that users get is
      built in CI, so its paths are the ones of the runner; a package
      that a contributor builds holds the contributor's home. The idea:
      `--remap-path-prefix`, or `trim-paths` where cargo has it stable.
      Found with `strings` on a release package while the path of the
      checkout was checked, 2026-12-05.
- [ ] P-47 A count for each kind of request in `vapor diagnostics
      --json`. With it, the token refresh scenario of the Drive leg
      (S106) can prove that the refresh comes before the first
      request. Idea from the Google Drive e2e work, 2026-11-30.
- [ ] E-118 A local root on a volume that hangs stops the tick of
      every profile once: the first contact of a profile that a live
      reload adds makes its local folder on the tick thread (one
      `mkdir`, before its watcher starts). Idea from the review of the
      reads of the local root on a worker, 2026-12-05.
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
- [ ] P-55 List a Google Drive folder that went to the trash more
      than one time. The provider lists it one time after the request
      and moves the late entries out, so an entry that another writer
      adds after that listing stays in the trash of Drive with the
      folder. Idea from the review of the pull request for removals on
      a look of that moment, 2026-12-05.
- [ ] P-56 Pair a folder that gets another name in a cloud folder on
      a disk while the daemon is stopped. The `filesystem` provider
      keeps what tells a renamed folder in memory only, so the scan of
      the next start finds a folder that is gone and one that is new:
      the device moves the files one by one, with no transfer, and a
      folder with a file that only this device holds stays under the
      old name. A name that both sides changed in that time ends as
      two folders, each with every file.
- [ ] P-57 The device that lost the write keeps its own version, with
      no wait for the other device. Today the device whose upload holds
      the name makes the copy, so the lost version waits in the version
      history of Google Drive until that device runs its check.
- [ ] P-59 Close two gaps of the Google Drive check after an
      overwrite. In both, no data is lost.
      - A file that gets another folder or another name between two
        tries of one copy gets a second copy at its new place. The
        check looks for the copy where the file is now.
      - After a stop, the provider knows only the saves of this device
        whose checks are still owed. An earlier save inside the window
        of a check is kept as a copy when the base carries a time that
        its writer set. A check that knows its file by the path and
        one that knows it by the id are not held in one order. The
        records that come back go in the order of the clock of the
        device, so a clock that was set back between two saves
        reverses them.
      Found by the review of the pull request, 2026-11-29.
- [ ] P-48 Check the new Google Drive objects whose record a kill
      lost and that no check reaches: a folder, and three kinds of
      file.
      An upload makes the folders of its path on its way, and the
      check after a create takes the later one of two folders of one
      name out (`docs/architecture/data-flow.md` §The check after a
      Google Drive create). The record of such a folder is in the
      provider only: the engine records the uploads of files. A
      daemon that is killed in the tick in which the folder is made
      has stored no record of it, so the next run does not check its
      name. When another device made the same folder in that moment,
      both folders stay, the path names the one that Drive made first
      on every device, and the listing asks the user about the name
      after 10 minutes. Nothing is lost. It takes the kill and the
      second device together. Read from the code; no run showed it.
      The token that a folder carries (`vaporMade`) is random, so a
      start cannot find the folders of this device by it. The idea: a
      folder also carries a property that names the device and the
      profile that made it, as a file carries its op-id. A start then
      searches Drive for the folders with that property, and checks
      each one that has no record. Found while the create with no
      record was built, 2026-12-05.
      The engine tells the provider of a new file whose record a kill
      lost, from its record of the upload. Three kinds of file are not
      reached: a file in a folder that this device made as the later
      one of two, or below it (the path names the other folder, and
      the merge of the two then keeps the later folder); a new object
      at a path that still has its index row (the cloud lost the
      object and this device changed the file); and a file of a
      `push-only` profile, which writes no record of an upload. In
      each case a second object of the name stays when another device
      made the name in that moment, and nothing is lost. The idea: the
      record of an upload is written in every mode, the engine tells
      of a create for a path with a row too, and the provider reads
      the later folder of a path as well. Found by the review of the
      pull request, 2026-12-05.
- [ ] P-58 Look for a removal through a folder of the path that
      Google Drive left marked when a live folder of the same name
      stands next to it. An upload of a new file under a marked folder
      `S` makes a new live folder `S`. A later look for a file that
      the marked `S` holds walks the new `S`, finds no entry of its
      name there, and answers `Absent`. That file is then in the trash
      of Drive under the marked `S`, and its copy on this device is in
      the trash of Vapor. Before the look for a removal, that file
      went the same way. It needs a mark that Drive left on a folder,
      which no run of the Drive check saw. Idea from the review of the
      look for a removal, 2026-12-06.
- [ ] P-60 Work in a cloud folder on a disk from a handle of the
      folder that the provider holds, not from its path. When another
      folder takes the place of the adopted root at the same path (the
      root goes away and a new folder gets its name), the feed of the
      cloud folder asks for a root check, the take of that check finds
      another identity and keeps the root, and the profile holds. A
      transfer that a worker runs before then writes by the path, so
      its file can land in the other folder. A deletion is safe: it
      removes a file only when the
      file is what the engine compared, and it moves the file to the
      trash of the cloud folder. The idea: the provider opens the root
      one time and reaches every object from that handle (`openat` and
      the calls like it), so a path that leads to another folder writes
      nothing there. Found by the review of the pull request that takes
      a cloud root by its identity, 2026-12-06.
- [ ] E-131 Read the ignore files inside a folder that a machine
      fills (`node_modules`, `build`, `target`, and the others that the
      walk for ignore files skips) when the rules let that folder sync.
      Today the walk never enters such a folder, so a `.gitignore` in
      it does not apply, and its files sync by the rules above it.
      Found by the fuzz targets of the parsers, 2026-12-05.
- [ ] E-132 Report a `deviceId` that a person edits while the daemon
      starts. `bootstrap.rs` resolves the id from `vapor.json` and runs
      with it. Later, when the reloader starts to watch the file, it
      reads the persisted id again as the id the daemon started with.
      An edit between the two becomes that id, so no poll says that
      the new id waits for a restart, and the daemon keeps the old
      one. The idea: compare with the id that the process uses. A
      daemon that could not write its id to the file needs a case of
      its own: a plain comparison with the file would then ask for a
      restart at every poll. Found while the first poll of the
      reloader was fixed, 2026-12-05.
- [ ] E-138 One rule for what a paused profile shows while a hold is
      on. A new hold keeps the pause on the screen
      (`hold_for_missing_root`, `hold_for_replaced_root`,
      `mark_sign_in_required`), but
      `restore_run_state_after_root_recovery` puts a root hold, a
      one-way hold, or a cloud root that is not ready in its place. That
      function runs when the cloud root is ready again, at the first
      probe of a start, at the confirm of a one-way mode, when the
      local root is back, and when a root is reattached. Sync starts in
      neither case, because each hold stops work and the end of a hold
      sets the pause again; the rule belongs to the design of the
      status of the Mac app. Found by the review of a fix to the
      sign-in reason, 2026-12-05.
- [ ] PT-9 Match a watcher event only against the ignore rules of the
      folders above its path. The callback matches each event against
      every glob set of the tree (sets of 4 096 globs), so a tree with
      1 000 ignore files costs 119 µs for each event. Measured on
      2026-12-05 with a release build and the common Node `.gitignore`
      in each folder:

  | Folders | Rules | Globs | Sets | Build | Match |
  |---|---|---|---|---|---|
  | 80 | 4 795 | 18 216 | 5 | 239 ms | 9.5 µs |
  | 160 | 9 515 | 36 136 | 9 | 475 ms | 18.6 µs |
  | 1 000 | 59 075 | 224 296 | 55 | 3.13 s | 119 µs |

  One set for the whole tree builds in 252 ms and matches in
  10.8 µs at 80 folders, and takes 12.75 s to build at 1 000. The
  idea: keep the sets of each folder apart, and match a path only
  against the sets of the folders above it, so the cost follows
  the depth of the path and not the size of the tree.
