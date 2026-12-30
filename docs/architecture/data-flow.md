# Data Flow

## Local to remote

1. The platform fs-watch source emits path metadata (FSEvents on macOS, ReadDirectoryChangesW on Windows, inotify on Linux). inotify refuses a watch on a folder that the user may not read. The watcher leaves that folder out, watches the rest of the tree, and adds the watch when a change of permissions makes the folder readable. Until then the scans look at the folder, and they tell the user that they cannot read it. One limit stays: a tree that arrives later (a move, an archive that a tool unpacks) with such a folder in it gets no watch for the folders that come after that folder, and only the scans compare them.
2. Daemon callback canonicalizes the watch root once at startup, then for each event performs only lexical path normalization, watch-root prefix check, and ignore-rule filtering before pushing the record onto a bounded incoming-events queue. Per-component symlink resolution is deliberately NOT done in the callback. Paired renames split into a delete for the source path and a create for the destination so both sides stay actionable. When the callback observes a change to an ignore file, it flags the shared path filter for a rebuild. The rebuild runs on a worker, the runtime swaps the new rules in between ticks, and a whole-scope reconcile follows, so a rule change applies without a daemon restart and to the files that already exist. A change to the rule keys of `vapor.json` takes the same path. Events dropped at the bounded-queue boundary are counted and repaired by a deferred whole-scope reconcile scheduled on the next drain.
3. The runtime thread drains the incoming queue into the bounded in-memory event/intent maps on its next tick. When an event leaves its quiet window, the tick performs full per-component symlink resolution against the real filesystem; events whose paths resolve outside the watch root (symlink escape, traversal through symlink chains) are dropped with a diagnostic and never enter the scheduler. So are events of a path behind a link in the root, wherever the link leads; the watcher sets no watch behind one. So are events whose path runs under a file: a folder that a file replaced, whose own event carries the change. The rule is the same on every OS, though Unix reads such a path as "not a directory" and Windows as "not found".
4. Per-directory 2s storm thresholds (200 unique paths or 600 events) compact noisy subtrees strictly *below* the watch root into deferred `RECONCILE_SUBTREE` markers so storms stop per-path fan-out early; the watch root itself compacts only via the separate 5000-pending global trigger, so a busy-but-healthy tree cannot collapse the whole scope. A storm is compacted in the folder that holds it. A few changes next to a burst can take the folder above it over a threshold first; the compaction then goes down, one level at a time, to the folder whose window holds more than half of what tripped, until no folder under it does. The changes next to the burst stay events of their own. A compaction takes its burst with it: the detector forgets the windows of the folder right under the watch root that holds it and of every folder under that one, so one save in a folder next to it does not compact their common parent, and no window counts an event that the window above it lost. The reconcile of a compacted folder starts a fixed time after the storm in it ends: 1.5 seconds in `Idle` (`DEFERRED_RECONCILE_IDLE_QUIET_RELEASE_MILLIS`), 30 seconds in the other states. The storm is over when the folder takes in fewer than `STORM_ABSORBED_BUSY_EVENTS` events in a window, so ordinary work in it (a save a second) does not push the reconcile back. A storm that goes on is scanned all the same: 30 seconds after it was first seen in `Idle`, and `DEFERRED_RECONCILE_MAX_DELAY_MILLIS` after in the other states. The compaction ends when its reconcile is released, not when the walk is done: the walk lists the folder after that moment, so it sees every change the compaction took in, and a later change travels as its own event again. When a walk of the folder is under way at that moment, it can have passed the folder already. The request then waits for the end of that walk, and the folder is walked one more time. When the scan of another folder waited for the walk, that one goes first, and the folder follows 2 seconds later: a storm that lasts never keeps the other folders from their scan. The same holds for each other request that comes during a walk, also while the walk waits between two slices, for a cloud that is away, or in `Suspended`: the queue row of the walk says only when it goes on. When the compacted folder is no longer a folder here and the index has rows under it, the walk also compares it by its name in the folder that holds it, as the walk of a folder that the cloud names does: the removal of the folder follows the index, and the cloud keeps no empty folder. So does the walk of a name that is a file or a link here, which has nothing to list on this device, and the next try of a walk whose cloud folder could not be listed, since the cloud can hold a file at the name. While a folder waits for its scan, `vapor status` reports `reconcile.state: waiting` with the number of changes it holds and the folder. A change is one event of the watcher: each event of the paths the compaction took, and each one the folder took in after.
5. A 250ms debounce/coalesce tick emits stabilized events after per-path quiet windows (shorter for key configs, longer for lockfiles). A file whose type has no class waits one second when its writes came in one go (a copy, a save): how a file was written says more about whether it is complete than its name does. Only a file whose writes are spread over more than a second, which is what a file that still grows looks like, waits the longer 4 seconds. The watcher can be late: macOS sometimes reports a write seconds after it was made, and a file that a program still writes then looks quiet. So the tick also reads when the file itself changed last. When that is after its last report and less than the quiet window ago, the file goes on waiting, from that time, and counts as waiting for its writer. A write while the tick runs counts too: the tick keeps the time of its beginning, and has not read the reports of that moment. A save whose report came after it waits no longer than before. The time is the one of the last change, which no program can set, or the modification time where the volume or the system keeps no such time. A time ahead of the clock says nothing, and each other one counts one time, so no date makes a file wait with no end. On a disk that rounds its times up, or a share whose clock is ahead, a save can wait some seconds more, five at most. A report in `two-way` about a file that is exactly the one of its index row (the size, the date, the number, and the time of the last change, which no program can set back) queues nothing. The watcher can report a file one more time after its upload, Vapor itself reports each file of a folder that came or changed, and a plan for each would ask the cloud for the object and for the folders above it. What the cloud did meanwhile, the feed tells. The report counts all the same in each of these cases: work waits or runs at its path, or removes or moves a folder above it; the cloud is owed a move next to it or above it; its work failed; the user is asked about it, about a folder above it, or about the profile; an old version of it waits next to it; nobody recorded the outcome of its upload; a rule or a disk hid it; its object is at another path or belongs to another file; its folder is another one than when the row was written. A volume that keeps no numbers or no times of the last change gives no such answer, and each report counts there.
6. A keyed latest-wins scheduler keeps one intent per path, supersedes stale actions, and requeues dirty paths after in-flight work finishes. A scan begins from its row in the durable queue, and it is always the scan of the folder of that row: another scan that the scheduler holds at that moment goes to the queue with the next tick, to the row that waits for its folder or to a new one. The end of a scan completes its row, so a scan under the row of another folder would leave that folder with no scan.
7. A throttle controller evaluates 1s power, thermal, load, disk, network, and activity samples to select `Idle`, `Light`, `Throttled`, or `Suspended`.
8. Planner, hash, upload, and reconcile stages acquire strict throttle-gated work permits before starting. A reconcile scan starts in every state but `Suspended`, at the caps of that state. A whole-scope reconcile that is requested while one walks (a rule that changed, dropped events, `vapor reconcile`) gets a walk of its own after it, because the walk under way already passed some folders. A scan spends a planner slot and a read token, yields on slice expiry or throttle changes, and clears compacted subtree boundaries after successful quiet completion. The listing of a cloud folder runs on a thread of its own, and the walk asks for the listings of the next folders ahead: 8 at one time in `Idle` (`RECONCILE_LISTINGS_IN_FLIGHT`), 4 in `Light`, 1 in `Throttled`. The folders are still compared one by one, in the order of the walk, each with the time its listing was asked for. A walk whose slice ends while it waits for a listing is due again at once, so the answer of the cloud is what moves it on and no timer stands between two folders. A compacted subtree is released at the end of its deferral in every state but `Suspended`, so a burst on a device on battery still syncs. In `Idle` it is released as soon as the burst is over, and its scan is due at that moment. A whole-scope reconcile runs at startup, once each 24 hours (`WHOLE_SCOPE_RECONCILE_INTERVAL_SECONDS`), and on the user's request: `vapor reconcile` (the app's Sync Now) queues one at once and opens the reconcile boost window. While a queued scan waits, `vapor status` reports `reconcile.state: waiting` with the reason, so a machine in use never looks stuck without saying why.
9. A live daemon runtime loop wires watcher ingest -> incoming queue drain + symlink resolution -> debounce -> scheduler -> durable queue -> workgate -> reconcile, so the local engine runs as one composed pipeline instead of isolated primitives. The loop is event-nudged: fs-event callbacks and IPC control requests signal a tick waker, and a fully idle daemon relaxes from the 250 ms work cadence to a 1 s cadence. Exactly one daemon may serve a `vapor_dir` (an OS advisory lock on `vapord.lock` enforces it). On a shutdown signal the loop stabilizes every local event still inside its debounce window and writes the resulting intents to the durable queue before exiting (`intents_flushed` in the shutdown log line), so a change reported moments before SIGTERM does not depend on the next startup reconcile to be found. `Pause` semantics: ingest/debounce/durable-flush keep capturing intent state and in-flight work finishes, but no new work is released or leased until `Resume`.
10. A SQLite durable queue/state DB (WAL, `synchronous = NORMAL`) persists pending and leased intents, recovers interrupted leases on startup (resetting `attempt_count` for leases older than `LEASE_TIMEOUT_MILLIS`) and sweeps stale leases periodically in-run, coalesces scheduler flushes per path and kind of work against already-pending rows inside one transaction (§One row for one path), requeues retryable failures with exponential backoff/jitter/slower rate-limit delays (with `attempt_count` incremented only by the retry path, not by leasing; a wait of the planner for something else, such as the entries of a removed folder that have to leave first, counts in `wait_count` and uses none of the retries, and such a wait is looked at half as often after each 50 looks, down to once in 5 minutes), durably finalizes terminal failures, and injects a whole-scope startup reconcile (bounded by `STARTUP_RECONSTRUCTION_BARRIER_DEADLINE_MILLIS` to avoid starving non-reconcile work) so volatile pre-DB intent loss is reconstructed conservatively after restart. Every write of one tick is one transaction, and so one write to the log of the database: under a burst of small files a write for each statement cost a fifth of the tick thread, and on macOS each one waits behind the flush of the drive that the transfers of the moment ask for. A statement that a tick runs for each file is prepared once for the connection and kept, because to parse it at each call took a fifth of the tick thread too. A daemon that is killed inside a tick loses the writes of that tick and nothing else; its intents are leased or pending again at the next start. A tick that fails or panics keeps what it wrote before. A write of a tick whose error ended the whole transaction (a full drive) takes the tick with it: while the tick is open the database refuses every commit, so no later write of that tick lands on its own, the tick is reported as not saved, and the profile is composed again from the database. A command that writes to the same database (an answer to a decision) asks for the lock each millisecond, so it gets its turn between two ticks of a busy daemon within a third of a second.
11. Provider selection is injected at runtime startup per profile, so daemon orchestration uses the provider trait boundary instead of hardcoding any cloud type in core engine state. `provider = "filesystem"` (default) selects the real filesystem provider; `provider = "gdrive"` selects `GoogleDriveProvider`. New backends onboard through the checklist in `provider-onboarding.md`.
12. Non-reconcile work flows through a staged executor that leases durable intents into bounded planner, hash, transfer (upload/download), and apply-delete stages under workgate/throttle caps instead of finishing one leased intent at a time. Every blocking provider call (remote stats and hash probes during planning, `begin_upload`/`begin_download`, transfer-session steps, remote deletes) runs on a small provider-job worker pool, never on the tick thread. Hashing a local file runs on the same workers, and so does every other read of a local file's content: the probe of a cloud deletion reads the local files whose size is the indexed size and whose modification time is not, and a download job reads the local file its payload displaces when the size of that file could match. The tick thread uses such a hash only for a file that still has the size and the modification time the worker saw; a file with no usable hash (larger than one hash step, changed since, unreadable) counts as changed, which keeps it. The reads of a deletion's probe stop when the throttle puts hashing on hold, and a deletion whose check stopped part of the way is tried again; it is not decided on the files nobody read. The read of a download stops too: its payload stays staged, the download waits in its stage, and it lands once a worker may read the file. A stop of the daemon loses nothing: the intent is still in the queue, and its next try downloads again over the same staging file. A file that a transfer writes is durable before it gets its name: its bytes are flushed to the drive first (`vapor_platform::fs_ops::make_durable`). On macOS the costly part of that flush is for the whole drive, so the files that are written at the same moment share one flush; each still waits for a flush that started after its own bytes reached the drive. The same holds for a discard: when the volume of a file refuses a trash folder, a worker copies the file to the trash of the runtime directory and removes the original, and the tick thread only renames. The tick loop dispatches jobs and harvests their outcomes, so provider RTT and a large file stall neither fs-event draining nor debounce nor IPC status, and the upload/download concurrency caps buy real parallel transfers. The calls outside the executor follow the same rule with one thread per call: the changes poll, each directory listing of the reconcile walk, the walk's comparison of a file a crash left set aside with the file at its name, and the cloud-root retry start on one tick and are harvested on a later one (the walk resumes at the directory whose listing landed). An expired changes cursor is dropped, the whole-scope reconcile that repairs the gap is queued, and the next poll is the baseline. No reconcile walk starts while the feed waits for a cursor (the first poll after a start, the baseline after an expiry or after a root that came back), so each listing of a walk is newer than the cursor and a change is in the walk or in the feed. The wait ends with the answer of that poll, whatever it is, and it does not apply to a provider with no feed. When the answer is a failure (the device is offline at the start), a walk may start with no cursor; the baseline that answers later queues one more whole-scope reconcile, which finds a change made between that walk and the baseline. A daemon profile's first cloud-root check runs on a worker at its first tick, and the run state is `starting` until it answers, so IPC answers at once. A check that the cloud does not answer for now (no route, a rate limit, a server error) keeps `starting`, with the cause in the reason, until one gets through; a running profile stays `running` and its reason says that the cloud cannot be reached now. A check that a lasting cause stops (a refusal, a proxy that asks for a sign-in, a cloud folder under a file, a secret store that cannot be asked) is `error`, with the cause in the reason, and the check is tried again. A ready root stays ready. Work goes on while the cloud answers other requests, and waits while it gives no answer at all (§What stops a whole profile). The first check that gets through gives `running` again. A local folder or a marker that cannot be read, a full cloud, and a full device show as `error` before a cloud that is away. The log of the changes poll has one line when polls start to fail and one when a poll answers again, with the count and the time; the line is a warning only for a cause that the user must act on. Transfers remain chunked `TransferSession`s, and each provider owns its chunk size: workers re-check the throttle gates and draw a byte grant from the bandwidth token bucket between steps, so a `Suspended` throttle hands the session back at its checkpoint instead of aborting it, and an empty bucket holds the session until the bucket's wait is over. A step that moves more than its grant (a provider's chunk has a least size, 256 KiB for a Google Drive resumable upload) leaves the bucket in debt for the difference, and the next grant waits until the refill has paid it. A step asks for no more than the session says is left, and a job that moves more than the session said was left when the job began fails as transient: its source grew, and its steps are sized for a payload that no longer is. A session of the `filesystem` provider moves the version of the file it began with, the size and the modification time it found, and no more. At its end the file must still be that version, in the cloud folder for a download and on this device for an upload; else the transfer lands nothing and fails with `SourceChanged`. That failure spends no try: the transfer waits one quiet window at the least, each wait doubles up to the longest retry delay, and the next event of the file (the debounce on this device, the feed of the cloud) makes it due at once. The grace in which an event is taken for the trace of a failed try does not hold for it, since the event comes only when the file stays the same. A scan that asks for the path makes it due too: a daemon that starts again gets no event for a file that stays the same. A file that a program writes with no pause is read one time for each step of the wait, never fails for good, and never counts as blocked in `vapor status`. The hash check of an upload that may replace only the cloud copy it was planned against reads that copy as it was when the upload began, and no more: a copy that another program writes on is a changed copy, and both versions are kept. Bytes read from a file that a program writes at the same time can mix old and new, a version that never was on any device, and a program can save a file again between the hash of the planner and the read of the upload. So an upload carries the hash that the planner read (`UploadRequest::planned_hash`), and a provider commits only bytes that have that hash. The `filesystem` provider hashes the bytes as it stages them, and compares before the staged file gets its name. Google Drive hashes each byte one time, as it reads it: a file that goes in one request is compared before the request goes out, and a file that goes in chunks before the chunk that commits. A chunk that Drive took in part goes again from memory, never from a second read of the file, so what Drive holds is what was hashed. The part that goes again keeps to the bytes of its step. Drive can answer the last chunk as it answers one in the middle, with every byte taken and no file made: the provider gives the session back, and the upload fails as transient and starts again. A last answer that cannot be read is an answer that did not come: the write can be in Drive, so the provider owes its check and the upload fails as transient. An upload whose bytes are not the planned ones lands nothing and fails with `SourceChanged`, with the wait described above: no try is spent, and the next plan reads the file again. Two looks at the size and the time of the file stop most such uploads early. The engine looks before it asks the provider, so no byte goes out. Google Drive looks before each step, so an upload in chunks stops at its next chunk. They save transfers and decide nothing. A large file that is saved again during its Google Drive upload therefore starts again from zero. The provider gives the upload session back to Drive with one DELETE of its address, because Drive keeps an open session and its bytes for a week; the answer to that request decides nothing. The transfer waits with no try spent, and the next event of the file makes it due. The engine compares the hash that a completed upload reports with the hash that it planned. The two differ only by a fault of a provider or of the cloud. The engine then writes an ERROR line, records the row with the hash, the size, and the time that the cloud reports and with no time of the local file, and fails the upload as a transient failure, so the next plan sends the file over that object. Cheap stage transitions chain within one tick (lease → plan, permit-acquire → first hash chunk, hash-complete → transfer dispatch), so a small file no longer pays a fixed tick of latency per pipeline stage; durable leasing orders by priority class (`state-schema-migrations.md` §Current schema) so reconcile backlog never starves fresh edits.
13. A file present on one side only is not always a file to transfer. When the sync index has a row for it and the surviving copy is exactly what was last synced (the rsync quick check on that side, or the provider's hash), the other side deleted it while no daemon was watching, and the walk propagates that deletion: a `Delete` for a file gone from this device, an `ApplyRemoteDelete` (into the trash) for a file gone from the cloud. A surviving copy that changed since the last sync is kept and transferred instead, and a pair the index cannot vouch for is transferred. The same evidence rule holds for a deletion that the watcher reports: with no index row for the path, and none under the id of the cloud object (§A name or a place that the cloud changed), the planner keeps the cloud object and downloads it again, because Vapor never deletes a cloud object that it did not compare, and a file that is back when the deletion is planned drops the deletion. A row that holds the id of its object vouches for that object only (coordinator, 2026-12-25). Another object at the name came there since, and nobody here removed it, so it stays and comes down, also when it holds the same. The refusal writes nothing to the cloud, the new row holds the id of that object, and the next removal takes it. What an upload of this device sent, with an outcome that was never recorded, is no such object, also when the upload made a new one. When that upload went into an object, another object with its op-id is a copy, and it stays. What a user can see: when another device replaces a file or a folder by a copy, and they removed, renamed, or moved the old one here just before, the copy comes back under the old name one time. So the row has to follow the object at the name. A change in the feed that names another object than the row is no echo, also with the content of the last sync. It costs one look at the object and no transfer, and the row takes the id. The row of an upload of this device holds the id of its object, so its own changes stay echoes. A removal that an answer of the user orders goes by the content, and so does a removal where the row or the object has no id. The download planner of a `two-way` profile reads the same evidence. A download for a file that is gone from this device brings nothing back when the cloud copy is what this device last synced: the index row of the path has no hidden mark, and the cloud copy holds what that row last saw (the size, then the hash). The same holds for a cloud copy that an upload of this device sent and whose outcome was never recorded (below). The file was removed here, and the planner asks for a scan of its folder. The scan decides the deletion with every guard of the walk, as for a file removed while no daemon watched. So a change of the feed that comes late (the echo of an earlier upload) does not restore the file, and a removal that the watcher never reported reaches the cloud too. A cloud copy with other content, a path with no index row and no such upload, a row with the mark of an ignored name, and a download that an answer of the user asked for still download the file. So does every download of a `pull-only` profile. A modification time never decides that a deletion wins. Besides the sync index, one other thing is evidence: the record of an upload of this device whose outcome was never recorded (§Conflict handling). A cloud object that carries the op-id of such an upload of the path and holds the hash that it sent is what this device sent, so a deletion of the file here reaches the cloud, into the trash of the provider like every deletion, with or without an index row. The walk sends a file gone from this device whose object carries such an op-id to the `Delete` planner, and the planner reads the hash: an object that holds other bytes stays and comes back. Both deletion kinds still pass the executor's own guard. A deletion in the cloud removes the object that the planner compared and no other. The request carries the object as the probe read it, the provider takes the object out of its name and compares what it took, and an object that another device wrote in the meantime goes back to its name (`provider-onboarding.md`, the delete contract). When the deletion cannot end that comparison, a record ends it later (§The end of a compared deletion). The deletion then reads the path again, and a cloud copy that changed is kept and comes down. A deletion can wait for a place to run after its probe (with Google Drive it runs in the same places as an upload), so the time between the two is not always short. A mirror sends no such comparison: it removes whatever the path holds. A cloud file with no index row (another device added it to a folder that was deleted here) stays. A cloud folder that holds files that no listing shows (a Google Docs file, a shortcut, a name that cannot be a sync path) stays with them too: no deletion compared them. The folder comes back on this device empty, and a `cloud-only-files` question asks the user (§Decisions). No answer of the user stands in for the row: the removal that a `type-mismatch` answer orders rests on rows that its look at the cloud wrote (§Decisions). A whole-scope walk after a `reattach` or `recreate` answer runs with `reconcile.merge_without_deletions` set and transfers every one-sided file. The walk also removes the index rows of names that neither side holds any more (a file that left both sides while no daemon watched, the old spelling of a name that both sides respelled), unless the row was written after the cloud listing was asked for. A whole-scope walk keeps the rows that hold an id until its end, because they can pair a cloud entry in a folder that it compares later (§A name or a place that the cloud changed). Left in place, such a row would later vouch for a deletion that never happened: the file put back on this device would read as deleted in the cloud and go to the trash. The planner removes such rows too, at the moment a deletion finds its path gone from both sides: the rows under a folder that left this device and the cloud go with the row of the folder and its id, except a row that was written after the cloud was asked. They stay, with the id of the folder, while the folder may have another name or place on this device (a move that is owed to the cloud, its files next to it under another name, a queued upload of a new file that has the name and the size of one of them), while changes of this device are not in the queue yet, and while the provider leaves something out of sync under the folder (a disk mounted in the cloud folder hides files that the cloud still holds). The next walk removes the rows that stayed, and the row of the folder when nothing is at its path. While this device has a folder there again, the row of the folder stays, and a rename in the cloud pairs with that folder only by the rule of §A name or a place that the cloud changed. The records of uploads of those names go too, so a file put back in the cloud does not read as deleted here; a record whose path has queued work stays, because its upload can still be out.
14. A rename is recognised from the sync index, not from the watcher, which reports it as a delete and a create (a `Rename` intent for the destination on macOS). At the upload gate, a new path whose hash and size match an index row whose local file is gone becomes one `Provider::move_object` of that cloud object, and the index row moves with it. Several synced files can have that content. The row of this very file comes first, among the first 4,096 with that content: its size, its time, and its number on the disk say which one that is. A report of a write takes the time off a row until the content was compared, and macOS can report the old name of a renamed file with a write from some seconds before. The row keeps its number then, and the number says which file it was. The file of another row can still be here, under a new name of its folder. So while the row of this file cannot give its object, because there is work at its old name, another row gives one only when its folder is at its place. A copy has no row of its own, and takes the object of any file that is gone. So does a file that a tool wrote again under its new name, and one that an editor saved as a new file just before the rename. There, and on a volume that keeps no numbers for two equal files with one time or for a file that a report of a write named, only the content decides: one of two equal files can get the object of the other one, with its versions, its comments, and its sharing. Where the provider has ids, a worker looks at the object under the old name before the request: another object than the id of the row names, or an object with an id where the row holds none, means an upload instead. The request then names the object that the look found, and the provider moves no other: another device can remove the file and put a new one at its name between the look and the request. An id tells the two apart, and in a cloud folder on a disk that keeps the numbers of its files the size, the time, and the number of the file do. A look that finds nothing ends the move, on every provider. One limit stays: on a network share, exFAT, FAT32, and Windows a rename moves what has the name, so a file or a folder that takes the old name in the moment between the look and the rename moves in place of the old one, and its content goes over the file of the user. No other work starts at the old name while the move runs, and no second move takes the object, also while the file only gets other capitals: when two new files have that content, the other one takes another source or goes up. A provider with ids would make both moves, and the first file would have no object. When a move lands and the index has the id of the object at a third path, the object came from there: that file loses its row and goes up again. The deletion of the old path that waits in the queue is withdrawn when the move lands, and a deletion under that path stays. One that looks at the cloud while the move runs waits for the move, and is planned again when the move took its row: it finds nothing to remove. A deletion that is under way before the move (its look at the cloud, its wait for a slot, or its request) keeps the move away from that object, because a provider with ids removes the object that it found under the old path, also after a move gave the object another name. The move takes another synced file with the same content then, or the file goes up as an upload. The checks compare the cloud path too, so a name alias, which gives one cloud path two paths on this device, cannot hide a deletion. When another device puts the old folder in the trash just before the move, the moved file or folder stays in its new place, because keeping data wins over a deletion (`AGENTS.md` §4). The row of the new path gets the time of the file only when the file is as it was when its hash paired it with the object. A file that a program saved again before the move ended gets a row with no time, so the next look reads the file and the save goes up. A folder that got another name or place on this device does not go this way, file by file: it is one move of the cloud folder (§A name or a place that this device changed). In the download planner, a new cloud object with the size and remote mtime of an index row whose local file is present and untouched is confirmed by hash (the backend's, or one probe) and applied as a local rename with no transfer, but only when the cloud has no object under the old name any more: a copy that kept its time (`cp -p`, a Finder duplicate) has the same size, time, and content, and it is downloaded as a second file. When several rows have that size and that time, as the files of a burst that a tool wrote in one go can, the planner asks the cloud about one of them, in this order: the row that holds the id of the object, then a row whose path waits for a removal from the cloud (the other half of a rename), then the others. In each group a file with the name of the new object comes first, since a folder that got another name keeps the names of its files, and then the row that was written first. The renamed file takes the id of the object at its new name, which is another object when a program copied the file and removed the old one. So that the create half is seen first, a deletion made on this device waits one settle window on its first planning while local events are inside their quiet window. Then a deletion of a synced file waits while a transfer of its size could be the new name: on this device an upload of a new file of that size, from the cloud a download to a name with no file and no index row here, of that size or of a size that nothing said. A deletion of a synced file also waits while a walk of the profile runs, on either side, in each sync mode that carries the deletion to the other side: the walk has not queued every change yet, and can still find the file at a new place. In `pull-only`, a removal from the cloud waits for a walk only when its index row holds the id of the object: there only the id pairs the file with a new place, because a download finds a move only in `two-way`, and a wait that can find nothing would only delay the removal. A deletion that an answer of the user queued does not wait for a walk, because the answer decides the path. After a stop, the walk at the start finds a file gone from its folder before it lists the folder that holds it now, and the deletion that it queued would otherwise go to the cloud before the upload that is the move. A removal from the cloud would go to the trash of this device before the download or the walk that finds the move in the same way. That race exists only when the scan at a start lasts longer than the 60 seconds that removals from the cloud already wait after a start (`CLOUD_REMOVAL_SETTLE_MAX_SECONDS`), or with a provider whose feed keeps its place over a restart and has no ids. The daemon keeps the cloud size of each download that the feed or a scan queued until the download leaves the queue, in memory, 4 096 at most, so after a start a deletion waits for any download. The wait ends with the walk, or 5 minutes at the latest (`RENAME_HALF_WAIT_MAX_SECONDS`) after the later of two moments: the deletion was queued, or the profile started to sync. Past the 5 minutes the deletion goes, also while the walk or the transfer of its size still waits. A later upload of the file under its new name is then an upload, not a move, and a file that the cloud removed goes to the trash of this device while its new name comes down as a download. Meanwhile the deletion is planned again after as long as it has waited, from 3 up to 30 seconds (`RENAME_HALF_WAIT_LONGEST_DELAY_SECONDS`). Until its wait ends, it takes only the planner places that other due work leaves, so the waiting deletions never keep the transfers that end their wait from their planning, also with one planner place. To reach that other work, each lease reads every due deletion that waits. A deletion gets its mark at its first planning, at the pace of the planner places, so the deletions that wait are at most what the planner marks in the 5 minutes, and the cost ends with the wait. With a place free, it goes at most 30 seconds after the transfer of its size left the queue; with none, it is planned when its wait ends, at its usual place in the queue. It counts no try, and the status shows the deletion as pending with its reason (a transfer of the same size, or the scan of the folders), never as blocked. A deletion that the cloud made waits for a quiet cloud first (§Remote to local, item 4). That wait ends only when a read of the feed that started after the quiet has answered, so a new name that the feed reported until then is a queued transfer. A new name that the feed still holds in a quiet window of its own (a cloud folder on a disk reports a write after 1 second of quiet), or that it hands over after the longest wait, is downloaded, and the old name went to the trash. The two halves of a rename are seen at the same moment, so when neither holds, nothing can turn the deletion into a move, and it proceeds at once. An upload whose bytes the cloud already holds completes without transferring. A change in only the spelling of a name, on a volume that folds case, is a rename too and reaches the other side as a move (§Directory and symlink semantics). On a provider that has an id for each object, a rename made in the cloud is not found this way at all: the provider reports it as one move, and the device renames the same file or folder (§A name or a place that the cloud changed). The move at the upload gate has one more case there. When the cloud has no object at the old name and the index holds an id for it, the object may have another name in the cloud that the feed has not said yet. The upload then waits one settle window, at most `MOVE_SETTLE_MAX_DEFERRALS` times, and the feed is polled at once: an upload at that moment would put the name of this device in the cloud as a second object. The move of a folder that got another name or place on this device waits the same way when the cloud has no folder under the old name, on every provider with a changes feed, with or without ids (§A name or a place that this device changed).
15. The reconcile walk compares each file pair with the rsync quick check on **both** sides: a pair is converged when the sizes match, the local size and mtime are what the sync index recorded at the last transfer, the local file is the same one by its number (§Another file with the same size and time), and the remote size and mtime are what the index recorded from the provider at that transfer. A pair the index has no row for, or that fails either check, is verified once through the upload planner in two-way mode, which knows the last synced hash: identical content converges silently and records the row; a local copy still equal to the last synced hash means the change is remote-only and becomes a download; a remote copy still equal to it means the change is local-only and becomes a guarded overwrite; both moved is a keep-both conflict, unless the cloud holds an upload of this device whose outcome was never recorded (§Conflict handling). A row that holds no local time vouches for nothing either: an upload writes such a row when the file changed while it was sent, so the row holds the hash of the bytes that went up and no time for the file that is here. The pair goes to the planner, which hashes the file one time and records its time, so the next walk passes on the quick check. A row that holds no time for the cloud copy is the same case on the other side: the pair is compared by content one time, so an edit in the cloud that kept the byte count comes down, and the planner of that download records the time of the object. A `push-only` mirror compares that pair by content one time too: it sends its version when the content differs, and records the time either way. The op-id tag on the remote is never taken as proof on its own that the remote is unchanged, because an in-place write keeps the tag on a filesystem; the remote quick check has to agree. The planner of an upload or of a cloud deletion takes a row with no remote mtime the same way: it reads the hash of the object, and the content decides, so a cloud object is never deleted on its tag alone. A planner that finds the content unchanged records the mtime it saw, and so does an upload that sends no bytes. The provider reports the remote mtime with every completed transfer (`TransferOutcome::remote_modified_at`).

On macOS the throttle inputs are read from the host every second: system and daemon CPU load, power source, thermal state, Low Power Mode, resident and physical memory, and keyboard/pointer presence. On Linux they come from `/proc` and `/sys`: CPU load and memory, whether a battery is discharging, the hottest thermal zone against its trip points, and whether a graphical session exists at all (a headless host counts as idle). Where the host gives no keyboard and pointer signal (every Linux host, and a daemon on a Mac with no window-server session), the `userActivity` key says who counts as a user at the device: `always`, `never`, or `auto`, the reading just described. Low Power Mode has no source on Linux and keeps its neutral default. The free room of a disk is no throttle input: it makes no slower pace, and a download that it cannot hold waits on its own (§Room on this device). The speed of the network interface is read on macOS only; it is the first estimate of the link capacity (§User resource budgets). Windows is not a shipping surface; its sampler returns static defaults and the daemon logs a warning at startup saying so. The daemon's startup log names the inputs the host feeds it.

A throttle state makes sync slower. Only `Suspended` stops it, and only critical thermal pressure gives `Suspended`: a condition that can last (battery power, a user at the device, Low Power Mode) never stops sync. Battery power, fair thermal pressure, and a CPU load outside Vapor at or above 35% give `Light`. Low Power Mode, keyboard or pointer input (except next to a first sync, §A first sync at full speed), serious thermal pressure, and a CPU load outside Vapor at or above 60% give `Throttled`, which runs one planner, one hash worker, one upload, and one download. The daemon's own CPU above `resourceLimits.cpuPercent` first takes workers away (§User resource budgets) and gives `Throttled` only when one worker is left. The CPU load outside Vapor is the system CPU less the daemon's own: the two thresholds say how busy the rest of the device is, and the ceiling says how much of it Vapor may use. Counted in both, the daemon would throttle itself for the load that its ceiling allows. So with other programs at 25% of the CPU and Vapor at its ceiling of 15%, the state is `Idle`, and Vapor stays at 15% by measurement. A provider that answers "slow down" narrows uploads, downloads, and planner probes to one each until its delay is over.

## Queue priority and the reconcile boost

Within one durable flush batch, key-config and code paths enqueue ahead of lockfile noise (reusing the debounce classification as the priority signal). `vapor reconcile` also opens a bounded 30s boost window: deferred reconciles release immediately (bypassing their not-before times) and the remote feed polls on the next tick. Execution still answers to the throttle ladder, so the boost speeds up scheduling, never resource impact. The scan that `vapor reconcile` or a change of the ignore rules queues holds no other work: a file that changes while it walks syncs next to it. Only a scan that rebuilds what the profile cannot trust holds the rest until it ends, for 60 seconds at most: the scan of a start after a stop that was not in order, and the one after a sync root came back or was attached again. A runtime that ends in order (a stop of the daemon, a profile that is disabled or composed again) first writes what it held in memory to the durable queue, and then a mark into its state database. It writes the mark only when nothing is left that the queue does not hold: a runtime that ends before its own rebuilding scan ended, or with a scan that still waits for its ignore rules, leaves none. The start that finds the mark takes it away and holds nothing behind its scan. A crash, a kill, a first start, and a database that was set aside leave no mark.

## The order in a git repository

git writes the objects of a commit first, and then what names them. The copy of
a repository is whole at each moment only when the files arrive in that order
too. So work in a `.git` waits for other work there
(`core/daemon/src/repository_order.rs`). The same table holds for uploads and for
downloads, and only the last row looks at both directions:

| Work | Waits while one of these is on its way |
|---|---|
| an object, a pack, an object of LFS | nothing |
| the `.idx` of a pack, the lists of packs, the commit graph, a table of `reftable` | objects and packs |
| the index of the project or of a submodule, `shallow` | the rows above |
| `packed-refs`, a ref, the `tables.list` of `reftable` | the rows above |
| all other files, such as a reflog or the index of a linked worktree | objects and packs |
| `HEAD` | all rows above but the last one |
| the removal of a ref | `packed-refs` |
| the removal of any other file | nothing |
| the removal of an object or a pack | all other work in the repository, up and down, but for the removal of a folder that waits for the files in it. When the whole `.git` left this device, nothing that comes down |

"On its way" is: in the queue or in work, failed for good while its file is
here, reported by the watcher and not in the queue yet, or in a folder of the
repository that a scan has still to list. A file that names objects also has to
be the same for 2 seconds before it goes, so that the reports of its objects are
here. A write while the tick runs counts as one of its beginning. A time ahead of the
clock, as on a share with another clock, holds nothing.

- The repository of a submodule or of a linked worktree is inside the `.git` of
  its project, and counts with it. The path says which file of a submodule it is.
  One case has no answer in the path: the `HEAD` of a submodule whose folder is
  named `logs` counts as a reflog, so it can be there some seconds before its
  branch.
- The wait is stored as the reason of each row
  (`REPOSITORY_ORDER_WAIT_REASON`) and costs no attempt. One answer puts off all
  that waits for the same, and it ends in the tick in which the last of what it
  waited for lands. While a branch, an index, or `HEAD` waits for something that has
  no row, such as a scan or a report that is not in the queue yet, a look comes each
  second. A look each 30 seconds is the fallback. The removal of an object has only
  that one, and one each 5 seconds while something has no row: a repository in use
  rests for a moment again and again, and there can be tens of thousands of these rows.
- A look costs the same in a small repository and in one with 30,000 rows: it is a
  few steps in an index of the queue, and passes a folder in which nothing counts
  in one of them. Two queries also pass each row that their time leaves out, with
  some steps of SQLite for each: the one that puts off what waits for the same, and
  the look for a branch that waited for long. A long list of waiting rows is put off, and made due again, in
  steps of 1,000.
- A scan lists a `.git` in one go, before the folders that it found earlier, so a
  branch waits only while the scan is in its repository. The scan of each day and
  the one that the user asks for find nothing that was not reported, and hold no
  branch before they come to its repository. Every other scan of everything can find
  commits that nobody reported: the one after a start, after lost events or a storm,
  after a gap in the feed of the cloud, for ignore rules that changed, or for a file
  in the sync folder itself that failed again and again. The branches wait from the
  first word of it until it passed their repository. With storms that never end, an
  upload waits for the first scan of everything that began after its file was written,
  and not for the ones behind it. A download waits until a scan has no other one behind
  it. A program that writes 200 objects and more every two seconds keeps a scan of its
  own folder busy, and the branches there wait until it slows down.
- A folder can get other capitals in the cloud while an upload in it runs. The scan leaves
  it out and looks again later. When the folder is not directly in the sync folder, that
  look is a scan of the folder around it, and the branches in there wait until the upload
  is over. The older ones stay in the cloud, and they are whole.
- A burst of 200 objects and more, such as a large commit, is found by a scan of its
  folder. The queue runs one scan at a time, so during a long scan of everything these
  objects sync after it, and their branch with them.
- An object can be one that never goes up: a file that nobody may read, or a name
  that the cloud refuses. The branches of its repository then stay back until
  somebody repairs it, because a branch without its commit is worse than an old
  copy. The next one of them names that file ("waits for a file that cannot sync:
  app/.git/objects/ab/cdef") and counts as blocked, so `vapor blocked` and the
  app show it.
- `HEAD` also waits until the folder `refs/` is there.
- The index goes before the branch. A device can go off between the two, right
  after a commit. With the branch and without the index, the next commit on
  another device would take that commit back: its index is still the old one. With
  the index and without the branch, `git status` shows the changes of the commit
  as staged there, and nothing is lost.
- A ref never waits for the removal or the transfer of another ref. A ref `a/x`
  needs the place of the removed ref `a`, and a wait between them could have no
  end.
- The removal of a branch waits for a `HEAD` on its way, because the old one can name that
  branch. It does not when a branch on its way needs its place (`a/x` for `a`, `a` for
  `A/x`), and not for a `HEAD` that git holds back in a linked worktree, which can take as
  long as a rebase is open there.
- No clock ends a wait for the order: a branch that goes before its commit, or that leaves
  while `HEAD` names it, breaks a copy that was whole. A wait ends when its cause goes. What
  fails again and again is blocked, so the status names it. What waits behind it only waits.
- A program that writes objects without a pause does not keep the branches back
  for ever. A branch that waited for 10 minutes goes when for one more minute each
  object on its way was a new one. The copy can then miss the objects of the last
  moments, until they land. An object that is on its way for longer still holds
  it: when the cloud takes the objects more slowly than the program writes them,
  the cloud keeps the older branch, which is whole, until the program pauses.
- git throws an object away when no branch here names it. A branch that comes from
  another device can name it, and it can wait here for hours, while a rebase is
  open. So the removal waits for both directions, and has no limit. In a
  repository that never rests, the cloud keeps the old objects.
- The removal of a branch that was never sent waits for nothing, because the cloud has
  nothing of it: `git pack-refs` can take a branch that is some moments old. In a mirror
  it waits, because a mirror also removes a file of the cloud that no row is about. The
  removal of an object that was never sent waits as the other ones do, up to 30 seconds
  after the rest: each of them would ask the cloud, and a `git gc` can leave thousands.
- git writes a new object or pack into a file with another name first (`tmp_obj_*`,
  `tmp_pack_*`). These names never sync. Nor does `objects/pack/multi-pack-index`, a list
  of the packs of one device: old packs stay on a device in `two-way` (below), and with a
  list that names a pack that is not there git fails ("cannot read commit object"). When
  its project is removed on another device, the list goes to the trash with it. One that
  synced before this rule stays in the cloud, and so the folder of the project stays, there
  and on the other devices, with that one file.
- A repository that is removed as a whole, such as a submodule, leaves the other side
  file by file and in any order. Until the last one is gone, what is left there is no
  whole repository, and it stays so while this device is off.
- A new version of the index, of `HEAD`, or of a ref takes its name in the moment
  in which the old one leaves it, where the volume has such an exchange. git reads
  these files at any time, and with no index it begins a new one.
- The plan of a transfer asks this, and the last step of an upload asks again: a commit
  can come in between. A download does not. It takes the content that the cloud has at
  that moment, and another device can send its next commit between two looks at the
  changes of the cloud. This device then has the new branch before the objects of that commit:
  until the next look, which is a second away with a cloud folder on a disk and five
  seconds with Google Drive, and while those objects come down. git can say there that
  an object is missing, and some seconds later it does not. When this device goes off in
  that moment, it lasts until the device is back.
- A write into a `.git` of this device also waits while git works there: see the
  next section.
- The order is for git. The folders of Jujutsu, Mercurial, and Subversion, and a
  bare repository with no `.git` in its path, sync file by file.

### While git works in a repository

A write into a `.git` in the middle of a git command, or while a rebase is open,
makes git fail, or git goes over what was written. git says itself when it works
(`core/daemon/src/git_at_work.rs`):

- A command holds a lock: `index.lock`, `HEAD.lock`, `packed-refs.lock`, or the
  `.lock` of the file that Vapor is about to write.
- An operation is open: `rebase-merge/`, `rebase-apply/`, `MERGE_HEAD`,
  `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `sequencer/`, or `BISECT_START`.
- The user writes the message of a commit in an editor: `COMMIT_EDITMSG` is newer
  than the last line of `logs/HEAD`, and git explains itself in it (a line that
  begins with `#`). git holds no lock then, and ends the commit with an error when
  its branch moved. After 10 minutes the message belongs to a commit that the user
  gave up. A `git commit -m` in a script leaves no such message. With another
  comment character (`core.commentChar`) or with `commit.status` off git explains
  nothing, and Vapor does not see the open message. A branch that comes then ends the
  commit with "cannot lock ref", and the next `git commit` works.

Until that ends, nothing but objects and packs is written into that `.git`: no
download, no removal, no move, and no conflict copy. The files of the project go
on. Vapor asks before it plans the work and again at its last step. For a ref it
also takes the lock of git (`<ref>.lock`) for the moment in which the new version
gets its name. A lock of Vapor that a killed daemon left is known by its content,
and the next write there removes it. No lock syncs, in either direction, also
when the user has ignore rules that do not name the locks.

**Which file waits for what.** A commit of another device comes down while git works on
this one:

| What comes down | git works in the project | git works in the linked worktree `wt` | git works in a submodule |
|---|---|---|---|
| objects and packs, of all | come at once | come at once | come at once |
| the index, the branches, `packed-refs`, the reflogs, and `HEAD` of the project | wait for git | come in the order. The branch that `wt` is on waits for git | come in the order |
| the index, `HEAD`, and the reflog of `wt` | come in the order. `HEAD` waits for the branches of the project, so it waits for git too while one of them does | wait for git | come in the order |
| the files of the submodule | come in the order of their own repository | come in the order | wait for git |

"In the order" is the table of the last section: objects first, then the index, then the
branches, then `HEAD`. When git is done, what waited comes in that order too. What waits for
git is still on its way, so each name that needs it waits as well: a branch comes after the
index also when a `git status` held only the index back for a moment. Three things are places
of their own, and no name outside waits for them: another repository (a submodule, or the
project around it), the folder of a linked worktree, and the branch that this one is on. The
table is for a command that runs and for an open operation. A lock that a killed command left
in a linked worktree or in a submodule holds only the one ref after the first minute, and
`HEAD` of the project does not wait for that ref.

- **Whose operation it is.** The files of an open operation sync like all others.
  On another device they are a copy, and nothing waits for them there. An
  operation counts on the device that made one of its files or changed it since.
  The id of the last write in the index row says which device that was. When the user
  goes on with it on another device and ends it there, its files leave the cloud. They
  hold nothing here from then on, and leave this device too. `git worktree prune` on
  another device can remove the data of a linked worktree whose work tree is only here. An
  open operation in it stays until git ends it here. When somebody ended it there and
  removed the worktree too, its data and its branch wait here until `git worktree prune`,
  and `vapor blocked` names it. Vapor does not decide this by the work tree: it can be on a
  disk that is away, or somebody moved it.
- **One by one.** Nothing inside a `.git` is taken for a renamed file, in neither
  direction, but for a change of only its capitals. Many refs have one content: `git gc`
  puts `main` into `packed-refs`, and a new branch begins at the same commit. The new name
  comes and the old one goes, each at its place in the order, and each asks git first. The
  old name of a branch waits for a new `HEAD`, so git finds the current branch until then. A
  folder that the cloud removed, such as the one of a linked worktree, goes when git uses
  nothing in it. A `.git` still moves with its project.
- **Which `.git`.** A submodule and a linked worktree have an index and a `HEAD`
  of their own, so each holds only its own files. A branch waits too while git
  works in the linked worktree that is on it, or that rebases it.
- **A ref that both sides changed.** A conflict copy in `refs/` stops git, and what only a
  copy names goes with a later `git gc`. So the worker that brings the version of the cloud
  first looks for the commits that only the version here names
  (`core/daemon/src/repository_landing.rs`). Each one gets a ref under
  `refs/remotes/<device>/`, on the disk, and then the new version lands with no copy. The
  same goes for `packed-refs` and for a detached `HEAD`. The new lines of a reflog go after
  the ones of the cloud, and the file goes up again. New are the lines after the last sync,
  or all when it never synced here. When the user removed one of the lines that synced, the
  file gets its copy like any other. The last line is the one of the commit that the ref has,
  so the reflog comes after its ref and after `packed-refs`. When somebody moved the ref or
  wrote the reflog since the worker read them, the download begins again.
- **How long.** A look comes each 2 seconds in the first minute, and each 30
  seconds after that. The wait costs no attempt. After 10 minutes the row counts
  as blocked, and its reason says what the user has to end: "waits for git: a
  rebase is open in app". Vapor never writes into an open rebase, also not after
  days.
- **Limits.** A download that is complete and meets a command of git at its last step is
  thrown away and comes again. A submodule or a linked worktree that is new on this device
  waits while git works in the project. A conflict copy gets its name some milliseconds
  after the last look at git. When a person goes on with a merge on two devices at one
  time, the staged files of this one become a conflict copy. A `pre-commit` hook that runs for long leaves no sign. A branch
  that comes at that moment ends the commit with "cannot lock ref", and the next
  `git commit` works. The removal of the whole project in the cloud does not
  wait: it is what the user did there, and the trash keeps the files. A change of
  only the capitals of a name in a `.git`, which a scan carries, does not wait
  either. A new `packed-refs` waits for no linked worktree. When it moves a branch
  that is only packed here, and that a linked worktree rebases at that moment, the
  end of that rebase says "cannot lock ref". Its commits are there, and
  `git rebase --abort` ends it.

### What git needs, and what stays here

Two rules of git do not fit a sync of files (`core/daemon/src/repository_removals.rs`):

- **Empty folders.** git takes a `.git` for no repository when `objects/` or
  `refs/` is missing next to `HEAD`. After `git gc` packed every branch, `refs/`
  has no file. So Vapor makes these two folders before the first `HEAD` goes up
  (`Provider::make_folder`), and here before `HEAD` comes down. When the cloud makes
  none, `HEAD` goes after 3 tries. A scan finds a copy
  that lacks one, when the `HEAD` is in the cloud. Neither folder goes because its
  last file left, but with the `HEAD` both do, and each other empty folder in the
  `.git` too.
- **Objects.** git throws an object away when nothing on its device names it. A
  ref that another device does not have can still name it here, and so can a file
  that is staged here. So an object that left the cloud stays on this device. Its
  row in the index stays too and says that it was sent, so nobody sends it back.
  When git here uses it again it renews its date, and then it goes up one more
  time. git on this device throws it away in its own time. When another device makes
  the same object again after that, it comes down as a new one. A report of the object
  that the row knows is no such case, and nothing comes down: the feed can name an
  upload of this device before its row is written. The id tells the two apart, and in a
  cloud folder on a disk the time and the tag together. A pack that lacks its
  `.pack` or its `.idx` goes: it left the cloud before both came down, git reads nothing
  of it, and `git gc` leaves it there for ever.
- **The data of a linked worktree** in `.git/worktrees/<name>` stays while this device
  can use the worktree. A work tree in the sync folder has to be there, and the data
  waits while the removal of that work tree is on its way. Vapor does not look at one
  outside of the sync folder, because it can be on a disk that is away: there the data
  stays on the device that made the worktree.
- **The whole project.** When somebody removes the project in the cloud, all of its
  `.git` goes here too, to the trash. The `HEAD` tells the two apart: an object
  waits while the removal of its `HEAD` is on its way, and goes after it.
- **Limit.** After a `git gc` on one device, the other ones keep the old packs until
  their own `git gc`. A new branch here that names an old commit whose objects only
  this device has does not send them again: git renews no date then.

### When the cloud has an old copy of a repository

An ignore rule of an older version hid parts of a `.git`, and another program can have put
an old copy of these parts into the cloud. No clock says that they are old, and a conflict
copy in `refs/` makes `git fetch`, `git gc`, and `git log --all` fail. So for such a copy
the state of a repository is one thing, and one place decides about it
(`core/daemon/src/repositories.rs`). The state is `HEAD`, the index, `packed-refs`, `refs/`
without the remotes, `logs/`, `worktrees/`, and the files with a name in capitals.

**When it starts.** A file of the state in the cloud never synced, no device of Vapor sent it
(its op-id says who did), and this device has another version of it. For a name it does not
matter whether it has a file of its own or is in `packed-refs`, on both sides, as long as that
`packed-refs` is of this device: it sent it, or packed the refs since the last sync. Then the
whole state of that repository waits for a worker. A file that this device lacks starts
nothing, except a `packed-refs` or a reflog next to a repository that this device sent. So a
repository that another program put into the cloud comes to a new device file by file, in each
order.

**What it is not for.** What another device of Vapor changed goes file by file, with a
conflict copy for each file that both changed (`docs/tasks/core.md`). When something of the
state came from another device since the last sync, or left the cloud, the worker takes its
hands off for 10 minutes, after a minute in which a file on its way could have looked like
that. So it does when the two states do not say what both get.

**When it comes to no end.** A worker can fail each time: a program holds a lock, a file
cannot be written, or a branch needs the name of a folder in which somebody put a file. An
empty folder with the name of a branch goes, as git does it. After 10 minutes the files that
wait count as blocked and name the repository, and the log has the reason. The wait ends when
the cause goes. Until then this device keeps its state: file by file, an old branch of the
cloud could take the name of the newer one. A cloud that gives no answer does not count:
nothing of the profile syncs then.

A worker reads both sides (`repository_work.rs`) and says what both get
(`repository_merge.rs`), by the content that the rows of the index say. No clock and no
order of arrival decides.

- **In doubt this device keeps its state**: its names, its `HEAD`, its index, and an open
  operation, of a linked worktree too. The index and the files of an open operation follow
  the `HEAD` next to them: where that one is as both sides had it last, and only such a file
  in the cloud is old, the one of the cloud comes (`docs/tasks/core.md`). After an amend or a rebase nothing says that the commit in the cloud is the
  older one, because git drops the lines of a reflog after some months. The commit of the
  cloud gets a ref. The cloud wins with evidence only: its commit has the one of this
  device in its history. For a branch that is checked out here, nothing may be staged or
  open, and the cloud has to have the whole work tree at that commit. A name that this
  device lacks comes.
- **Each name for itself.** A name is a branch, a tag, a ref of a tool, or the stash with its
  log. One that changed here since the last sync goes up. Where git keeps the name in
  `packed-refs` here, the file in the cloud leaves the cloud: it would hide the commit.
- **A ref to a commit that is nowhere never takes a name.** git fails over it. The worker
  waits until no object is on its way, for 2 minutes at least. When git here reads the
  objects of another repository too (`git clone --shared`), the commit counts as there
  after that. A name that only the cloud has stays there when it has a file of its own. A ref of an old copy that comes
  down alone waits the same way and does not land. It is asked again when its commit comes,
  or a pack, and at the next scan.
- **A reflog follows its ref**, and one that begins with all lines of the other one is the
  newer one. An old one replaces none. A reflog leaves a side only with its ref, when that
  one was there at the last sync. An old one that only the cloud has leaves the cloud next to
  a repository that this device sent, when its ref stands at another commit here or is
  nowhere. So does one that has no room next to the files here.
- **A cloud without `HEAD` has a part of a repository**: a first sync is on its way there. This
  device goes on with its state, and nothing that the cloud lacks counts as removed. Else
  the wait would hold the `HEAD` that ends it.
- **A new device has no state yet.** `HEAD` comes down last, so a repository without one is
  still on its way, and it waits for no decision.

Staged work is told from a `git status`, which writes the index too, by the entries of the
index against the tree of the last commit (`git_index.rs`). An index that has not each entry
(`core.splitIndex`, `index.sparse`) says it with the note of git about its whole tree. What
Vapor cannot read (a missing commit, a damaged index, more than 10,000 commits) is no
evidence. It reads loose objects and packs itself (`git_objects.rs`), and starts no git.

**What a fetch writes is no part of the state**: `refs/remotes/`, the reflogs of these
refs, and `FETCH_HEAD`. The next `git fetch` writes them again. So of an old copy the files
of this device stay and go up, with no copy and no ref. A commit that only such a name of
the old copy knew gets no new name. A ref that Vapor made to keep a commit is none of these.
The name of its remote says which one it is: `cloud`, or the one of this device. A remote of
the user with such a name counts like that too.

**What git writes about the copy in which it works** gets no conflict copy either, also when
another device of Vapor changed it: `info/refs`, and in `objects/info/` the files `packs`,
`commit-graph`, and `commit-graphs/commit-graph-chain`. The one of this device stays and
goes up. They say nothing that is not elsewhere in the `.git`, and git makes them again.

**First a name, then anything else.** Before a file of the state is replaced or removed, on
either side, each commit that nothing in the new state names or leads to gets a ref:
`refs/remotes/cloud/<name>` for one of the old copy. The refs with a file of their own come
before the new `packed-refs`, and the old files go after it.

**How it is carried out.** The decision is stored before the first step, and each step can run
again after a kill:

1. The state in the cloud comes into a folder in the `.git` whose name syncs nowhere,
   `packed-refs` last.
2. Vapor takes `index.lock`, `HEAD.lock`, and `packed-refs.lock`, of the linked worktrees
   too. A git command that holds one goes first. When this device keeps each of its files,
   nothing has to be written here, and Vapor takes no lock: it would fail a command of
   somebody who works. Then it looks a second time that nothing changed.
3. It looks at both sides one more time. When they changed, it begins again.
4. The commits that lose their name get their refs, and these go to the cloud.
5. The files of a work tree that gives way go to the trash as one folder. A side that did
   nothing has nothing to put there.
6. The refs come, then the rest, the index and then `HEAD` last.
7. The index gets a row for each file. The files of this device go up over those in the
   cloud with the usual guard. So does an upload that was under way at that moment and
   whose plan knows no row.

A stop of the daemon waits for the locks, and a start removes those of a killed run.

**Limits.** A commit that only a reflog names gets no ref. A branch that a user deleted while a
rule hid it comes back one time, when an old copy of it is in the cloud
(`docs/product/what-syncs.md`). A repository that keeps its refs in another form
(`reftable`) syncs file by file.

## Remote to local (bidirectional MVP)

1. Provider poll fetches remote changes on throttle-aware cadence: each
   5, 15, and 60 seconds in `Idle`, `Light`, and `Throttled`, and never
   in `Suspended`. While a change is near (for a minute after a poll
   that brought changes, or after a transfer of this device) the poll
   runs at the `Idle` cadence in every state, so a device in use does
   not see the next change of a working session a minute late. A feed
   that a watcher on this device feeds
   (`ProviderCapabilities::changes_feed_is_watched`) costs no request
   and is read each second in every state but `Suspended`. The
   filesystem provider's feed is such a watcher, on the cloud root; a
   directory that appears there (created, moved in) is reported as
   one change per file inside it, because a per-directory watcher
   (inotify) never reports what landed before its watch was attached
   and no watcher reports the contents of a moved tree. An event at
   or under a folder that a disk is mounted at is no change
   (§Directory and symlink semantics).
   This feed reports a file that was written when it stays the same:
   when its size and its modification time did not change for the
   quiet window that a file with no class gets on this device, 1
   second for a file written in one go (a file renamed into place
   too, as on this device) and 4 seconds for a file whose writes are
   spread over more than a second. A program can write a file for
   minutes, and a download of a file that is not complete fetches no
   version of it. Each poll looks at each file that waits, one stat
   each, so a file that a program never stops writing is never copied
   and costs that stat. A file that waits 60 seconds gets one INFO
   line in the log, and one more when it is reported (`vapor status`
   does not show it, `docs/tasks/core.md`). A removal waits the same
   window, as a removal on this device does, and also waits for a
   write that came with it or a second after it, one long window at
   most: the two halves of a rename reach the engine in one poll, also
   when two polls of the watcher split them, and that is how the
   engine pairs them. A folder that appears while the removal of a
   folder waits there is the same folder under another name when it
   has the device and the inode of that folder and the same first 16
   entries (a file with its size and modification time, a folder with
   its inode, the files that an OS writes by itself left out). The
   feed then reports one `Moved` change with both paths in place of
   the removal and the files of the new folder, and the engine
   renames the folder on this device in one step. The feed keeps one
   digest of these for each folder that a listing or the feed read,
   in memory only, so a folder renamed while no daemon ran, or one
   that it has no digest for, is worked file by file. A folder pairs
   only while each folder above it is still the folder that held it. A poll reads a
   bounded number of folders and names for the digests, and the feed
   keeps a bounded number of them (`core/providers/README.md`). A folder
   that goes as a whole, such as to the trash of another program, gives no
   event for what it held. When a folder is at its path again before the
   feed reports the removal, the feed asks the engine to walk that one
   folder, and the walk finds what is gone. It does so when an event says
   that something left the path, when a poll saw the path free, and when the
   digest is of a folder with another inode. A folder that only got a file
   asks for nothing. The watcher of a Mac says of a folder that leaves and
   comes back only that it was renamed. When that is the same folder with a
   file less, and it happens between two polls, the file waits for the next
   scan of everything.
   A path that cannot be read while it waits is reported as it is, and the
   engine looks at the object before it acts. A change that waits at a poll with no cursor is left to the
   scan that follows such a poll. A scan can still ask for the download
   of a file that changes: the provider refuses it while the file
   changes (`SourceChanged`, step 12 of §Local to remote), and the
   report of the file when it stays the same starts the download. A
   change that waits at a poll with no cursor is reported all the same
   when a download of it was refused.
   Google Drive does the opposite: a folder that gets another name or
   another place is one entry of its feed, and the entries that it can
   send for the files in it come before or after that one. For a
   folder or a file whose old place the provider knows, it sends one
   `Moved` change that names both places, and the engine renames the
   same entry on this device in one step (§A name or a place that the
   cloud changed). The provider knows the old place from what it
   listed in this run, and from the ids that the sync index stored: a
   start hands them back to it, so a rename that was made while no
   daemon ran is reported the same way. A look by path (the probe of
   a removal on this device) can find the object under its new name
   before the feed reports it. The look frees the path, and the
   provider keeps the old place until an entry moves it or ends it:
   the entry of the object, or the one of a folder above it. An object
   under a folder whose path another object holds now keeps no place,
   and a feed that starts again ends every place that a look kept.
   A file of a renamed folder reads at the old place until the folder
   moves, or until a lookup finds the folder at its new place (below).
   When no one
   place in the synced folder names the folder afterwards (it left the
   synced folder, or another folder has the name it got), the provider
   sends a `FolderMoved` change with each path of the folder, and the
   engine walks the folder at that path with what is under it. The
   walk finds what the change did: a folder under a new name that the
   index knows by its id, files under a new path, files that left.
   When the path can be another name of a folder that the index knows
   (the index has the id of the change at another path, this device
   has the name in another spelling, the page has a second spelling of
   it, or the change has no id), the walk first lists the folder that
   holds the path, one level. There it compares only the names that
   fold to the name of the path. It enters no other name, compares
   none, and forgets the row of none, so a name that the feed did not
   report is never read as removed. A deletion that it finds for the
   path follows the index, as in a whole walk. That mark is in memory:
   after a restart the walk goes without the first level, and the scan
   at start compares it. An entry for a folder that is where it was
   says nothing and costs no request when the engine has the folder
   there: this device made or moved it, an entry gave it to the
   engine, or the index had it at the start. An entry gives the folder
   to the engine only when the engine takes its page. A read from the
   same cursor again means that it did not: the provider forgets what
   that page gave, and the walks of that page are owed again. Every other such entry
   gets the walk, because a lookup, or a listing for another name in
   the folder above, can learn the place of a folder before its entry
   comes. What the cache holds under a folder that a lookup found at a
   new place goes along with it, so the entry of a file in it names
   the file where it is now, with no request. When another object
   holds the old place by then, nothing goes along: the cache cannot
   tell its objects from the ones of the folder. When the provider cannot read
   where a changed file or folder is (the cloud did not answer), it
   sends the change with the root as its path, and the engine walks
   everything: the feed does not report that entry again.
   A folder that the provider never saw gets the same change: another
   device made it, it moved into the synced folder from outside, it
   came back from the trash, or it was last seen before this daemon
   started. The feed may have no entry for what it holds. The provider
   keeps its place, so the entries of its files need no request to
   find their folder, and the echo of a folder that this device made
   says nothing. An object in a folder above the cloud root is outside,
   with no request.
   A folder that a later entry of the same page moves goes with that
   move: its walk is of the place that the cloud gives it at the end
   of the page, whatever this device makes of the move. A folder that
   goes to a name that an ignore rule hides gets no walk.
   With two folders of one name in one folder, the walk of a folder in
   the second one can follow a move of the first one when the provider
   trusted the old path or a request failed: its compare waits for the
   next whole-scope walk, and nothing is removed.
   A signal costs at most one listing of each folder. A folder gets no
   walk of its own when a walk lists it already: a walk from the queue
   above it that is due or under way, or the walk in memory, which
   still has the folder to list or asked for its listing after the
   page landed. A listing asked for before can read the cloud before
   the change. A listing that compares only some names of its folder
   (the holder pass, and the second look of a scan at the entries that
   it held) counts for those names only. A signal for the folder of
   the walk under way, which listed the folder before the change,
   walks that folder once more when the walk ends. Two signals for one
   name in one holder are one walk. A walk from the feed is due at
   once and starts in every throttle state but `Suspended`; its
   listings run on workers at the caps of the state, never on the tick
   thread.
   A watcher event is read at the next poll and is classified by what
   the folder holds then. An event of an object that is gone by then
   becomes a removal. Only a removal event carries the time of the
   removal: a create or a write that is read after the object went
   gets the time of the poll that found it gone, because the object
   was there at the time of that older event. A removal can still be
   older than the last sync of its path: somebody removed the file
   while it came down here, or there is a newer file with the name.
   Vapor then asks the cloud again when the row is a minute old. The
   file here goes only when it is still not there and nobody changed it
   here. The watcher
   can fold a write and the removal after it into one event, and then
   no later event carries the time of the removal.
2. Changes are mapped into durable intents with operation IDs. A change
   whose local-equivalent path matches the ignore rules is dropped here
   (counted as `ignored_changes`): ignore filtering is symmetric, so an
   ignored name never syncs in either direction. When the cloud removes
   a folder, a file in it that a rule hides stays on this device in
   `two-way`, also one that synced before the rule. The reconcile
   comparison walk applies the same rules to both the local and the
   remote side of every directory pair: an ignored name (`.DS_Store`,
   `node_modules/`) is never descended into, never uploaded, never
   downloaded, and can never manufacture a keep-both conflict copy.
   The sync index row of a name that a rule hides stays while the rule
   holds: when the rule goes, the row says which side changed in the
   meantime, so an edit made under the rule uploads and is not a
   conflict. The row gets a mark, and with it the row is evidence for no
   deletion, on either side: for the sync the file did not exist in that
   time. A file that is gone from this device comes back from the cloud,
   and one that is gone from the cloud stays here. The scan that follows
   the end of the rule takes the mark off a file that both sides have. A
   file that its listing of the cloud folder does not show loses the row,
   and goes up as a new file. Until that scan, a removal that the feed
   reports takes no file whose row has the mark, and no new file takes the
   cloud object of such a row by a move. When one side put a folder in the
   place of the file, or the other way round, the user is asked. A removal
   that comes under the rule marks the row itself, so it does not matter
   whether a scan came before the end of the rule. The ids of a hidden
   folder and of the folders in it go with the mark. The feed reports a
   removal of such a folder while nobody listens, and with the old id a file
   in it would wait for that report when the rule goes. A rule can hide one kind
   only: `build/` hides a folder, here or in the cloud, and the row of the
   file `build` stays evidence. Google Drive can hold both under one name,
   and its listing shows one of them. The other one did not leave the cloud
   then: the walk removes nothing and sends nothing under a name that the
   listing shows in part. The rows of files that a mounted disk covers get a
   mark too, and the row says that a disk made it. That mark says one thing
   only: a file that is gone from this device was not removed here. Nobody
   chose to leave such a file out, so the row stays evidence for a removal
   in the cloud: when the disk leaves, a removal or a rename that the cloud
   made in that time is made here. Where a rule hides the file too, the rule
   decides, also about one file in the folder under the disk. A limit:
   Google Drive can hide an object that nobody removed. When that is so at
   the end of the rule, the file goes up as a second object, and the first
   one stays in the trash of Drive.
3. Loop prevention filters self-originated writes.
4. Apply pipeline writes local changes and records conflict outcomes. A
   deletion leaves no tombstone: the sync index row of the path is the
   evidence, and it goes when the deletion is applied.
   A deletion that the cloud reports is carried out on this device
   only when the cloud is quiet. The removal of a folder with all that
   it holds is not one step: the files go one after the other, and the
   marker and the folder go last. Until then each look at the cloud
   root finds the folder that the profile adopted, and each file reads
   as a file that was deleted from it. So the removal on this device
   waits while the deletion is younger than
   `CLOUD_REMOVAL_SETTLE_SECONDS` (3), while the changes feed reported
   a removal in the last 3 seconds, and while the feed has more to
   hand over. A removal of a name that an ignore rule hides counts,
   and so does the first poll after a start, after a cursor that
   expired, after a history that was dropped, and after a time when
   the feed was not read (a pause, a hold, `Suspended`), because what
   the cloud did before that poll is not known. A deletion that this
   daemon made in the cloud does not count. The wait is checked
   before the cloud is asked about the path, again when the answer is
   back, and before a `pull-only` mirror removes a file whose download
   found no object. Each such removal also reads the identity of the
   cloud root (§Root identity). When the cloud is quiet, a root that
   was on its way out is gone, that read says so, and the profile
   holds with every file in place.
   The 3 seconds come from how often a feed is read. A watched feed
   is read each second, so the quiet holds three reads with no
   removal in them. A feed that is a network call is read each 5
   seconds at best, and a quiet of 3 seconds by itself would be no
   read at all. After a removal the engine therefore reads the feed
   one more time when the quiet is over, ahead of its cadence, and
   the deletion waits for that answer. A watched feed owes that read
   too: a read that started before the end of the quiet can lack what
   the cloud did at its end, and a cloud folder on a disk reports a
   write only after a quiet window of its own. There the read is
   local and takes milliseconds. A read that fails is no answer: the
   deletion waits for the next read, which comes at the cadence. The
   read is timed from the removal
   and not from the cadence, so the rule gives the same with polls
   that are 15 or 60 seconds apart. On a network feed it costs one
   request for each burst of removals, and one after the first poll
   of a start. A cloud deletion reaches this device about 3 seconds
   later than without the wait.
   The wait has an end. `CLOUD_REMOVAL_SETTLE_MAX_SECONDS` (60) after
   the latest of the time of the change, the time this run of the
   daemon took it from the feed, and the time the profile last
   started to sync (its start, or the end of a time when the feed was
   not read), the removal goes on with the look of that moment: a
   cloud that never stops removing slows a deletion and does not stop
   it. The time of the change alone would not do, because a feed that
   was not read for a while hands over removals that are older than
   the wait. A poll that is still out, also one of an earlier runtime
   of the profile, is a read that has not answered: the wait goes on
   counting, so a poll that never answers holds no removal for ever.
   A deletion that waits spends no try. `vapor diagnostics` shows it
   with `waits for the cloud to stop removing`, and it never counts as
   blocked.
   The rule has two limits. A remover that pauses for more than 3
   seconds between two files of a root that it removes, and the
   removal of a root that takes more than 60 seconds, read as
   deletions in a root that stays, and the files that the cloud
   removed until then leave this device. They go to the trash of this
   device (step 5), which keeps them for the retention window, or
   until a download needs their room.
   The answer of the cloud about a path is as old as the question. A
   removal on this device compares the time of the question with the
   sync index. When a row at or under the path was written after the
   cloud was asked (an upload of this device that completed, a file
   that was moved in), the cloud holds content that the answer does
   not show, and the cloud is asked again. A `pull-only` mirror that
   removes a whole folder asks the cloud for that folder first, with
   one request: a folder that the cloud holds again is compared file
   by file and is not removed.
   A cloud can hide an object that no one removed. Google Drive puts
   what a trashed folder holds in the trash some seconds after the
   folder, and the mark can stay on a file that a move took out of
   that folder first. So the question about the path is
   `look_for_removal`, which finds such an object under a chain of
   live folders (`provider-onboarding.md`, the trait table). It also asks
   where the object of the row is before it answers that nothing is there
   (§Two objects of one name in the cloud). An object
   that no one removed is not deleted on this device. In `two-way`
   the removal takes the file out of the trash, and the local file
   stays. A marked folder stays in the trash, and the removal waits
   and looks again. In `pull-only` the removal does nothing and writes
   nothing in the cloud; a mirror asks this for each file that it
   removes, not only for a folder, and before each download: a
   download that finds no object removes the file here. A mirror
   removal that finds a file at the path keeps the file here and
   queues its download, which compares the two. An upload of a path
   that has an index row asks the same question, so an edit goes to
   the object that was hidden and makes no second object.
5. A file Vapor removes on this device (a deletion that arrived from the
   cloud in `two-way`, a mirror removal in `pull-only`) is never
   unlinked: it goes to the profile's managed trash under
   `vapor_dir/trash/<profile>/<entry>/` with a `meta.json` naming the
   original path, the time, and the reason (a file that is itself
   named `meta.json` is kept as `meta.json~payload`), or to the user's own trash
   when `trash.useSystem` is set and the platform `TrashBin`
   accepts it. A sync root on another volume (an external drive) has
   a second location on that volume,
   `<volume root>/.vapor/volume-trash/<install>/<profile>/`, so the
   discard is a rename on that volume and never a copy onto this one;
   both locations are listed, restored from, and purged together.
   `<install>` is 16 hex digits of a hash of the `deviceId` of
   `vapor.json`, so two installs that share a volume (two devices that
   share a disk, a dev checkout and the real install) never share a
   folder, also with the same profile ids. An
   install whose `vapor.json` holds no `deviceId` (the file could not
   be written) keeps no location on another volume, and a discard
   there is a copy: an id of one run only would leave a folder that no
   later run reads. When the `deviceId` changes, the folder of the old
   id stays, and nothing lists or purges it; `vapor config set
   deviceId` names it. A
   directory named `.vapor` is invisible to sync at any depth with
   everything under it (the path filter, the reconcile walk, and the
   filesystem provider's listings and feed all agree), so the volume
   trash inside a sync root that is a whole drive, a runtime directory
   inside a sync root, or a dev checkout's `./.vapor` with its logs and
   sandboxes never becomes an intent; `.vaporignore` is a different
   name and syncs. A volume that refuses the directory falls back to
   the home location at the cost of a copy. The daemon log says it with
   one WARNING for each volume in a run, and at DEBUG for each later
   discard there. A second user of the device meets this on a volume
   where the first one has a location: `<volume root>/.vapor` and
   `volume-trash` are open to the user who made them only
   (`docs/tasks/core.md`). When the original cannot be
   removed after that copy, the copy stays in the trash as the one
   complete version, the discard counts as failed, and what is left of
   the original gets an entry of its own on the next try.
   `vapor trash list|restore|empty` work with or without a daemon; a
   restored file lands in the sync root and syncs like any write. The
   daemon purges entries older than `trash.retentionDays` (7 by
   default) at startup and every half hour, on a worker, for every
   profile directory on disk in the runtime directory, and for every
   one in the folder of this install on the volume of each local
   folder that the configuration names: the trash of a profile that
   does not run (disabled, removed, suspended) ages out too, once a
   runtime of it that still ends has ended. A profile that runs purges
   its own directory at home and on the volume of its local folder. Its
   directory on a volume that its local folder left is purged as the
   one of a profile that does not run, while another local folder of
   the configuration is on that volume. The three commands read the same
   directories as the purge (`profile_trash_folders`), and the directory
   at home of a profile of the configuration also when it is a link,
   which the runtime follows, so the daemon
   purges nothing that `vapor trash list` does not show. The
   folders of other installs on that volume are never read. The trash
   on a volume that no local folder of the configuration is on (the
   profile left the configuration, or its local folder moved to another
   disk) is not reached and stays past the retention. A download that finds its volume full takes the oldest
   days of the trash on that volume first (§Room on this device). An entry is written
   `meta.json` first, so a crash between the two steps leaves an entry
   with no payload, which the listing hides and the purge removes after
   one hour. Each entry has a lock file next to its folder
   (`<entry>.lock`), held by its discard, a restore, an empty, the
   purge, and a take of room, so `vapor trash` and the daemon never
   act on one entry at once: a restore of an entry that another
   process holds fails and says to try again, and an empty, the purge,
   and a take pass over it. A removal (an empty, the purge, a take of
   room, and the end of a restore) first claims its entry: one rename
   gives the folder the name `<entry>.removing-<ms>`, with the time of
   the claim, and only then is anything in it removed. A restore
   before the claim took the item out, and a restore after it finds no
   entry, so a removal never reaches an item that a restore put back.
   A claim that fails leaves the entry for the next round. Windows
   refuses to rename a folder while a handle under it is open, so
   there an entry stays while any process holds a file or a folder of
   it open (a restore with no lock that copies, an indexer, an
   antivirus), and each round writes one WARNING until the handle
   closes. A removal holds its entry until its walk ends, also when the walk stops and
   gives the entry its name back. What a removal that stopped part way
   left is listed by nothing. An empty and the purge remove it once
   its claim is an hour old and no removal holds the entry, after one
   rename to a claim of their own, so one walk at a time runs in a
   folder. A link at the place of an entry, and a metadata file that
   names a path in place of an item name, name no item, and nothing
   out of the trash is moved or removed for them. A discard that
   copies an item into the trash names it in its entry only when the
   copy is whole, and a restore that copies an item out checks after
   the copy that the item is still in its entry. A volume that takes
   no file locks (a network volume with no lock service) works with no
   lock, and so does a removal or a restore of an entry with no lock
   file on a volume too full to make one: a take of room must free
   that volume. A discard on such a full volume fails, and the item
   stays at its path. With no lock, the claim, the whole item, and the
   check after a copy keep the actions apart: no file is lost that no
   action asked to remove, and two restores of one entry leave one
   copy next to the other at most. Each restore that copies stages
   under a name of its own, and the reconcile walk removes a staging
   folder that a stopped restore left once it is 24 hours old. This
   holds while a removal with no lock takes less than an hour by the
   clock of the device; a clock that steps forward, or a lock file
   that a hold with no lock removed, can let a cleaner walk next to
   it. A restore never replaces what is at
   the path: the item lands at its path only while the path is free,
   and next to it otherwise. `vapor trash empty` asks before it
   removes anything, or takes `--yes`. It removes the entries of the
   list that the question counts: an item that the daemon discards
   while the user reads the question stays. `trash.enabled: false`
   unlinks.
   What Vapor removes in the cloud goes to a trash too: Google Drive
   moves it to its own, and the filesystem provider moves it to the
   trash of the cloud folder (`.vapor/cloud-trash`, §Sync modes). The
   daemon purges the days of that trash that are past
   `trash.retentionDays` on the same cadence, on a worker. The
   runtime of a profile asks its provider (`purge_trash`), also for a
   paused profile and one held behind a question, once its cloud root
   is taken and while it holds it: not while it asks about the root.
   A `pull-only` profile, with or without a runtime, does not purge
   that trash, because it deletes nothing in the cloud: a device that
   can put a file there purges it by its own `trash.retentionDays`.
   The provider purges only while the marker of the folder at the
   path holds the identity that it took the root with, one day at a
   time under the lock that a take of room holds, so a take waits for
   the removal of one day at most. A root that the provider took with
   no identity keeps its whole trash. A day that holds a disk mounted
   in it stays, also past the retention: what is on the disk is not
   Vapor's, and the removal of a day never enters a disk, also one
   mounted while it runs. For a disk profile with no runtime
   (disabled, suspended, or waiting for its local folder), the daemon
   purges the trash of its cloud folder only when that folder is the
   cloud root that the profile adopted: its marker holds the identity
   in the state database of the profile. A profile whose runtime
   still ends waits for that end. A profile with no database or no
   adopted cloud root, a root adopted with no identity, another
   identity in the marker, and a database or a marker that cannot be
   read keep the whole trash. A file whose deletion is still compared
   is in no day: it is in the comparing area of the trash (§The end
   of a compared deletion), which no purge, no take of room, and no
   `vapor trash` command reads, on any device and in any profile on
   that cloud folder. An upload that finds the volume of the cloud
   folder full takes the oldest days of that trash first (§Room in a
   cloud folder on a disk).
   `vapor trash list|restore|empty` cover the trash of a cloud folder
   on a disk too, for each disk profile in `vapor.json`, enabled or
   not, whose folder is the cloud root it adopted with an identity.
   Each entry has its
   place (`location`: `device` or `cloud`). The id of a cloud entry is
   its path in the trash (`2026-12-06/docs/a.txt`), its time the start
   of its UTC day. A restore and an empty act on the files of that
   trash themselves, for a profile that the daemon runs and for one
   that it does not: a file in a day is in the trash for good, and the
   daemon touches it only in the purge and in a take of room. They
   list the files of the trash first and act only on the listed
   files, so a file that comes later is not in the list. Right before
   a restore or an empty restores or removes a file, it checks that
   the path still names the file that it read, and leaves another file
   there. A file is known by its node on the volume, its size, and its
   modification time, as the list read them. The node alone does not
   name a file: ext4 gives the node of a removed file to the next one
   made. A new file at the path with the same node, size, and time is
   not told apart. Windows gives no node, and there the size and the
   time decide.
   The mode of the profile says what this device may do with its
   trash. In `pull-only` the cloud decides what the device has: a
   restore of an item of either place refuses with the code
   `trash-pull-only` and changes nothing, `empty --location cloud`
   refuses with it too, and a plain `empty` passes over the trash of
   the cloud folder and names it in `passedOver`. In `push-only` an
   item of the trash of the cloud folder comes back to the local
   folder, as a copy, and the mirror sends it: back in the cloud folder
   alone, the mirror would remove it again. The copy and its name are
   durable before the file leaves the trash, with one flush of the
   drive for the copy and one for its name, so a loss of power loses
   neither; on Windows the name has no flush of its own. A file that
   cannot leave the trash takes its copy away again, so no second
   restore makes a second copy. A file that left the trash before the
   copy was whole leaves no copy, and the restore answers `trash-gone`.
   A file that an empty, a purge, or another restore takes after that
   leaves the copy: it can be the last one. With no local folder, the
   restore refuses. `list` gives each item its `restoresTo`, the path
   that a restore puts it at while that path is free, or its
   `refusal`, and each place its `refusal`, so a surface needs no rule
   of its own. A profile in `pull-only` restores nothing, wherever the
   path of the item is. Otherwise nothing mirrors the path of an item
   of this device that is not in the local folder of its profile now
   (a profile that left `vapor.json`, or one that moved its folder): it
   goes back to its path, except into the local folder of a
   `pull-only` profile, as `vapor.json` names it or with its links
   resolved. With a `vapor.json` that cannot be used, the daemon syncs
   nothing and the mode of no profile is known: a restore of any item
   and `empty --location cloud` refuse with `configuration-unreadable`
   before they look for anything, and the trash of this device can
   still be emptied.
   A file on a disk mounted in the trash is neither listed, restored,
   nor removed: a walk of the trash never enters a disk. The command
   holds no lock of the daemon. A take of room or the purge that
   finds a day gone counts nothing for it. A restore that moves a file
   out of a day after a take counted that day makes the take give
   less room than it counted, and the upload then waits as it does on
   a full volume. A restored file comes back at its path, or next to
   it when the path is taken, with no op-id, and syncs as a file that
   is new in the cloud: a daemon that runs the profile brings it to
   this device as a change of the cloud. In `push-only` it comes to
   the same path in the local folder, or next to it, and syncs as a
   file that is new on this device. A restore makes no folder on
   a disk mounted in the cloud folder: the file stays in the trash.
   `empty` asks once for this device and once for each cloud folder.
   `list` names each place that it could not read, with the reason,
   next to what it read. A cloud folder that is not there, or that has
   no marker, is `away`: on Linux, a disk that is not mounted can
   leave the empty folder of its mount point. The local folder of a
   profile follows the same rule, because the trash on its own disk
   goes with it: while the disk is away, the path looks like a folder
   of the disk of the runtime directory, and nothing else tells that a
   trash is missing. So a local folder that was removed from the disk
   of the runtime directory gives the row too. A trash folder that is
   a link to a folder that is not there is `away` as well. A folder
   whose marker holds another identity is another root, and is not
   named. Vapor cannot look for the trash of the profile then, so a
   refused restore does not say that the item is gone.
   A database, a marker, a volume, a folder of a trash, or an item in
   it is `unreadable` when the system refuses the read. So is a file
   of a cloud folder's trash whose name no list can show (it is not
   text, or it has a `\` in it). `empty` leaves such a file, and the
   purge removes it with its day.
   Each profile and place that holds an item has a mark: a hash of the
   ids of the items on this device, and of the path, the node, the
   size, and the modification time of each file in a cloud folder. The
   number of the volume is no part of it, because a disk can get
   another one each time that it is connected. Neither is the node of
   an empty file, which macOS makes up on exFAT and FAT32. With
   `--mark`, `empty` reads the place one time, compares the mark of
   that read, and removes the items of that read only. So no item that
   came after the list of the caller can go.
   The trash of Google Drive is not in reach: `vapor trash` covers the
   trash of this device only for a Google Drive profile.

## Room on this device

A disk that is almost full has one effect on sync: a download waits
when the volume of the local folder cannot hold it. Everything else
goes on at the normal pace.

1. Before a download makes its staging file, its worker reads the
   room of the volume that will hold the file: the nearest folder of
   the file that exists, which is on the volume of the local folder
   (`VolumeSpace`, `platform-abstractions.md`). The tick thread never
   makes the read.
2. The download needs the size of its payload plus a reserve: 1 GiB,
   or 5% of a smaller volume. The payload goes next to the file that it
   replaces, and that file gives its room back only when the payload
   lands over it, so it does not lower the need. The reserve keeps
   room for the OS and the other programs on that volume. A download
   whose size is not known needs the reserve only.
3. The downloads of one moment share the room. Each one holds a claim
   on the bytes that it still has to write, and a new one fits only
   beside them. The claims of every profile of the daemon count
   together on each volume, so two profiles on one volume never take
   the reserve together, and a claim on another volume counts for
   none of them. A folder whose volume the system cannot say can be on
   any volume: its claim counts on each one, and each claim counts for
   it. The room is read with no lock held, so a volume whose server is
   away makes one download wait and not all. A reading can be older
   than the bytes that the other downloads wrote while it was taken, so
   a new one fits only when it also fits beside those bytes. When they
   alone say that it does not fit, the room is read again, 3 times in
   all (`DEVICE_ROOM_READS`), and then the download waits.
4. A download that does not fit waits. No try is spent, its work
   permit goes back, and the next downloads go on. Its queue row
   records the wait (`waits for room on this device: …`). A wait is no
   failure, so the row keeps that mark when it goes back to the queue
   without a start (another transfer of the same path, no free permit).
   One row of a path waits for room, never two. A row in work takes no
   event, so a new version of the file that comes while the download
   runs queues a second row. When the first finds no room, it ends and
   the second carries the file as it is now. An upload that finds the
   cloud full does the same, and the second row also carries its wait
   for room, so the status says that uploads wait until one of them
   lands. An upload and a rename of a path (an editor that saves by a
   rename over the file) both send the file at the path, so either
   row carries the other.
5. A write of the payload can find no room though the read said that
   it fits (`DeviceFull`): another program took the room during the
   transfer, a quota holds the folder, or the payload had no known
   size. The staged payload is removed, and the download waits with no
   try spent (`found no room on this device as it wrote: (<n>) …`).
   The next read can say the same, so no read ends this wait. It
   doubles from 15 seconds up to 15 minutes, and a scan or an event of
   the path, or a request for a sync, makes the download due at once.
6. A download that the throttle holds keeps its work permit and its
   room. A transfer handed back at a checkpoint keeps its claim on the
   bytes that it still has to write, and a payload that waits for the
   read of the file that it replaces is on the volume already. So a
   held download never loses its place to one that starts later. A
   download that waits for room holds no permit, no claim, and no
   staged payload, so the two waits never apply to one download at the
   same moment.
7. The status says it: run state `error`, reason
   `downloads wait: <path> needs <size> on this device; <free> is
   free, and <reserve> stays free`. `vapor diagnostics` gives the
   reason on each waiting item. A waiting download is not a blocked
   file. The start of the wait logs one WARNING and one `device-full`
   timeline entry. A wait that needs nothing of the user does none of
   this: when the trash gives the room once the other downloads end,
   the reason says so in the place of the free room, and the run state
   stays `running`. A download that needs the user comes first in the
   status. Each look at the room follows a wait that changed from one
   kind to the other.
8. While a download that did not fit waits, a worker reads the room of
   the local folder at each check of the roots, each 15 seconds. A
   local folder that is gone reads no room: the volume of a folder
   above it is another one. When the room holds the smallest waiting
   payload, every download that did not fit is due at once and checks
   again. A request for a sync (`vapor reconcile`, the app's Sync Now)
   makes every waiting download due. With no read that ends it, a
   download that did not fit tries again after 15 minutes. The wait
   ends when the last waiting download starts: one INFO line and one
   `device-full` entry say so, and the run state is `running` again.
   A download that starts and still finds no room starts a new wait.
9. A daemon that starts reads the wait from the queue rows, says it
   in the status, and lets every waiting download try once.

The room is what a write gets now. Finder can show more, because it
counts space that macOS frees later: purgeable caches, local
snapshots, and files that iCloud can remove. A file system that gives a
file its blocks only when the data goes to the disk can show, for a
moment, more room than there is: it does not count yet what a download
wrote and did not flush. The reserve holds that.

A download that does not fit takes room from Vapor's trash on its
volume first: the trash of every profile in the trash folder of the
runtime directory, and the trash of every profile in the folder of
this install in the trash on the volume of the local folder, never
the folder of another install.
Whole days go, by the UTC day of each discard, oldest first, and only
the fewest that make the download fit with its reserve. When all of
them together do not make it fit, nothing goes and the download waits.
The reading of the disk alone says how many days go: the size and the
reserve, less the free bytes. What the other downloads still have to
write can only make the download wait. A claim can be larger than what
comes, and the bytes of a step that runs count on the disk and in the
claim. So days go only when the download then starts at once, also
beside the others. When the days would not be enough for that, and the
whole trash is, the download waits until the others end. So a long line
of large files on a full disk comes down more slowly, and the trash
keeps its days as long as it can.
An entry that a discard of the daemon still fills does not count, nor
does an entry with no item whose folder changed in the last hour, so a
discard that runs keeps its entry; a link in the trash is not
followed. The purge passes over an entry that a discard fills too.
One download at a time takes from the trash, on its worker, so two
never remove days for one shortfall. One INFO line
and one `trash-room` timeline entry say how many days and bytes went.
The read of the room while a download waits counts what the trash can
give, and that count holds for 5 minutes
(`TRASH_ROOM_RECOUNT_SECONDS`); a take forgets it. When the download
still does not fit after a take that could remove nothing, or after
which the volume got back less than half of the room that the take was
for, as when a local snapshot of APFS keeps the blocks of the removed
files, the trash of that volume gives no room for 24 hours
(`TRASH_ROOM_PAUSE_SECONDS`), and an INFO line says so. A take whose
room came back, and that another download used first, starts no such
pause: what the downloads wrote meanwhile counts as room that came, and
their claims do not count. One gap is left under such a snapshot: a
step of up to 8 MiB of another download that ends during the take can
look like room that came, when the take was for less than about two
times that step. Then no pause starts, and a later look can take one
more day. A take that could remove nothing says that instead of days and
bytes. The trash of the OS (`trash.useSystem`) is never touched.

## Room in a cloud folder on a disk

An upload to a cloud folder on a disk (the `filesystem` provider)
reads the room of the volume of the cloud folder before it writes a
byte, on the worker of the upload. When the file does not fit, the
oldest days of the trash of that cloud folder (`.vapor/cloud-trash`)
give their room first: whole UTC days, oldest first, the fewest that
make the file fit. A file whose deletion is still compared is in no
day (§The end of a compared deletion), so a take never counts or
removes it. A day that holds a disk mounted in it stays and counts
for nothing: the disk is not Vapor's, and a take never enters a
disk, also one mounted while it runs. One upload at a time takes
from the trash, and the purge of a day waits for a take. A take
reads the marker of the folder at the path of the root first, under
its lock: a folder that took the place of the root between two checks of
the root, and a root that the provider took with no identity, give
nothing, and the upload fails as `CloudRootUnavailable`, so the engine
checks the root at once.

The uploads of one moment share the room. Each one holds a claim on
the bytes that it still has to write, until it ends, and a new upload
fits only beside all of them: two uploads never count the room of one
take. The claims are those of the uploads of the profile. Another
profile or another program that writes on the volume is not counted,
and a write that finds no room is the guard. An upload makes the checks
that read no content before it takes anything: an upload whose source
is gone, or whose path must be free and holds a file, takes no room.
The hash of a target that must hold a given version is compared in
the steps of the upload, after the take. When it differs, the engine
still sends this version, as a conflict copy of the same size, so the
room is used; the take is lost only when another device sent the same
bytes. A take compares the room before and after it, not the free
bytes, because what the other uploads write meanwhile lowers both.

When the other days together do not make the file fit, nothing goes,
and the upload fails with `StorageFull` before it writes: it waits as
an upload that the cloud has no room for (§What stops a whole
profile), with no staged file left on the volume. Before this check,
such an upload wrote until the volume was full and then failed. A file
whose size cannot be read gets no check, and neither does a volume
whose room cannot be read: a write that finds no room is the guard.
A link at `.vapor` or at `.vapor/cloud-trash` is not followed, and a
disk mounted at either puts the trash on that disk, which is not
Vapor's: the take, the purge, and `vapor trash` see no trash there.

One INFO line and one `trash-room` timeline entry say how many days
and bytes went ("The trash of the cloud folder gave its oldest day
(24.0 MiB) to make room for an upload"). When the file still does not
fit after a take that could remove nothing, or after which the volume
got back less than half of the room that the take was for, as under a
snapshot, the trash of that cloud folder gives no room for 24 hours
(`TRASH_ROOM_PAUSE_SECONDS`), and an INFO line says so. A take whose
room came back, and that another writer used first, starts no such
pause. A take that could remove nothing says that instead ("The
trash of the cloud folder could not give its oldest days to make room
for an upload"). A Google Drive profile has no such take: Google Drive keeps its
trash, and Vapor never empties it.

## Sync modes (directionality)

`syncMode` selects which direction changes may flow. Full design (semantics,
safety, config surface, rollout order) lives in `sync-modes.md`; the pipeline
touch-points are:

- **`two-way`** (default), both the local→remote and remote→local pipelines
  above run; divergence resolves by the keep-both conflict policy below.
- **`pull-only`** (cloud → local, strict mirror): the local→remote pipeline
  is gated off: local watcher events do not produce upload/remote-delete/
  remote-rename intents. The remote→local apply and reconcile actively make
  local match cloud, including reverting local edits to the cloud canonical
  and removing local-only files. Cloud is the source of truth; no keep-both.
  A change that this device reports at a file asks for a download, and the
  download compares first. When the cloud object and the file here both
  hold what the index row last saw, nothing comes down, and the row takes
  the times that changed. When the stat of the cloud object has a hash,
  the size and that hash decide, so a cloud edit that keeps the size and
  the time comes down; with no hash in the stat, the quick check of the
  row decides. The file here passes the quick check, or has the
  size of the row and a new time, and a worker reads its hash, up to one
  hash step (8 MiB); a larger file downloads. While the throttle holds
  reads, the download waits for one. An edit here that keeps the size and
  the time of the file is not undone, by an event or by a scan.
- **`push-only`** (local → cloud, strict mirror): the remote→local pipeline
  is gated off: nothing is written, deleted, or reverted locally. The
  local→remote apply and reconcile make cloud match local, including
  overwriting divergent remote files and removing cloud-only files. Local is
  the source of truth; no keep-both. An upload sends only what the cloud
  does not hold: the planner reads the cloud object with one stat. The
  stat's hash, or an index row whose tag, size, and time the object
  still has, says what the object holds; with no row, or a tag that is
  not the row's, the probe reads the hash of the object. Here an object
  with no tag has the tag of a row that recorded none, so the hash of a
  file that the cloud held before the mirror reached it is read once,
  not at every look: the row of the upload that sent nothing records
  no tag, and the size and the time of the object. The upload gate
  sends the file when its hash differs, and when the content of the
  object is not known: an object that kept the row's tag with another
  size or time (a `touch` in the cloud folder) is sent over. The
  overwrite has no guard, and a deletion reads no hash: the mirror
  removes the object whatever it holds. An object that is absent gets
  the guard of a fresh create, so a file renamed on this device is one
  move of its cloud object, as in `two-way`.

The mode is a property of the sync scope / profile, so every operation
(upload, download, delete, rename, revert) flows through the same gate, no
operation bypasses it. `self_write_cache` is orthogonal and stays active in
every mode. One-way modes are strict-mirror and can delete/overwrite the
subordinate side, so they are opt-in per profile with the safety
requirements in `sync-modes.md §Safety`. `syncMode` is per-profile and
categorical (the top-level value is the default; each profile may override
outright, not MIN-lowering), so one device can run several `pull-only`
mirror profiles alongside a `two-way` profile.

## User resource budgets

User-configurable daemon-process ceilings (`resourceLimits.cpuPercent`, `memoryPercent`, `bandwidthPercent`) and an optional dynamic headroom expansion (`idleBoost`) layer on top of the internal throttle controller. Each ceiling is a measured limit: the daemon reads what it uses and what the link carries, and it never assumes a number.

Resolution and enforcement sequence on every tick:

1. At each read of the configuration (start and every reload), resolve effective ceilings by taking the MIN of the global values and each enabled profile's override; a profile entry that the daemon skips for its id counts for nothing; any enabled profile with `idleBoost.enabled = false` disables boost daemon-wide. Profile overrides can only *lower* effective ceilings relative to global values. The merge is one pure function (`LimitsInEffect::of` in `core/daemon/src/resource_budget.rs`) that also keeps where each value comes from; the daemon logs what it adjusted, and `vapor profiles list --json` gives the result under `inEffect` (`docs/product/configuration.md`).
2. Sample device-level CPU, memory, and network utilization plus user-idle duration at the same 1s cadence as the throttle controller.
3. Run the idle-boost state machine. Boost reads the state of the host: the throttle state of every input except the daemon's own CPU, held through the same dwell. The daemon's own CPU is left out because boost is what lets it go higher: on an idle device, a daemon that is `Throttled` for its own CPU keeps its boost and holds to the boosted ceiling. Boost engages only when: the state of the host is `Idle`, user has been idle for at least `minIdleSeconds`, and non-Vapor utilization is at or below each `headroom*Percent`. Effective ceilings linearly ramp from `resourceLimits.*Percent` toward `idleBoost.*Percent` over `rampUpSeconds`; any condition break ramps back down over `rampDownSeconds` (bounded to `<= rampUpSeconds` so activity resumption is non-invasive).
4. Publish effective ceilings and reason codes to the workgate, the bandwidth shaper, and the memory-reactive caches:
   - **Small transfers.** A transfer of 256 KiB at most, and a deletion in the cloud, costs its commit and not its bytes. On a provider whose commit is one flush of a drive that the transfers of a moment share (`small_transfers_share_a_commit`: the `filesystem` provider), such transfers have a lane of their own next to the transfer slots: five for each slot of the throttle state, in each direction, so `Throttled` has the narrowest lane and `Suspended` none. The idle boost and a first sync at full speed widen the slots and not this lane: a wider one costs memory and brings no time. The CPU regulator takes the same share of both. A flush that carries more files is fewer flushes for the same work. The planner and the hash stage have lanes of the same width next to their places, on the same providers. A probe that reads no content, such as the look for a new file, plans in the lane of probes. A probe that reads content trades its place in the lane for a planner place before it goes. While no planner place is free, it waits in its place in the lane, so the waits are as many as the lane is wide. A plan takes a place in the lane first, so the planner places stay free for such probes and for a reconcile. A planner place that comes free goes to a scan first, then to the probes that wait, oldest intent first; no new plan takes one while a probe waits. The hash of a file of 256 KiB at most runs in the lane of hashes and takes no read token. On a provider whose requests count against a rate limit of the account (`paced_small_lanes`: Google Drive), the small transfers and the probes that plan them have lanes too, and each profile sets their width from the answers of the cloud. A lane starts at the slots of the throttle state, so a profile starts as it would with no lane. Each job that sends requests and ends while the account has had no rate-limit answer widens it by one place. A moment with rate-limit answers halves the width, one time, and never below the slots. The answers to all jobs that were under way at the first one are one moment, whenever they come: each job takes the count of the moments along when it begins, and only one that began later starts another moment. An upload sends more than one request, so the count at each request would halve the lanes again for the same jobs. An upload that waited for bandwidth goes on as a new job. A job of minutes can be refused after a later moment began, and that refusal starts none; its next try does. After the first moment the lane grows by one place for each four rounds of transfers as many as its width. A probe and a refused transfer do not count there, because a cloud can take probes and refuse transfers. So the lane stays near the width that the cloud took, and still finds out when the cloud takes more. The daemon logs each halving of a lane in use at INFO with the width, the floor, and the cap, and `vapor status --json` shows the width of each profile (`smallLanes`). The lane of a provider that shares a commit bounds it: the slots and five places for each slot, six times the slots in all. That bound is a ceiling of the engine and no measure of the cloud. Google documents a limit of 325,000 quota units a minute for each user of a Cloud project (https://developers.google.com/workspace/drive/api/guides/limits, read on 2026-12-07). Every device of the user signs in with the same client of Vapor, so each device counts against that one limit, and a daemon cannot see what the others send. The width therefore follows the answers and never a figure. The answers are those of the account: two profiles on one account read one count. A lower throttle state cuts the width to what that state allows at once, and a higher one keeps it. The hash of a small file on such a provider runs in a hash slot, because it sends no request. An upload into a folder that the provider does not know (`knows_the_folder_of`) looks for the folder first, and makes it when there is none. While it does, each other upload into that folder waits with no place in a lane, and the next planned files take the places. So the folders of a new tree are made next to each other, also where the files of one folder would fill every lane. A folder with as many files as the engine plans at one time (24 with a user at the device, and more while a first sync runs at full speed) holds each of these plans until it is there. The wait ends when that upload has the folder or its request ends in any way. After 5 seconds a second upload looks for the folder too, so a request that hangs holds a folder that is there for 5 seconds. A request that hangs while it makes the folder holds the files of that folder until it ends, two minutes at most, and two lanes. It costs no attempt, and the reason in `vapor diagnostics` says that another upload looks for the folder. The lanes are closed while `resourceLimits.concurrentTransfers` is set, which counts every transfer, and during a slowdown (§One refusal and many).
   - **CPU.** While the daemon's own measured CPU is above the ceiling, each sample cuts the widest concurrency cap to the share of it that the ceiling allows, and takes one worker at least, down to one: at twice the ceiling, half the workers go in one sample. A wide tier, such as the `Idle` tier under idle boost, is then back under its ceiling in one or two samples. A device that is full hides how far over the ceiling the work is: the reading cannot pass 100%, so the cut can only halve the cap at least each sample, and one worker is left after three samples from 12 workers and four from 26. Below three quarters of the ceiling the workers come back one a sample. When one worker is left and the CPU is still above the ceiling, the throttle state steps to `Throttled`.
   - **Bandwidth.** Uploads and downloads have a token bucket each, set to `bandwidthPercent` of the capacity of that direction (`core/daemon/src/bandwidth.rs`). The capacity starts from the interface speed the OS reports, which is an upper bound. From the first transfer on it is measured: the highest rate that a transfer step with no limiter on it reached in the last five minutes. A step that the limiter sized is short, and most of its time is the round trip to the provider, so it reads low: it can raise the estimate and never lowers it, and the same holds for the step that ends a transfer. So the number is checked from time to time: one step runs without the limiter as a probe. It is sized to last about a second on the link as it was last measured, or up to four seconds on a link of less than 1 MiB a second, with 256 KiB as the least (a file that ends sooner makes it smaller). A new number is checked again after 30 seconds. Each time a probe gives the same number, up to a factor of two, the wait doubles, to five minutes at most. A probe that ends its transfer gives only a lower bound, so each rate up to two times the number counts as the same. A probe that reads far more is followed by a larger one at once. When a later lower bound is two times what the last probe read, that probe fell into a slow moment, and the lower bound is kept as a reading. A probe that ends in less than 10 ms is too short to time. It can still prove a low number wrong, and then the number is what the probe moved in 10 ms, at most the speed that the OS reports. One slow moment thus holds a sync down for about half a minute, and for one to two minutes where several transfers of Google Drive wait at a very low number. A link that is slow for good pays little for the probes (coordinator, 2026-12-30). A step of less than 128 KiB cannot measure the link and leaves the probe to a larger one. A step that took the probe and moved less than that pays for its bytes and gives the probe back. So does the read of the old copy in a cloud folder, which an edit replaces: that copy is often in memory, and its time says nothing about the link. After 8 MiB of old copies the probe is used up until the next check, so the debt of a large copy stays small. On a disk of about 1 MB a second or less, other transfers can still wait for minutes, until the copy is read. After a slow moment with only edits of large files, the number is then right after some minutes. Small steps are measured together: from 128 KiB to 256 KiB of them run without the limiter, with waits of their own by the same rule. When they move two times as fast as the number, the number is wrong, and so it is when one limited step does. Their rate is the number then, and the next larger step is a probe. Small files show only how fast they go themselves, and most of that is their requests. So until a larger file goes, the ceiling is a share of that. A transfer whose bucket is dry asks again after five seconds at most, because the rate can be another one by then. A faster link gives a higher rate with no setting to change, and a direction with no known capacity has no limit until its first measure. Test harnesses pin the capacity with the static throttle inputs.
   - **Memory.** The ceiling is a share of device memory. While the daemon's measured resident size sits above it, `self_write_cache` TTLs and the lists of the timeline trim to their documented floors, and they restore once usage falls below half the budget. The timeline goes back to the `timelineLimit` of that moment.

Invariants:

- Ceilings are measured limits, not instant caps: the daemon reads its use each second and corrects within a few samples. A short excursion above a ceiling is possible; a lasting one is a bug.
- User ceilings never relax the throttle controller: a `Suspended` decision always wins, even under full idle boost.
- When effective CPU ceiling drops below current in-flight concurrency, no new work is admitted but running work proceeds to its next slice checkpoint before yielding; this matches the existing interruptible-reconcile discipline.
- `self_write_cache` TTL and diagnostics buffer length are bounded by documented floors even under memory pressure so loop-prevention and observability guarantees are preserved.

### Ceiling transitions (idle-boost and throttle interaction)

Idle-boost and the throttle controller update asynchronously on the same 1s cadence, so a mid-ramp throttle transition must be resolved deterministically:

1. **Host exit from `Idle`.** When the state of the host transitions from `Idle` to `Light`, `Throttled`, or `Suspended` while boost is active or mid-ramp, the effective ceiling snaps immediately to `min(current_ramped_value, resourceLimits.*Percent)` and boost is marked disengaged. No down-ramp occurs in this path; the cap collapses to the base ceiling in the same tick to guarantee the post-Idle throttle state never runs against boosted caps. The snap also happens when the throttle state was `Throttled` already, for the daemon's own CPU: a user who comes back to the device snaps the ceilings in that tick.
2. **Host return to `Idle`.** When the state of the host returns to `Idle` after having left it, boost is not auto-resumed. The idle-boost state machine re-evaluates all gating conditions (`minIdleSeconds` since last user input, `headroom*Percent` samples, `idleBoost.enabled`) from scratch and, if they pass, starts a fresh up-ramp from `resourceLimits.*Percent`. This prevents boost from re-engaging off stale conditions after even a brief throttle excursion.
3. **Graceful boost exit (the state of the host stays `Idle`, gating condition fails).** If boost is active and a non-throttle condition breaks (user HID input, non-Vapor utilization exceeds headroom, `idleBoost.enabled` flips to `false` via config reload), ceilings ramp down linearly over `rampDownSeconds` back to `resourceLimits.*Percent`. `rampDownSeconds` must be `<= rampUpSeconds` so activity resumption is non-invasive.
4. **Config reload mid-ramp.** Lowering `resourceLimits.*Percent` mid-ramp immediately clamps the current ramped value to the new (lower) base ceiling; raising it does not retroactively raise the ramp target, which remains the original `boost*Percent`. Changing `boost*Percent` or `rampUpSeconds` mid-ramp snaps the in-progress ramp to the new targets on the next tick (no restart, no glitch).
5. **In-flight work during snap-down.** When the effective ceiling drops below current in-flight concurrency as a result of any of the above, no new work is admitted but running work proceeds to its next slice checkpoint before yielding: same discipline as §"Invariants" above.

### A first sync at full speed

A first sync gets the CPU and the bandwidth of the idle boost, also with a
user at the device. Each tick decides it anew for the whole daemon, because the
budget is one for all profiles.

The setup asks for each new profile whether its first sync runs so
(`vapor init`, `vapor profiles add --fast-first-sync <on|off>`). It is no
setting. A no is an entry in the state database of the profile
(`first_sync.usual_pace`), written before the profile is in `vapor.json`,
because a running daemon begins the first sync at once. The entry goes when that
first sync ends, or when another folder or an answer about a root begins the next
one. While the first sync of another profile runs at full speed, this one is
faster too, because the budget is one, and `round.fullSpeed` stays `false` for it.

- It runs in a profile while its first sync goes on and gets further
  (`SyncRound::is_a_first_sync_that_advances`), and nothing holds the profile.
- The throttle controller then leaves a user at the device out. Every other
  input counts: heat, the battery, Low Power Mode, other programs that keep
  the processor busy, network errors, a slow link. `Suspended` stops all of
  it. A slowdown that the provider asks for leaves one transfer at a time, as
  in any sync.
- The scan of a folder in which a burst of changes ended waits as long as next
  to any user (30 seconds), because the burst can be their own build.
- While the state of the host is `Idle`, the ceilings are
  `idleBoost.cpuPercent` and `idleBoost.bandwidthPercent`, with no ramp and
  no idle time. In any other state they are the base. The memory ceiling
  stays the base, because a first sync needs no more. The ceilings are
  measured as always.
- It goes on until the whole scan of the first sync ended and each file that
  waited then had its turn: it is in the cloud, it cannot sync, or a program
  changed it during its own upload. A file that comes later is a change as
  any other, so a program that always writes does not keep the speed on. The
  state database keeps the end of that scan. A later scan and a restart leave
  it. Only a cloud folder that this first scan could not list, and that a
  scan compares later, moves it, for the files in it.
- With nothing that moves for 3 minutes the usual limits hold, and the first
  file that moves brings the speed back.

A restart goes on at full speed: the state database keeps that the first sync
is not over. `vapor status` says it (`round.fullSpeed`), except while the
device or the cloud slows the sync down.

Limits. The speed of the reads and writes of the disk has no ceiling of its
own: the one of the processor holds it. A database of `1.0.0-alpha.2` stored
nothing about the first sync. With rows of synced files it goes on, at full
speed, when at least 100 files and a tenth of all never synced. The daemon looks
at the start and while the first whole scan runs, and with fewer files the first
sync is over when that scan ends (`DurableStateDb::look_at_an_older_first_sync`).
A system clock that is set back while a first sync goes on lets the files of that
time count for it too.

## Awake while files move

A device on its charger goes to sleep soon after its screen goes off, and a
long first sync would stand still for the night. While files move, the daemon
holds off that sleep (`core/daemon/src/awake_for_files.rs`, the `KeepAwake`
platform trait). One hold serves every profile. Each tick decides it anew from
the memory of the daemon.

- **Only a long sync holds** (`SyncRound::is_worth_staying_awake`): work that
  came in at least 30 seconds ago (`LONG_SYNC_AFTER_SECONDS`) runs or is due. The
  scan of a first sync is long from its first moment. A saved file is done in
  a moment, so it holds nothing, and neither does a program that saves a file
  every few seconds. Work that waits for something else is no old work
  (`DurableStateDb::has_old_work`): for room in the cloud or here, for other
  work, or for a program to stop writing the file. Such a program can write
  for days, and each upload of its file ends with nothing in the cloud. Until
  a first try ended that way the file counts as any other, so its first upload
  can hold the device. The look for old work runs every 5 seconds at most. It
  reads the rows that run, and 1,000 of the due ones at most, those that were
  due first. After its last old work a sync stays a long one for 45 seconds, so
  that the last files of a scan come of age.
- **It has to get further.** In the last 3 minutes a file ended, or a byte
  moved. In a first sync a folder that a scan compared counts too, because a
  scan of a large folder in the cloud can take many minutes until it finds the
  next file. In any other sync a scan alone never counts, so the daily scan
  and `vapor reconcile` hold nothing. So a device whose cloud is away can
  sleep after 3 minutes.
- **The hold ends at once** on battery, with `keepAwake` off, under
  `Suspended`, and when something holds the whole profile (§What stops a
  whole profile): a pause, a question about a root, a sign-in that is
  missing. A cloud with no room is no such hold, because downloads go on.
  After the last file it ends in 10 seconds, when the sync is at rest.
- A file that failed several times is tried again minutes apart. It holds the
  device while its bytes move and for 10 seconds after.
- When the system gives no hold, the daemon logs one line and asks again each
  minute.

A sleep that comes anyway, as by a closed lid, needs nothing special: the sync
goes on at the wake.

## Directory and symlink semantics

This section owns the "what syncs" contract: Vapor syncs file content,
and everything else on a filesystem is handled deliberately. The table
summarizes the contract; the prose below carries the engine-level
mechanics and the "why":

| Item | How Vapor treats it |
| ---- | ------------------- |
| Regular files | Fully synced, byte-for-byte, in both directions (following the configured sync direction). |
| Folders | Containers, not synced objects: each side creates them automatically as the files inside them sync, and deleting a folder propagates. An empty folder does not appear on the other side. A folder that is renamed or moved on this device is one move of the cloud folder, on a provider that can move an object. A folder that is renamed in the cloud is one rename on this device where the provider has an id for it (Google Drive) and the index holds that id (the first transfer into the folder, or a scan that saw it on both sides, gave it), or where the `filesystem` provider tells it by its inode and its first entries while the daemon runs; else it is worked file by file. |
| Ignored files | Anything matching the ignore rules never syncs in either direction: it can't be pulled down from the cloud, and it never causes a conflict. |
| Conflicting edits | When both sides change the same file, both versions are kept: the other device's version stays next to the local one as a `~conflict-` copy until resolved. Nothing is ever silently overwritten. |
| Links (a symbolic link, and on Windows also a junction or a mount point) | Never followed and never synced: a link could pull content from outside the sync root into scope, and cloud providers can't represent them faithfully. Where the cloud holds an entry with the name of a link, `two-way` asks. |
| Hard links | Synced as an ordinary independent file; the link relationship is not preserved on the other side. |
| Special files (pipes, sockets, devices) | Ignored entirely: they carry no transferable content and never block the files around them. One that has the name of a cloud entry is treated as a link is. |
| A folder on another volume (a disk mounted inside the local root) | Left out on this device, in both directions, like an ignored name: nothing on the disk is sent, and nothing from the cloud is written onto it. |
| A disk mounted at a folder of the cloud folder (a cloud folder on a disk) | Left out by the provider, in both directions: nothing on the disk comes down, nothing is written onto it, and the files that it hides are not read as removed. |
| Metadata (permissions, extended attributes, timestamps) | Content is the synced object. POSIX permissions carry over on filesystem-backed transfers (an executable script stays `0755` on the other side), but a permissions-only change does not propagate (sync state compares content hashes), and providers without a native mode concept (Google Drive) do not preserve modes. Extended attributes and timestamps are not synced. Vapor's own bookkeeping tags (op-id xattrs / side-files) stay invisible and never appear in listings. |

**The engine is file-only by decision: directories are implicit
containers, not synced objects.** They materialize on the other side only
through the files inside them: uploads create the remote parent chain,
downloads create local parent directories, and the executor no-ops a
directory upload intent outright ("directories materialize through their
children"). The reconcile walk descends into directories but never emits
an intent for the directory itself. Consequences: an **empty folder does
not sync** in either direction. A folder that gets another name or
place is still one step on the other side, because the engine pairs
the two names from the sync index: one move of the cloud folder for a
rename on this device (§A name or a place that this device changed),
and one rename on this device for a rename in the cloud where the
provider has ids and the index holds the id of the folder (§A name or
a place that the cloud changed). A folder
that is not paired goes file by file: each file as a move of its cloud
object where the backend can move one, else as a delete and an upload.
Directory *deletions* do propagate
(both directions, including strict-mirror removals). A folder that a
cloud-side move or removal leaves empty on this device in `two-way` is
asked about like any cloud deletion: it goes when the cloud has no such
folder any more (it was renamed or removed there), and it stays when the
cloud still has it. So is the folder of a download that ends because
its cloud object is gone. The staging file of the download has no index
row, so a removal of the folder that ran while it was there (after a
crash cut the download, or while the download was in flight) kept the
folder for it. Such a download can also land: the transfer had all of the
file, or the provider goes on by the id of the object. The executor
remembers the folder (`removed_during_a_download`, in memory only,
because a start scans everything), and queues one more removal of it when
no download runs in it any more, however the last one ended. The other files of the folder do not wait
for that. A folder that holds only files which an OS writes into a
folder by itself (`.DS_Store`, `Thumbs.db`, `desktop.ini`, `.directory`;
the list is `OS_FOLDER_FILES` in `core/shared/src/constants.rs`) is asked
about like an empty one. So is one with the `._<name>` files of macOS
(AppleDouble), while a rule hides them: a user who took the default rule
`._*` out can own files with such names, and those stay. A worker reads
the first four bytes of a `._` file, and again as the last step before it
goes, with the trash on or off.
Without the mark of AppleDouble (`00 05 16 07`), or when Vapor may not
read it, the file is one of the user: it stays with its folder, and the
removal is over. Any other error is tried again. macOS removes a folder
that holds only `._` files, with those files and whatever is in them, on
each volume. So Vapor lists a folder right before it removes it as an
empty one (`fs_ops::remove_empty_folder`). When the cloud has no such folder, those
files go to the trash and the folder is removed. They go only when
nothing else stays in the folder: a folder with any other entry (an
ignored build tree, a file that is not synced yet) is not changed.
Where the way of those files to the trash is a copy (the volume of the
folder refuses a trash folder), or where one of them is a `._` file that
has to be read, one job of a worker takes them: each
file of an OS in the folder and in the folders under it that hold
nothing else, each by a move or a copy of its own, and then each folder
once it is empty. The job reads each entry without following a link. A file or
a link of any other kind in a folder, also one that came after the
plan read the folder, stops the job before anything more moves, and
so does a folder that is not empty at its removal. The removal then
waits with no attempt spent and is planned again, and what came stays.
Another file than a `._` one that this user may not read cannot be
copied: the removal fails and is tried again, as for a synced file whose
discard is a copy.
Each file and each folder that the job removed is recorded as a
removal of Vapor, also while the job runs and when it stops, and before
the events of the watcher are judged: the report of it is no deletion of
the user. The index rows of other files stay: such a file can have
another place on this device, and its row pairs the two names. A folder
of such files under a folder that stays gets a removal of its own. The
same holds when the cloud removed the folder, because the device cannot
tell a folder that was renamed away from one that was removed.
First-class folder
sync was evaluated and rejected (project-owner decision, 2026-07-07):
keeping every synced object content-shaped is what keeps the conflict,
echo-suppression, and transfer machinery simple: folders cannot
"conflict", and parent materialization is idempotent by construction.

Two mechanics carry a folder that appears or disappears through a
file-only engine. A directory that *appears* locally (created, or renamed in from
elsewhere) arrives from the watcher as one event with no events for its
children, so the runtime walks it and reports one `Created` event per
file underneath, pruning ignored names the way the watcher bridge would;
those synthesized events then debounce, compact, and upload exactly as
a `cp -r` would have. A directory that brings an ignore file with it (a
project folder moved in with its `.gitignore`) waits first: the reload
of the rules is asked for, and its files are reported when the rules of
that file are in force, so a file those rules hide never uploads. The
reconcile walk waits the same way. The rules record each ignore file
they were read from, with its modification time and size; a folder
that holds an ignore file in another state, or one the rules do not
know, is not compared until a reload that started after the request
lands, and then it gets a walk of its own. A file that the reload did
not find, because it left or changed, is waited for again when it is
there. One that the reload could not read holds its folder (§A folder
whose ignore rules are not known).

The same holds for the folders above a path, whatever reports the path
first. The watcher can report a file of a folder that moved in, at its
new path, before or with the folder itself, and a walk that spans ticks
can reach a folder after an ignore file came above it. So before a
watcher event becomes an intent (also one that a rename of the daemon
took to a new path), before a walk lists a folder, and before the
planner starts any work at a path, the move of a folder to its new
place included (also when work under its old name carries the move),
the daemon looks at the ignore files of each folder above the path, up
to the root. One that the rules in force were not read
from asks for the reload, and the work waits for it: the event waits in
memory, the walk gets a walk of its own later, and queued work is held
with the reason "waits for the ignore rules to load". Queued work and
the walk also wait while the rules are read again for any other reason
(an ignore file changed, a rule in `vapor.json`), as watcher events do:
an upload of a file that the user just hid cannot be undone, and a
`push-only` walk under the old rules would remove in the cloud a file
that the new ones hide. Then
the new rules decide. A queued upload, rename, download, or removal on
this device whose path they hide completes with nothing done, as the
walk leaves a hidden name alone on both sides; that also covers a queue
that an earlier run left, and a rule added while a transfer waited. A
removal that this device made is judged with what the cloud has at the
path (§Directory and symlink semantics): what a rule hides there stays.

When a set of rules comes into force, each profile first marks every row
of its sync index that the set hides (`rule_marks.rs`), and drops the
records of uploads under those names. A row with this mark is evidence for
no removal, on either side: for the sync the file did not exist. It does not
say either that another file on this device is the one that left, under a new
name: a move would give that file the cloud object. The scan
marks the same rows, but it can come late (a cloud that is away, a pause, a
large tree), and the rule can be gone by then. Nothing else would say that
the rule was there, because the watcher reports no event of a hidden name.
So the profile does no other work before each row has its mark: 2 000 rows
in one tick (`ROWS_IN_ONE_PART`), with the next tick at once. Profiles with
one local folder share the rules, and one of them can bring newer rules
into force meanwhile. The replaced rules are kept until each profile marked
its rows with them. The next pass asks all of them together, so many saves
of an ignore file cost one pass more, and a suspended profile keeps none.
The first rules of a start are such a set too, and the pass runs before the
queue of the last run goes on. A digest of the rules of the last pass is in
the state database (`ignore_rules.marked`), so a start under the same rules
looks at no row. Transfers that run go on during a pass, and `vapor status`
answers.

A change of an ignore file decides something in another way only in its
folder. So the two sets of rules are compared folder by folder
(`EventPathFilter::change_from`). Equal ignore files share one list in
memory, so for each folder this compares two pointers. The scan that syncs
what the new rules free covers the folders that differ, and no other one. A
folder in another one of them counts with it. When a folder is gone, the
nearest folder above it that is here gets the scan, and a folder whose name
is not UTF-8 is scanned with the one above it. The rules are asked about every
row all the same: a row can be at an older name than its file, and it decides
whether the cloud keeps a file.

Everything is scanned when nobody can say where the change ends:

- a rule or a switch in `vapor.json` changed, or an ignore file at the top
  of the local folder;
- the volume folds names in another way than before;
- a folder has the name of a conflict copy: the rules of the original folder
  decide what is in it too;
- two folders next to each other have names that a volume can take for one,
  such as `Masse` and `Maße`: the rules of one can decide in the other;
- the rules changed in more than 256 folders (`RULE_CHANGE_MAX_FOLDERS`): each
  one is a row in the queue and a turn of the one walk that a profile has, and
  so many cost about as much as a scan of everything;
- the profile does not know a set of rules that came between.

A scan of a folder does less than one of everything, so two more cases get the
latter. In a one-way profile, a mirror removes a folder that is new on its side as
a whole, and only a scan from the top does that. And a question or a failure is
open in a folder of the change: new rules can settle it, and only the end of a
scan of everything closes it.

Three things wait for the next scan of everything. The status keeps the number of
ignored entries that the last one counted. An upload that ran when the rule came
can fail after that, and its failure stays. And the rules of a folder here can hide
what is in another one that only the cloud has: its conflict copy, or a folder whose
name a volume can take for this one. No read of the ignore files of this device sees
that folder, so what the end of the rule frees there comes later.

The storage notes each row that it writes or moves
(`DurableStateDb::take_rows_written`), and the profile asks the rules about
those rows in the same tick: a transfer that ran when the rule came, a look
that found the same bytes on both sides, a file that got another name. A
transfer can also outlive the rule. The profile remembers the paths in work
that a new rule hides, and their rows get the mark too. When the rule
is gone by then, a walk of the folder follows, so the mark does not outlive
the rule for a file that is on both sides. A folder that moved
into a place where a rule hides something gets a pass over its rows before
any other work of the next tick.
The name on this device counts, and a row can have an older one: the user
renamed the file and the cloud does not have the new name yet. So the
profile looks at the changes that are not synced as soon as new rules are
in force, before a pass of earlier rules goes on. A row whose file is gone
gets the mark when a changed file that the rules hide has its size and its
time, and so does the row of an upload that was on its way when its file
got the new name. The rows of a folder that is owed a move in the cloud are
asked for under the new name.

Some cases are left. In each of them the user gives a file another name here,
a rule hides that name before the cloud has it, and the user removes the file
here. Its cloud copy goes to the trash of the cloud then, from which a person
can put it back:

- The rule comes while Vapor is stopped, and the file leaves before the start.
- The file is edited after its rename, so its size and its time do not say any
  more which file it was.
- More than 256 changes of one kind wait in the queue, and the file is not
  among the newest ones.
- 200 files or more come into a synced folder at once, or the file got its
  name while Vapor was stopped and the first scan is not over.
- The state database refuses a write in the middle of the pass.
- The rules change again while an upload of the file still runs.
- The file leaves in the moment between the save of the rule and the read of
  it.
- An upload of the file landed, and Vapor stopped before it stored that.

One more case has a folder in it. The user moves a folder to a place where a rule
hides one of its files, and the file leaves this device there. In the same moment
another device moves the folder of the cloud out of that place. When Vapor hears of
that before it has the answer to its own move, or stops between the two, the file
goes to the trash of the cloud.

A folder that got another name here and was then hidden, before the cloud had
the new name, comes down again under the old one, next to the hidden folder.

While no pass is open, the database holds the digest alone. After a stop in
the middle of one, the rules that it asked can be gone, and nobody knows
which files they hid. So the first pass of the next start in `two-way` marks
every row, and the scan of the start takes the mark away from each file that
is on both sides. So a removal that waited in the queue is undone too, and a
file that got another name before the stop can be here under both names.

The rows of a folder that moved get a pass too, because a rule can hide the new
name. The user can remove the folder a moment after the move, and the ignore
file with it. So the filter keeps the rules from the start of the move until
this pass, and the pass asks them all. It comes before the one for newer rules,
which asks only those. Most often the rules did not change, and every other row
has its mark already. So its note keeps the digest of these rules. Before the
cloud made the move, a removal of the file is one for the cloud too: a rename
to a name that the rules hide is a removal. A start under the same rules asks
them about each row again, marks only what they hide, and carries the waiting
removals over. A start under other rules marks every row, also when the other
rule is in an ignore file of the folder that moved. So does a start after a
stop before that pass was over, when the upload of a file ran whose new name a
rule hid: only memory knew that. A tick that panics after it wrote a row notes
an open pass too, and an error of the state database keeps what is left for the
next tick. A pass leaves out the rows that an answer of the user wrote: the
question named those files, and the removal rests on their rows. The scan after
the end of a rule takes the mark away from a file that is on both sides, so a
later removal reaches the cloud.

In the `.git` of a repository only a rule counts that names something in
it, with `.git/` written in the rule (`OfARepository` in
`path_filter.rs`), from each source and for a `!` rule too. git asks its
rules about no file there, so `logs/` or `build/` of a project is not
written for the reflogs or for a branch `build/x`. A `.gitignore` decides
about the `.git` itself only when it names `.git`: with `*` in it, the
repository is still there for git. Each other rule counts for the `.git` as
for every folder, and so does each rule for the folders above it.

A folder that the rules hide, a link, and `.git` with its folders
hold no ignore file that is read, so nothing
waits for one there, and nothing behind a link is looked at. The answer
for each folder is kept until the end of the tick, or until a reload is
asked for, so a storm in one folder looks at its chain of folders one
time. A copy that reached the cloud before the rules were read stays
there: Vapor deletes nothing in the cloud on the word of a rule.

**What the rules cost.** The rules of each ignore file are one list, which
does not know its folder. A path is asked only of the lists of the folders
above it, each with the part of the path below that folder. So another
project with an ignore file costs a path nothing. Two files of one kind with
the same bytes share one list (`RuleList::of_file`), and a new read of the
tree compiles only the files that changed. A rule is compared with a path as
it is (`rule_pattern.rs`), with no automaton: an automaton needs a working
copy for each thread that asks it, and with the rules of some hundred
projects each copy took about 28 MiB.

The time of one rule can grow with the length of the rule times the depth of
the path. The worst case that was built, a rule of 255 times `?/` and a path
511 folders deep, which is the deepest one of macOS, takes 0.6 ms on a Mac.

The rules are read off the tick thread, the first time included. A
profile starts with the rules `vapor.json` gives, and the walk of the
tree for its ignore files runs on a worker. It goes from the top down
and lists each folder one time. A folder is entered only when it syncs,
by the rules of `vapor.json` and those of the ignore files above it. No
other rule can name it, so the walk judges it as the finished rules do,
and it lists nothing under a hidden folder, however large that is. The
one folder that syncs and is not entered is `.git`. Until those first rules
are in, nothing is polled, walked, or leased for the profile. While
any later reload is asked for or runs, no watcher event becomes an
intent, no walk compares a folder, and no queued work is planned: the
events wait in the recorder, and when the rules land each one is
checked against the rules in force then, since the watcher
bridge let it through under the rules of its own moment. A file
written next to a new `.gitignore` in the seconds before the reload
lands is therefore never queued under the old rules. An ignore file
that cannot be read fails no read: it holds its own folder, and the
rules of every other folder are in force. A read of the ignore files
fails only on a fault of the code. It puts no rules in
force, writes one ERROR line for each new reason, and is tried again
each `IGNORE_RULES_RETRY_SECONDS` (60); until one works, the first
rules are not in or the events, the walks, and the queued work keep
waiting, because a name that an ignore file hides must not sync on
rules that are out of date. A read that a later change asks for can
land before the retry; then nothing waits for the retry. An ignore
file that changes without end asks for a read each time, so the
profile keeps waiting, and its queued work gives the reason "waits
for the ignore rules to load".
While the first
rules are read, `vapor status` gives the scan as `waiting` with that
reason. Profiles with one local root share the rules, and each one
releases its own waiting folders when a reload lands. A
subtree larger than
`SYNTHESIZED_SUBTREE_EVENT_CAP` files leaves a subtree reconcile marker
for the rest, the same deferral a storm gets. A local directory that
*disappears* arrives as one `Delete` intent; the provider never deletes
a directory recursively (that would destroy children the engine never
compared against the index), so the delete planner lists the remote
subtree and expands the intent into one guarded `Delete` per entry,
deepest first and by name within a depth, with the directory itself
re-enqueued last. The entries
keep the place in the queue that the deletion of the folder had: when
a scan found the folder gone, they are planned with the uploads of
that scan and not before them, so a file under a new name is looked at
while the cloud object of its old name is still there. Each child
delete keeps the usual rule (refused, and the newer remote content
downloaded, when the remote changed since the last sync). A directory
delete that still finds children waits while any of them has queued
work, and keeps the directory once the children that remain exist
locally again or stay in the cloud, which is what stops an expansion
loop. An entry that a rule hides, and that the index does not know as
synced, stays while the folder of its hidden name is on this device. When
that folder is gone too, `two-way` still keeps each hidden file with the
folders that hold it, and a `push-only` mirror removes the folder whole.
The expansion and the deletion of the entry ask the same function, so
neither waits for the other. A deletion that waits for a slot or a worker
asks it again right before its request, for a rule that came meanwhile. A
subfolder counts
by the files that it holds: the index has no row for each folder that
this device synced (a folder that a move made has none until a scan
sees it), so an empty folder is no evidence of another device. That is
a limit: an empty folder that another device put in a folder that the
user removes here leaves the cloud with it. No file that a listing
shows leaves that way. In `two-way`, an item that no listing shows
does not leave either (on Google Drive a Google Doc, Sheet, or Slide,
a shortcut, a file with `/` in its name): the folder stays in the
cloud with it, and the `cloud-only-files` question asks the user
(§Decisions).
An empty remote
directory is removed, and the provider removes it only while a listing
of that moment shows nothing in it: a file that another device put
there after the planner listed the folder keeps the folder, and the
listing starts again. The listing of the subtree is not one
call, and other work renames and removes entries while it runs. A
subfolder that is gone when its turn comes may have left, or may be
under another name with its files in it, so that pass decides nothing
and the listing starts again. A folder counts as empty only when the
cloud lists it as empty, and as removed only when it is gone itself.
A folder that changes under every pass is looked at again later. A folder
that cannot be read, or a page of a list that fails, makes the whole look
fail: nothing leaves on its word, and it is tried again. The reconcile walk takes the same route
for a folder it finds gone from this device while the index holds rows
under it: one `Delete` of the folder, not a walk into it, which would
delete the files and leave every folder behind in the cloud.

**The list of a removed folder** ends at 10 000 entries
(`SUBTREE_LISTING_CAP`), and a larger folder leaves in several rounds. The
walk goes into the depth. It names a folder only after it saw all that is
in it, and only when nothing in it stays. So a folder that the cap cut off
gets no deletion, and each round takes at least one entry out of the cloud
or finds that it stays. The removal ends with the first round that has
nothing to take. In `two-way` the walk goes by the ignore rules too. A
hidden file stays, so it takes no place in the list. A hidden folder is
opened up to its first file, because one file is enough to keep it: a
`node_modules` costs a few requests, whatever its size. A hidden folder
with no file in it goes with the folder that the user removed. The list is
for the rules of its moment. With other rules the walk ends, and the folder
is listed again. The hidden files are in the list where they count: in a
mirror, for the question about a file that took the name of the folder, and
for a deletion that an answer of the user made. With work under the folder
in the queue, the removal waits and lists nothing. It asks for such work once
more when the list comes back empty: a file that Vapor has just put into the
trash is in no list, and it comes out again when another device saved it in
that moment. A folder that is on this
device again is not removed, so its deletion does not come back for what a
full list left out: a scan of that folder takes the rest at once.

A folder in the list can hold only what no listing shows, such as a Google
Doc. The cloud keeps it, the user is asked, and the folder comes back on
this device. A removal asks the cloud one time about each such folder. The
next rounds leave alone what the cloud kept since the removal was queued,
also when the folder cannot come back: a file here took the name of the
removed folder, or the volume refuses to make it.

The same holds for a single file. This device never compared a file that
another device added, so its deletion is refused and the file comes down.
The removal asks about it one time, also when the file finds no place here.
And the cloud can refuse a deletion for good, such as Google Drive for a
shared file that the account may not remove. That failure is in the state
database, and `vapor blocked` names the file with the reason. The removal
leaves it alone and ends, and the folder stays in the cloud with it. The
next scan asks one more time, and the folder goes when the cloud agrees.

Vapor can queue such a removal again later: for a `remove` answer, and for a
scan that finds the question still open. The user removed nothing since. So
that removal takes only the folders in question, the folders above them, and
what this device synced: a file with an index row, a folder that held one,
and a folder whose id the index holds, where the provider has ids. An empty
folder that another device made since stays, and so does a folder with
hidden files. So does an empty folder that another device made again under
the name of one that this removal is for, when its id is another one. Where
a cloud folder on a disk has no ids (**Ids** below), it goes. This record
and the one above are in memory only (`KeptFolders`). After a restart in the
middle, the removal asks the cloud one time more, can ask the user again
about a folder that they keep, and counts as a removal by the user.

Two limits. Many folders that no rule hides, each with only hidden files,
are all opened in each round, and a removal has two rounds at least: 10 000
of them are 20 000 requests or more. A folder whose listing fails for a
moment (a rate limit, a server error) is asked for again after a wait. The
fourth failure ends the look, and so does a wait of more than 30 seconds,
or of more than two minutes in all. The time of the requests does not
count. The next look starts at the top. And a
file that comes down at that moment takes a place in the
list. With more than 10 000 of those the removal ends early, and the next
scan of the folder takes the rest. The walk holds the list, the answer for
one folder, and the entries of the folders beside its way that it did not
open yet, so at most the entries of the tree one time.

**Names that differ only by case are one name on the filesystems Vapor
ships on today.** Whether a root folds case is read from the volume
(`fs_caps::case_sensitivity_at`), not assumed. On a volume that folds
case, a change in only the spelling of a name (`readme.md` to
`README.md`) is a rename: the walk and the watcher path carry it to the
other side as a move, with no conflict copy and no question. When both
sides changed the spelling in different ways before a sync, no time is
compared: in `two-way` the spelling of this device stays and goes to
the cloud, in `pull-only` the cloud's stays, and in `push-only` this
device's stays. The index says that both sides changed: it holds the
entry under a third spelling. A pair that never synced has no last
spelling, so no side changed it, and the cloud's spelling stays; the
same holds for the merge after an answer about a root.

Some volumes join more than capitals: APFS takes `Strasse` and `Straße`
for one name, and exFAT, NTFS, and the volumes of Linux hold both. So
Vapor has two keys for a name. The narrow one (`fold_name`, a step to
lower case) joins what each volume that folds case joins. The widest one
(`fold_name_fully`, the full case folding) joins what some volume does,
and an equal widest key is a doubt and no proof. It is enough to wait for
work under the other name, or to look at one more name. Before two names
are taken for one, the disk is asked: they are one only when it finds the
same entry under both. A walk groups the names of the two sides by the
narrow key first, and the names that are left alone by the widest key. A
pair of the second kind is a rename only when the index has rows for it.
`Maße` and `Masse` are two words, so with no row they are two entries, and
where the volume cannot hold both, the cloud's is a name that collides. A
file here and a cloud folder with two such names open no question.

Every comparison uses the
spelling the volume stores (`vapor_shared::paths::stored_spelling`), not
the spelling of the request. Only the names below the sync root are
compared: a folder above the root that changed its spelling (the root
itself renamed from `vapor` to `Vapor`) is not a fact about the files
below it. A folder is a sync root only while a runtime of the daemon
uses it: a profile that ends, or that gets another local folder, takes
its root out of the comparison, so a folder that was a root before and
is now under the root of a profile has its name compared like any
other. The name of the entry itself counts as another spelling
whenever it differs from the stored one, so no table of what a volume
folds has to agree with the volume. A folder above it is compared by the
full case folding (`fold_name_fully`), which joins `Strasse` and `Straße`
as APFS does. The filesystem provider refuses an
upload while its name, or a folder on the way to it, is stored under
another spelling: written through, the file would replace another one,
or land in a folder that then does not answer for that path. What
follows is below, under a name that the cloud folder holds under
another spelling. A folder that the cloud renamed by
spelling only is followed too: a change that names a folder by another
spelling than this device stores asks for the walk of that folder, which
first compares its one name in the folder above and gives the local
folder the cloud's spelling. The file of
the change can be new here: the first folder above it that is on this
device says how the way to it is spelled. Each walk asks the same when it
starts. The disk finds a folder at a path that has another spelling here,
and it can be the folder of another cloud folder. So the walk starts in
the folder above the first such name, also after a restart. It starts
there too when the index has the rows of the folder under other capitals:
this device removed that one, and the removal can still be on its way.

A rename that changes only the spelling goes to the cloud as one move
of the file or of the folder, before anything else under that name is
planned. The sync index holds its rows under the old spelling, and the
device stores the entry under the new one. An intent for a path under
the new spelling would find no row: an edit would upload as a new file,
a deletion would find nothing to delete, and a change from the cloud
would download over the local file. So the first intent that meets such
a path (the index has a row for another spelling of it, or rows under
another spelling of a folder on the way to it, that other spelling is not
on this device, and the new one has no rows of its own) sends
`Provider::move_object` for the renamed
entry, and the index rows follow it to the new spelling. The index
keeps the folders that its rows are in, with their names folded, so
the look for another spelling of a folder costs two seeks however many
rows the folder holds. That look folds a name by one step to lower case.
A folder with two names that only the volume joins (`Strasse` and
`Straße`) is paired as a folder that this device gave another name (§A
name or a place that this device changed), and is one move too. Other
intents
under the same entry wait for that move. A deletion under the old
spelling is one of them when the user removes `Docs` and makes `docs` a
moment later. After the move it finds no row. So each such move of a
folder asks for the walk of the folder, and the walk removes from the
cloud what the user removed. When the cloud holds the entry of the index
and the new name too, it is no rename: the user removed `Photos`, and
`photos` is another folder. The move is asked for one time in each run,
the rows stay for the removal, and the walk of the folder compares the
two. When `photos` is on both sides and the index has rows under
`Photos` and none under `photos`, the walk queues the removal of `Photos`.
With rows under both and no removal in the queue, a disk held the two side
by side, and the sync folder was copied to one that takes them for one:
that is a clash, and no removal. When the user renamed the folder to `photos` while Vapor was off,
the walk queues its files too, and the two go as in each such rename: an
unchanged file is a move of its cloud object, and the old version of an
edited one goes to the trash of the cloud. A folder that has no id in the
index asks for its move two times, and after a refusal a rename with the
same two names goes file by file for as long as the index has a row under
the old one. When the cloud has nothing under the old name, or another
entry than the index knows, the rows of the old spelling are dropped and
the walk of the folder settles the names; with no row, every file of the
folder is compared as a file that never synced, which keeps the data of
both sides. Only the rows of a move that
the cloud is owed from another folder stay: they go to the new spelling,
and that move is next. "Nothing under the old
name" counts only as the word of the adopted cloud root: the worker
reads the identity of the root after the move, and when the root is
away, swapped, or cannot be read, the rows stay and the rename waits
for the root. Rows dropped in an outage would leave the walk with two
spellings and no evidence of which side changed, and it would take the
cloud's, which undoes the rename. A backend that cannot move
an object keeps the older route: the old name is deleted and the files
are uploaded under the new one.

A change of spelling never runs next to work under the old spelling.
A transfer that was planned under `docs/` records its index row and the
echo of its own write under `docs/`. If the rows went to `Docs/` while
it ran, it would leave a row under a name that no longer exists, and
the cloud event of its own write would name a path with no echo record:
a change that looks like the write of another device, and a conflict
copy of a file that nobody else touched. Four rules keep the order:

- The executor has one intent in work for a path at a time, and every
  spelling of a path is the same path there (the key of a path in work
  is the widest key of its names). An upload of
  `docs/big.bin` and an upload of `Docs/big.bin` go one after the
  other; the second one plans against what the first one recorded. The
  key folds on every volume: where the volume keeps the spellings
  apart they are two files, and the cost is that their two transfers do
  not overlap.
- The move that carries a spelling to the cloud waits while work runs
  at, under, or above the two names (a probe, a hash, an upload, a
  download, a move, a removal), as the move of any renamed folder
  does. Where the volume folds names, work counts under any spelling
  of the two: work that was planned under a spelling that both sides
  have left (`docs`, for a move from `Docs` to `DOCS`) records its
  outcome under that spelling too. Where the volume keeps the
  spellings apart, another spelling is another folder, and its work
  does not hold the move. The planner reads the volume once each time
  it plans such a move.
  Work holds the move from its plan to its end, also while it waits
  for a worker or while the throttle holds it: it ends under the name
  that it was planned with. An intent that waits in the queue for its
  next try holds no move, so a file that fails each time cannot keep a
  folder under its old name in the cloud. Queued intents under the old
  spelling are planned after the move, against rows that already have
  the new spelling.
- The walk that gives a local entry the cloud's spelling waits in the
  same way. While an intent other than a walk is in work at or under
  the entry, the walk leaves the name as it is and queues one more walk
  of the folder that holds the entry. That walk covers the folder and
  all under it, which near the root is most of the scope. It is due
  after as long as the oldest of that work has been due, at least 10
  seconds and at most 5 minutes, so the walks get rarer while a long
  transfer runs. The queue keeps one such walk for a folder, it is a
  durable intent, and it runs under the throttle state as every walk
  does. When both sides gave the entry other
  capitals, each in its own way, the index rows are under a third
  spelling, and the walk waits in the same way for work under that
  spelling before it moves the rows.
- While the rename of an entry to the cloud's spelling waits, new work
  at or under the entry waits in the planner, and an upload or a
  deletion that was planned before waits at the upload gate. Work that
  waits sends nothing to the cloud. A cloud that matches names exactly
  (Google Drive) has nothing at the old path until the rename: a file
  saved with no change would read as a file that the cloud deleted,
  and a file with new content would make a second cloud folder. The
  hold begins when the changes feed reports the new capitals and
  leaves the rename to a walk, or at the end of the slice of a walk
  that compares the folder, whichever comes first. Such a hold exists
  only on a volume that folds names, so it holds the work under every
  spelling of the entry: the watcher reports a path as the program
  named it. The wait ends with a walk that renames the entry or finds
  no change of spelling, or 5 minutes after the walk that decides the
  entry was due. A walk ends only the waits of the entries that it
  compared. A walk that renames the entry to the capitals of the
  newest report ends the wait in each case. Any other walk ends it
  only when it asked for the listing of the folder after that report:
  an older listing can predate the change. The wait counts no try, and
  the status shows the work as pending with its reason, never as
  blocked. Work that waits is not in work, so it does not make the
  walk wait longer: the rename comes with the first walk of the folder
  after the work that was in work ends. The cost: while the rename
  waits, all other work under the folder waits too, in every spelling
  and from both sides, for as long as the transfers run that were in
  work when the cloud changed the capitals. Then it lasts until the
  next walk of the folder, which is due at most as long again and
  never more than 5 minutes later. A file that the user moves into the
  folder in that time waits with the other work, and the removal of
  its old place waits 5 minutes at most, as the other half of a rename
  does. When the rename waits longer, the file leaves the cloud for a
  short time, comes back as a new object, and its history in the cloud
  starts again. The wait ends by itself, and nothing is lost. The
  daemon keeps the entries that wait in memory: after a start, the
  hold begins when the feed reports the change or the scan reaches the
  folder.

The echo check itself has no rule for spellings: a write is an echo
only when its own record names it.

A cloud can hold `Readme.md` next to `readme.md`; the
local root cannot. The engine never maps a remote name whose exact
spelling is absent locally while a differently-cased spelling is
present (the reconcile walk, the changes-feed mapping, and the download
apply all check), so the first object's local file is never rewritten
by the second object. The second object is materialized under a
conflict-copy name (`readme~conflict-<device>-<ms>.md`) and the pair is
recorded in `name_aliases`: from then on that local copy syncs with its
own cloud object in both directions (uploads, downloads, and deletes
resolve the remote path through the alias before the mirror), the walk
pairs the aliased remote name with the copy, the feed maps changes to
the copy, and the alias is released when either side deletes. The cloud
keeps its two objects; the device holds the kept name and the copy, and
a `collision` timeline event names both. Among remote-only names that
fold to one key the lexically first one takes the name and the rest are
materialized the same way. The `folder-names` question asks about such a
copy as soon as it is here, and gives it a number on both sides. No answer
removes it, because it is another file. Two *directories* are both entered, because one
with nothing to bring down would keep the name for good: the first file
that lands takes it. When the index has rows under one of them, this
device had that one and removed it, and the other one waits until the
cloud has the removal. A walk asks the disk for the spelling of each
folder right before it reads it, because the other folder can land while
the walk is on its way. A colliding *directory* has no copy to make
and is reported and left untouched: one event for the folder in each run
of the daemon, however often a walk meets it. When the entry that has the
name here gets another one, or leaves, the daemon walks the cloud folder,
and it comes down. It waits until the index and the queue have nothing
for the old name, because the cloud has the change then. Until then no
download of the cloud folder stays in the queue. When the folder waits for
a removal from the start, the `collision` event says so. A row can stay
with nothing on its way to remove it, because the cloud refused the
removal, or never said what became of the file. So the wait also ends when
the queue had nothing for the old name for 5 minutes. A clash can stay for
years, so it costs an idle device little: the daemon looks at it when a
row of the queue or of the index changed, and else at the pace of an idle
poll of the cloud. A clash in a
folder that gets another name itself is found again by the next scan.

No file of such a cloud folder comes down into the folder that has the
name here. A download asks the disk for the spelling of the folders above
its file when its plan is made, when it gets its slot, and right before it
lands, because the other folder can arrive between two of them. When this
device stores one of them under another spelling, the download ends with
nothing changed, and the cloud's folder is walked. The file would land
among the files of the other folder and go up from there. A later change
in the folder that is not here costs the listing of the folder above and a
walk of the folder that has the name here, one time for a page of the
feed.

Such a copy is another file and no version of the first one, so no
`conflict` decision asks which of the two stays. The `folder-names`
question of the folder lists it, and its answer gives the copy a number
on both sides. When the other file leaves, by the user, by another
device, or with a new name, the real name of the copy is free. The same
question then lists the copy with the name of now and its real name, and
`rename` gives it. Vapor gives it no name by itself, because a program
that writes `start.S` would write into `start.s` then, as on every disk
that folds capitals. The question comes when the sync index has no row of
the other file, so its removal is synced, and when nothing in the queue
has that name in any spelling: in a first sync the other file can still be
on its way. It ends when a file has the name again, and it comes in a
mirror too, because the cloud has the file under that name. A copy that an
ignore rule hides is not in it: under the other name no rule can hide it,
and what the user wrote into it would go to the cloud. When the user gives
the copy its real name by hand, the next look takes it as that same file.
A deletion of the copy looks for a file with the own name
first, when it is planned and right before its request: when one is here,
nothing was deleted. A file next to a folder that differs only in capitals
gets no question: the file is here as a copy.

**A name that the cloud folder holds under another spelling.** A cloud
folder on a disk that folds case holds `Photos` or `photos`, never both.
A name of this device can then have no place there: a rule hides the
`Photos` in the cloud and the folder here is `photos`, or a local folder
that keeps case apart holds the two names. The provider refuses the
upload with `ProviderErrorKind::NameTaken`. It gives the first name on
the way whose place is taken and the name that has it, so every file of
a folder names the folder. Google Drive keeps the two apart and never
gives this error.

The refusal does not say why the two names differ: another device can
have given the folder other capitals a moment ago. So no question comes
from the refusal alone.

- While this device is about to take the other name away (its deletion
  is queued, or it is gone here and the index still has it), the upload
  waits, with no attempt spent and the reason in the status. The delay
  starts at 2 seconds and doubles up to 5 minutes, because each try
  reads the whole file. The wait ends with the other name, or when
  nothing takes it away any more. A cloud folder that a disk is mounted
  in stays there, so nothing waits for it.
- In every other case the upload ends, and a walk compares the name in
  the folder that holds it, with both listings and with the names that a
  rule hides. New capitals from another device are a rename there, where
  the volume of this device folds case. A volume that keeps the two
  apart has no such rename: a file that is new under the old name is
  asked about. Rows that the index has under the name here get one
  comparison like any other. A name that is still taken then opens one
  `unsyncable-name` question, and the walk leaves it out: no file under
  it is tried again.
- A move gives no folder on its way another name. What goes into a
  folder says nothing about the name of the folder, so the provider
  refuses the move as it refuses the upload, and what a rule hides in the
  folder stays hidden. It asks again at the last step, so a folder that
  another device makes in between keeps its name too. The one way to
  another name is the move of the folder itself. The engine makes it when
  the index shows that this device renamed the folder: by the spelling,
  where the volume folds case, and by the files in the folder, where it
  does not. A folder that shows no such proof goes file by file. Its files
  wait until the old folder left the cloud, and then go up. A deletion
  does not wait for an upload that waits for it, and an upload that waits
  with no deletion in the queue asks for a walk. When a hidden file keeps
  the old cloud folder, the rows of the files that neither side has go, so
  the wait ends with a question. When another device moved a folder out of
  it in that moment, and the feed did not say so yet, the files of that
  folder are at both places afterwards. Other capitals of a folder go to the
  cloud before a move into it that the cloud is owed. One limit: a folder in
  which a rule hides every file, and that gets other capitals here as a
  synced file moves in, keeps the capitals of the cloud.
- The question closes, and the files go up, when one of the two names
  goes: a change on this device or in the changes feed that takes one of
  them away asks for the walk of the name, also when a rule hides it.
  After the answer `skip` nothing is asked, and the name still syncs
  once it is free. The answer ends when the profile adopts another cloud
  folder, which can hold both names.
- A `pull-only` profile sends nothing, so it asks nothing here. A
  question or a `skip` from another mode holds nothing back: the mirror
  removes the name on this device, as each other name that the cloud
  folder does not hold.

**Special files (FIFOs, sockets, device nodes) are inert.** The
filesystem provider skips them in the cloud folder: its listing, its
stat, and its feed do not report one, and no call opens one. On this
device, the executor
refuses them at planning and the reconcile walk skips them: this must
stay an *explicit* guard, not an accident of ordering: hashing a FIFO
blocks until a writer appears, and without the guard the intent sat in
the durable queue forever as a permanently-`WaitingForHash` row. Hard
links are indistinguishable from regular files at the path level and
sync as independent files (the link relationship is not preserved).

**A link is invisible to sync.** It is never followed, never uploaded,
and never created here, wherever it leads, also to another place in the
local root. The rule covers a symbolic link, and on Windows a junction
and a mount point. Only names below the local root count: the root
itself can be reached through a link. Following links would let one
pull an arbitrary tree (or a cycle) into the sync scope, cloud
providers have no faithful form for one, and Windows asks for a
privilege to make a symbolic link.

With a link at `root/a`, the path `root/a/x` names an item of another
folder, so nothing at that path is read, written, renamed, or removed:

- The scan does not enter a link, and the conflict scan takes no link
  for a version of a file. An upload, a removal, and a rename of a path
  behind a link end with nothing done.
- The trash reads such a path as gone, and a restore writes nothing
  there.
- The filesystem provider treats links inside the cloud root as
  invisible: no listing shows one, and a look, a hash, and a download
  find no object there. It refuses a path that a link takes out of the
  configured root.
- An ignore file that is a link itself is still read for its rules,
  wherever the link leads. The link does not sync. A change of the file
  that it names applies when something in the folder changes or a scan
  reads the folder, because no event names the link. git does not follow
  a linked `.gitignore`, so Vapor can hide more than git there, and
  never less.

The check looks at each name from the root to the path, with no read of
content. A user can move a folder out of the root and leave a link to it
at any moment, also while work for the folder waits or runs. So the
check runs when the work is planned, and again right before each step
that takes something by its path:

- An upload: before the hash, after the wait for a slot to the cloud,
  and before the transfer.
- A change of a name or a place in the cloud, and in `two-way` a
  deletion there: after the wait for the slot. A move that the cloud is
  owed is given up when its new name is a link by then, or is behind
  one, and what the cloud moved comes down from where it is.
- A download: before it starts, before its worker makes a folder or
  writes (it can wait for room on the disk first), and before it lands.
- A rename on this device, also the one that gives a file its conflict
  name.
- The trash: before the item moves or is removed, and after a copy to
  another volume, before the original goes. A restore looks before the
  item gets its name.
- The removal of old staging files, and of a folder that holds only
  files of the OS.

What finds a link there does nothing more: the rules of the table below
say what becomes of the link and of the cloud entry.

The look and the step are two calls of the OS, one right after the
other, and a step follows a link that comes between the two. Two steps
take longer than that:

- **The staged copy of a download or of a restore.** Vapor writes it
  next to the place of the item, by its path. When the folder becomes a
  link in that time, the rest of the copy, or its removal, can happen
  where the link leads. The copy never gets the name of the item there,
  and nothing of the user is changed. What a user can find in that
  folder is a file or a folder whose name starts with `.vapor-tmp-`, or
  an empty folder that the start of a download made. Both are safe to
  delete: the item is still in the cloud, or still in the trash.
- **The read of a file for its hash or its upload.** A link that comes
  at the name of the file between the last look and the open is
  followed. A provider commits only the bytes of the planned hash, so
  bytes from behind a link that came for the upload alone land nowhere,
  and a link that came for the hash and stays ends the upload at the
  look before its transfer.

What has the name of a link in the cloud decides what becomes of the
link. A special file has the same rules. The names count as this device
reads them: on a volume that folds case, the link `docs` has the name of
the cloud folder `Docs`.

| The cloud holds | `two-way` | `pull-only` | `push-only` |
|---|---|---|---|
| nothing of that name | The link stays. | The link stays. | The link stays. |
| a file or a folder | The link, the cloud entry, and the index stay as they are, and the `type-mismatch` question asks about the two. | The link itself goes to the trash, and the cloud entry comes down. | This device has nothing of that name, so the cloud entry is removed, and nothing goes up. |

A link is no sign that the user removed what had the name before. A
user can move a synced folder to a larger disk and leave a link to it:
in `two-way` the files stay in the cloud, also when the index holds
each of them, until the user answers or the link goes. When the link
goes with no answer, the question closes and the name syncs as any
other: what had synced is removed in the cloud, and what never synced
comes down. In each mode, a link at the path of something that the cloud
removed stays, and only the index rows of that path go. When a mirror
removes a whole folder, the links in it go along.

The event of a new link that leads out of the root is dropped, so the
question can wait for the next scan, or for the next change of the cloud
entry. Nothing goes through the link in that time.

**A path under a file of the root names no item.** The check passes such
a path, because no link is on the way. A removal from the cloud then
finds nothing here, and the index must not keep a row that would read a
cloud file that comes back as removed here. The rule in `two-way`: the
removal of a path that is under a file here, or that has the name of
one, takes every row under the path, and the rows that can still belong
to a change of this device (one that is not in the queue yet, or a
folder that moved) stay until the walk finds a file here and no folder
in the cloud under the name. The row of the file itself stays. To forget
a row can only keep data, at the removal and in the walk: with no row
nothing is deleted on either side. A row that stays for a while still
vouches for what it describes: the removal of a cloud file that is
exactly as it synced. Under a link the rows stay: when the folder comes
back in the place of the link, what the cloud removed is removed there
too.

A download waits on the file above. When a file takes the name of a
folder above a download while the cloud is asked, no transfer starts,
and the download is planned again. An upload whose folder became a file
ends, as for a file that is gone. A walk that meets a folder under a
file here compares nothing under it, and does not walk it again later:
the walk of the folder that holds the file compares the file with the
cloud folder. The same walk compares a link or a special file with the
cloud folder, by the table above.

**A profile syncs the volume of its local root, and no other.** A
folder inside the root that is on another volume (a disk or a disk
image mounted there) is left out in both directions. A disk that is
unmounted leaves an empty folder, and the watcher reports no file that
went with it: every file that had synced through the folder would have an
index row, no local file, and an unchanged cloud copy, which is the
evidence of a deletion made on this device. So nothing syncs through
such a folder, and no row is written for it. The check holds no state:
it compares the device of an entry with the device of the root at that
moment (`core/daemon/src/volumes.rs`). The reconcile walk hides an
entry on another volume together with the cloud entry of its name, and
does not compare a folder that is itself on one. The planner ends an
upload, a download, or a deletion for a path on another volume with no
action; a path that is gone is judged by its nearest folder that is
left. A disk that is mounted over a folder with synced files hides
them: their index rows get the mark of a disk, so they are no evidence
for a deletion on this device, and the files sync again when the disk
is away. What the cloud removed or renamed in that time is then made
here. A folder under the mount point whose rows all
have that mark is no folder that this device removed. The daemon log
names each such folder one time.

What removes or renames on this device stops at the boundary too. In
`two-way`, the removal of a folder that the cloud deleted does not
enter a disk that is mounted inside it, so the folder stays with the
mount point in it. A mirror removes a folder as a whole, so in
`pull-only` the removal waits for as long as a disk is mounted
anywhere inside the folder, and the status of the intent says so. The
planner does not walk the folder to find the disk. It asks the mounts
of the host (`MountTable`, `platform-abstractions.md`), which is one
call that reads no folder: a mount point at the folder or anywhere
inside it holds the removal. The folder is compared in the spelling
that the volume stores, with no link on the way, as the OS holds a
mount point, and by the name rule of the volume of the root. When the
mounts or the folder cannot be read, the folder stays. The wait
spends no attempt, and the daemon log names it one time.

The trash takes nothing of another volume (`core/daemon/src/trash.rs`).
An item on another volume than the root stays where it is, and a
folder goes to the trash on a worker only. Each step after the look
works on the volume of the item as it was looked at, and not on a new
reading of the path: a disk mounted since at the path, or at a folder
above it, puts an item of the disk there, and that item stays. The
mounts are read before the move and again after it: a disk that was
mounted in the folder between the look and the move went with the
folder, and the folder goes back to its place by a rename. When that
rename fails (another folder took the place), the item stays listed
with the disk in it, and can be restored when the disk left. Such an
item in the trash of the user moves on to the managed trash, whose
purge never enters the disk. A folder that a trash on another volume
takes as a copy is read through open folders
(`fs_ops::copy_on_volume`), so a disk mounted during the copy is
never read. A copied file keeps its content, its mode, its time, and
on macOS its extended attributes (Finder tags, where a download came
from). A link is copied as a link with the same target text, inside a
folder and as the whole item, and is never followed. The copy makes
each entry new and writes over nothing. An entry that the trash cannot
make stays at its path, and the removal waits with no attempt spent: a
link (Windows, for a user with no right to make links), and a name
that is another name of the trash in other capitals (`Notes` and
`notes`, from a volume that tells case apart to one that does not).
The second of two such names goes with the next pass, to an entry of
its own. The
folder is looked at again before it is removed, and a
disk that came meanwhile keeps the folder and removes the copy. The
size of what the copy wrote goes into the entry before the removal
starts, so a stop leaves the item whole or the entry complete. The
removal after a copy takes only what the copy read
(`fs_ops::remove_as_copied`): a file while it is the file that the
copy read (the same node, size, modification time, and change time),
and a folder once it is empty. A file that a program saved, changed,
or made in the folder during the copy stays at its path, with the
folders on the way to it. The entry keeps what the copy read, with the
size of that, the discard says that the path stays, and the work waits
with no attempt spent, as for a file that a program writes. A file that
goes away from the folder during the copy stops the copy, and the work
waits the same way: the folder is still there. A file
that changed after the planner judged it, and before the worker took
it, waits the same way. The next plan sees what
stays: in `two-way` a changed file wins over the deletion, and a
mirror moves it to an entry of its own, so the trash holds both
versions. The record of what a copy read takes 16 bytes for each
file and folder, and holds at most 1 048 576 of them: 16 MiB, and
24 MiB for the moment that it grows to its last size. A folder with
more entries goes in parts, one after the other, each to an entry of
its own, with no attempt spent between them; a restore copies no part
of an entry that holds more and says to copy it by hand. A file that
has more than one name in the folder (hard links) goes in one pass for
each name, with a wait before each next pass: the removal of one name
moves the change time that the other names show. The check of a file and its removal are two
calls, and no removal of macOS or Linux checks the node: a save that
lands in the moment between the two goes with the removal, and the
trash holds the version before that save. A volume that keeps coarse
times (1 second on HFS+, 2 seconds on FAT) has the same limit for
longer: a write in place of the same size, in the same step of the
clock as the write before it, passes the check. Both can happen only
when the trash is on another volume than the file. Windows reports no
node and no change time: there a file is compared by its size, its
time of the last write, its time of creation, and its attributes.
Every removal of a tree goes through open folders and never enters
another device (`fs_ops::remove_on_one_volume` for the purge and for a
trash that is off, `fs_ops::remove_as_copied` after a copy): it stops
at a disk, and the item that holds the disk stays listed until the
disk left. The purge takes
only the folders that have the name of an entry, so a disk mounted at
a trash location keeps its folders. A restore makes the folders on the
way from the root through open folders (`fs_ops::FolderOnOneVolume`):
a folder on a disk stops it, and the item stays in the trash until the
disk left. A restore makes no root that is missing. A trash that is
off removes no part of a folder that holds a disk. A discard on a
worker that a disk stops says so in its answer, and the removal waits
for the disk with no attempt spent. A volume can also sit in a folder
with no mount point of its own: a btrfs subvolume on Linux, which no
list of mounts names. Only a walk of the folder finds it, so the
planner does not look for it. The trash walks the folder on its worker
before the move and again after it, and refuses the folder. Nothing
moved until then, and the removal waits for the subvolume as it waits
for a disk. The walk passes over a subfolder that it cannot read. A
name or a place that the cloud changed is not one rename on this
device when the old or the new path is on another volume: the entry
is handled file by file, and each of those files ends with no action.
A disk that holds a copy of a synced folder is not that folder under
another name. A folder that this device removed takes no cloud file
with it whose row was out of sight: that file stays in the cloud and
comes back, as it does after a scan.
The root itself may be on any volume; a root that is away is the
matter of §Root identity. What the check does not see: on Linux a bind
mount of a folder of the same filesystem has the device of its parent,
and a btrfs subvolume has a device of its own and is left out.

**A cloud folder on a disk has the same boundary.** A disk that is
mounted at a folder of the cloud folder of the `filesystem` provider
is not part of the cloud folder. The provider leaves that folder out:
what the disk holds is no object, and what the disk hides is there
again when the disk leaves. Left out is not gone, and the engine is
never left to tell the two apart from a name that is missing.

- A listing names the folders that it left out, apart from its
  entries and in the same answer (`Provider::enumerate_with_left_out`).
  The reconcile walk takes such a name out of sight on both sides, as
  it does for a disk on this device: nothing at or under it is
  compared. Its index rows stay as they are, with no mark. This device
  still sees its own files under the name, so a file that is gone from
  here was removed here. A name that this device hides on its own (an
  ignore rule, a disk on this device) keeps the mark on its rows all
  the same: what was removed under a rule was not removed from sync.
  An entry of this device is under a left-out name by the rule of its
  folder for two spellings, or by the word of the provider. Where the
  listing says that its folder holds two spellings as one name
  (`LeftOut::folds_names`), a name that differs in case only, with no
  entry of its own in the listing, is under the left-out name by the
  listing itself. The two volumes can tell names apart in two ways,
  and the disk can leave between the listing and the comparison.
- A listing of a folder that is itself on the disk says so. It is not
  an error, which would fail the scan, and not an empty folder, which
  would read as a folder that the cloud emptied: a deletion to apply
  in `two-way`, and content that a `pull-only` mirror removes. A disk
  that is mounted while a folder is listed gets the same answer: the
  provider looks at the scope again after it read the folder. So does
  a folder that is reached through a link onto another device, whose
  path every other call refuses for good: a listing that fails would
  fail every scan.
- The feed reports no event at or under the mount point, and does not
  walk into one. A file of the disk that goes is no removal of the
  synced file that the disk hides under the same name. An object that
  a poll finds gone is looked at again with the mounts of that moment,
  so a disk that just covered it makes no removal.
- Before the planner works on an intent, it asks the provider whether
  it leaves the path out (`Provider::leaves_out`), and ends the intent
  with no action. The question is part of the volume boundary, so
  every check of the paragraphs above covers it: an upload, a
  download, a deletion, a rename, the files of a folder that appeared.
  The provider answers from the mounts of the host, on the tick
  thread, with no file read. One reading of the mounts says for 250 ms
  (`MOUNT_TABLE_MAX_AGE_MILLIS`) that a path is on no such disk. A
  path that a reading puts on a disk is asked about again at once: the
  disk can have left, and a late "yes" would end the upload of an edit
  for a folder that syncs again. A worker that reads the mounts for its
  own call holds no lock while it reads, so the tick thread never
  waits for it, and the newer of two readings is the one kept.
- A call that reaches the provider for such a path all the same (a
  disk that came after the reading) fails as transient, and the next
  try ends with no action. A path is on a disk when the path as it is
  written is at or under a mount point inside the cloud folder. The
  provider asks the mounts of that moment before it touches anything
  on the way to the path, so a volume that does not answer is left
  out too. A call that found no object looks at the scope again
  before it says so: "no such object" is what a deletion is applied
  on, and a disk that came while the call ran makes every object
  under it look gone.
- A path that reaches another device with no mount point of its own
  on the way (through a link, into a subvolume) is refused for good,
  as before, and so is a path that leaves the cloud folder through a
  link. So a btrfs subvolume inside the cloud folder has a limit that
  a disk has not. A listing leaves it out, but `leaves_out` and
  `leaves_out_under` answer from the mounts, which do not name it. Work
  for a path in it shows as work that failed, and the removal of a
  cloud folder that holds one is asked for again at each scan. No file
  in the subvolume is read or removed. A move whose source is on the disk is refused for good too:
  the engine then uploads the new path as a new file.
- A `pull-only` mirror removes a folder of this device as a whole. It
  waits while a disk is mounted inside the cloud folder of that name
  (`Provider::leaves_out_under`), as it waits for a disk on this
  device: the files of this device under the mount point's name are
  out of sync, not extra. When the provider cannot read the mounts,
  the answer is "not known": the mirror waits as for a disk, and the
  walk sets the name aside, asks no question, and walks its folder
  again 15 minutes later (`RECONCILE_UNREADABLE_RETRY_SECONDS`).
- A cloud folder that holds a mounted disk, at any depth, cannot
  leave the cloud: no removal empties it. The walk never queues its
  removal as a folder. It goes into the folder, and each file in it is
  judged alone. The listing that the planner of a folder removal works
  from does not name such a folder, only its files, and the provider
  counts a folder as removed when all that is left in it is on the way
  to a disk. A removal that named the folder again, or that failed,
  would have no end. A file of this device does not take the name of
  such a folder: `two-way` asks, and a `push-only` mirror waits for
  the disk to leave.
- An upload writes its bytes to a staged file in the nearest folder
  that the cloud has, through open folders from the cloud root down,
  each on the volume of the root (`fs_ops::FolderOnOneVolume`). It
  makes the folders that are missing at its last step, right before
  the rename that gives the staged file its name. So an upload that
  fails on the way, as on a disk with no room, makes no folder that
  anyone sees. Before the bytes it asks the disk for these folders one
  time, under a hidden name that no feed reports, so a disk that
  refuses them costs no bytes. A folder that comes and goes would be
  reported by the watcher of each device. This device would read it as
  a removal by another device, and send the files of the folder up
  again at once, for as long as there is no room. A disk that is
  mounted on the way gets nothing: the upload waits for it to leave.
  An upload whose folder a disk covers while its bytes are sent fails
  as transient. The object under the mount is out of sight, which is
  no conflict, and nothing is written on the disk. The staged file
  goes through the open folder, under the disk, so nothing of the
  upload is there when the disk leaves. It goes also when its folder
  has another name in the cloud by then, and then no folder is made at
  the old name. When the last step fails, the folders that it made go
  again, each while it holds nothing else. Only when it fails for room
  do they stay, for the next try. They stay empty in the cloud when
  the user removes the file here before that. Another device can
  remove the nearest folder while the upload runs, when it holds
  nothing but the staged file. The upload then starts again. A stop
  between that step and the rename leaves the empty folders, and the
  staged file, which no listing shows. The first listing after a day
  removes it. A folder with the hidden name that stayed goes in the
  same listing, or with the folder around it. The trash of a cloud
  folder takes a file by a rename only: a file on another volume is
  never copied into it.

When the disk leaves, a walk compares the folder again. The rows say
what each side held. An edit made on this device meanwhile goes up as
a change of this device, with no conflict copy. A file that the user
removed here meanwhile leaves the cloud: the cloud copy is what its
row last saw. Nothing else is deleted. The runtime gets each folder
that is left out from the walk, for either side, and the daemon log
names it one time. The feed of the cloud folder compares the mount
points inside it at each poll with those of the poll before, and
reports a disk that left as a change of the folder at its mount point
(`FolderMoved`), one time for disks stacked there, whatever spelling
of the root the list of the mounts holds: the engine walks the folder
that held it, with no
wait for the scan of everything. A reading of the mounts that failed
changes nothing. On this device, the watcher reports the mount point
when the disk leaves, and the daemon takes it for a folder that
appeared: it reports each file in it, and each one takes the mark off
its row. On Linux the watcher sees it in the list of the mounts, and
watches the folder again (`platform-abstractions.md`, `FsWatcher`). A
file that the user removes in the first seconds, before its row lost
the mark, comes back from the cloud.

### A removal that macOS does not report

FSEvents reports no removal of a file that had a second name (a hard link) once
and has one name left, and no change of its folder either. A write, a rename, and
a replacement of such a file are reported, and so are a removal while it still has
two names and the removal of its folder (measured on macOS 27.3). The index row and the missing file stay for
the next scan, which carries the removal to the cloud.

git makes each object and each pack under a temporary name, links it to its own
name, and removes the first one. So after a `git gc` the watcher tells of the new
pack and not of the old files. When a file came in `objects/pack/` or
`objects/info/` of a `.git`, the daemon looks which synced files of that
`objects/` are gone (`core/daemon/src/unreported_removals.rs`), 500 rows for each
tick, with no question to the cloud and no scan. Each of them is a settled
removal like one that the watcher reported, so the ignore rules and the checks of
a deletion hold for it too.

- The look begins when each `.pack` and `.idx` file that is in `objects/pack/` has
  its index row and no upload is owed there. The old packs hold the history in the
  cloud until the new one came. So the look waits for a report that did not
  settle, a scan that has still to list the folder, an ignore rule, or an upload
  that failed for good. The scan of everything does not wait for them: it removes
  what is gone, and a look that waits ends after two days.
- The local root is the adopted one before the look and after it, and that
  `objects/` is still a folder. While a disk is away, every file seems gone.
- Repositories take turns. A pack that comes during a look starts one more look
  after it. There is no look in `Suspended`.
- Other files have nothing that starts a look, and wait for the scan. So does a
  bare repository, whose folder is not named `.git`
  (`docs/product/what-syncs.md`).

## Another file with the same size and time

A package tool and an archive give each file one fixed time, such as the
26 October 1985 of npm. A new version of a small file often has the size
of the old one too, so the size and the time do not say that the file is
the synced one. The row of the sync index therefore holds the number that
the volume gives the file (`sync_index.local_number`, the inode, on Linux
with the time when the file was made), and the time of its last change
(§The same file can have other content, below). One type, `LocalVersion`,
carries the times and the number of one look, and every writer and reader
of a row takes it.

- **Another number makes the content decide.** A scan that finds a file
  with the size and the time of the row and another number queues a
  comparison (`PendingIntentKind::CompareContent`, the action `compare`
  in `vapor diagnostics`), in each mode. A worker reads the file. With the
  content of the row, the row takes the new number, and the cloud is
  asked nothing: an install that put a thousand equal files back while
  Vapor was stopped costs reads on this device only. While Vapor runs,
  each event asks the cloud about its file, as each save does. With other
  content the row loses its time, and the file goes the way of each edit:
  an upload, or in `pull-only` a download that puts the version of the
  cloud back.
- **Such a file is not the synced one for any other step either.** A
  removal in the cloud leaves it, an edit in the cloud keeps both
  versions, and it pairs with no rename, unless a worker read the synced
  content in it.
- **Only a volume that keeps the numbers gives any.** APFS, HFS+, and the
  file systems of a Linux disk do. FAT32 and exFAT make them up at each
  mount, a network share has those of its server, and Windows has none
  here yet. The number is empty there, an empty number says nothing, and
  the size and the time decide alone.
- **A first number compares nothing.** A scan writes it into a row that
  has none and whose size and time fit.
- **A restore reads nothing.** After the restore of a disk, or the copy
  of the sync folder to another one, each file has another number and
  none was replaced. The profile notes what gives the numbers: the number
  of the sync folder and the mark of its volume
  (`root_identity.local_numbers`). The times of the last change go with the
  numbers, because a restore gives each file a new one. The date of the folder is no part of
  it on a Mac, because `tar` and `rsync` can give the folder that they
  fill an older one. Each check of the root compares the note. Another
  answer takes the numbers off all rows in the write that records it, and
  a scan follows. A sync folder that takes no root marker gets no numbers. A check that finds no root marker, as when the disk
  just left, changes nothing. A scan can begin before the first check of
  a start. It then reads some files that nobody replaced, and removes
  nothing for that.
- **A hash that a worker read counts for that file only.** The answer
  holds the number too, so another file that takes the path before the
  answer is used is not taken for the one that was read.

**The same file can have other content.** A program can write into a file and
set the old time back (`rsync --inplace --times`, `touch -r`). The size, the
time, and the number stay. Two things still say that the file changed: the time
of its last change, and the report of the watcher.

*The time of the last change* (`ctime`) is a mark that the file carries itself.
The system sets it with each write, and no program can set it back. The row holds
it (`sync_index.local_changed_at_ns`).

- **Another time makes the content decide,** in the way that another number does:
  a scan queues a comparison, a worker reads the file on this device, and the
  cloud is asked nothing. So a write is found wherever the folder of the file is
  by then, also when Vapor did not run, and when a storm of changes became one
  scan. The move of a folder queues a scan of it, so it is found soon after.
- **The price is one read.** A tag, other permissions, a hard link, and a new
  name of the file itself move the time too, with no other content. The Finder
  gives a file a tag when the user opens it. So a thousand photos that the user
  opened while Vapor did not run are a thousand reads at the next scan, one time,
  and no request to the cloud. A new name of a folder above a file does not move
  the time, and neither does a read. The reads wait behind the changes of the
  user, and take the pace of the throttle state.
- **An act of Vapor costs none.** A download and a rename from the cloud give the
  file a name and a tag. The row takes the time that the file has after that.
- **A file that the user only opened is no version of its own.** Another device
  removes or changes it: a look at the content says that it is what synced, and it
  goes or gets the new version, with no conflict copy. When another device renames
  it, it takes the new name first, also when it holds an edit, and the look comes
  right after. The worker of a download looks at the file here when the transfer
  is over. It reads a file of more than 8 MiB (`HASH_STAGE_STEP_BYTES`) only for
  this, one step at a time, and asks the throttle state before each step. A hold
  keeps the new version staged, and it is not fetched again. The end of the daemon
  in the middle of that read is as one in the middle of the transfer: the next
  start fetches the file again. When another device puts a folder at the place of
  such a file, or a file at the place of its folder, a scan asks the user, as for an
  edited file.
- **A file that Vapor may not read is no failure.** A change of permissions moves
  the time too. The comparison of such a file ends with no try, and each scan asks
  one time again. When the file can be read, one look finds what changed.
- **It pairs nothing.** A file that got another name has another time, and it is
  the synced one by its size, its time, and its number.
- **Only a volume that keeps it gives any**
  (`fs_ops::volume_keeps_change_times`): APFS, and the file systems of a Linux
  disk. exFAT and FAT32 have none, HFS+ counts whole seconds, a share gives what
  its server has, and Windows gives none here yet. The row holds none there, and
  the report of the watcher is the only word.
- **A reader waits for the end of a step of it.** Linux moves this time in steps of
  some milliseconds. From 6.13 on ext4, XFS, Btrfs, and tmpfs give finer times. Two
  writes in one step, with a read between them, would leave the file with the size and
  every time that it had at the read. So each read that hashes a file notes its times
  first, and then waits until a write gets another one
  (`fs_ops::wait_for_the_next_change_time`). It is some 10 ms, and only for a file that
  changed in this step. When the clock was set back a moment before, it can be 100 ms.
  A download waits the same way before it lands. APFS counts in nanoseconds, so
  nothing waits on a Mac. ext2, ext3, and an ext4 disk with small inodes count whole
  seconds. They give a file no number, so each report counts there.

- **It says nothing of a file whose content is not on the disk**
  (`fs_ops::content_is_away`). iCloud Drive takes the content of a file off a full
  disk, which moves the time. A look at it would fetch it again, iCloud would take
  it off again, and each scan would do the same. The size and the date decide for
  such a file. When the content is back, one look finds what changed in the
  meantime. A row that is written while the content is away says 0, the time of no
  file, so that look comes there too. No test used a real folder of iCloud: the
  flag of the system cannot be set by a program.

*The report of the watcher* comes seconds later, and before any scan:

- When a report says that a program wrote into a file, its row loses the time
  at once, in the database. It keeps the number, which says only which file it
  was. From then on the content decides: for the upload that follows, for a
  version or a removal that comes from the cloud meanwhile, and when the row goes
  along with a folder that moves. That holds hours later on a device with no
  connection, and after a restart.
- A report that a file came to a path does the same where the volume gives its
  files no number. With a number, another file shows by itself.
- When the folder moved first, the row is still at the old path. The number
  of the folder says where that is.
- A report waits for its quiet window before Vapor works it. A download, a
  removal, and a rename from the cloud ask for such a report at their last
  step. A look at the file from before the report counts no more, and neither
  does the end of an upload that read the file before.
- A report in `two-way` about a file that is still exactly the one of its row, the
  time of the last change included, takes nothing off it and makes no upload:
  nobody wrote since the row was written.
- A report that only a time, the permissions, or a tag changed takes nothing
  off a row. Neither does one of a write of Vapor: it knows its own file by the
  time of the last change too, which no program can set back.
- It reads no file more than before: in `two-way` and `push-only` each report
  that takes the time off a row makes an upload, which reads the file and asks the
  cloud about it.
- After the restore of a disk no row holds a number or such a time. The scan takes
  both from the file that it finds, and compares nothing. The row notes that, also
  under a new name that the cloud gives the file. Such a time is no word that the
  file is as it synced, so each report of the file makes an upload, until a transfer
  or a comparison gives the row its time.

One limit is left from `1.0.0-alpha.2`. Its scan wrote the time of a file after the
restore of a disk as any other one. When a program then wrote into the file with the
old size and the old date, and nobody reported it, a later report of the file is
dropped. The file stays whole here, and the next save sends it.

The limits, on a volume that keeps no time of the last change: such an edit
stays on this device until the file changes again when a program makes it while
Vapor does not run, in a storm of changes that becomes one scan of the folder, or
when the folder above gets another name before Vapor works the report. One that
the system did not report yet can be replaced by a version from the cloud there. A
`pull-only` mirror does not put such a file back there. Windows gives no time of the last change that a program
cannot set, so such a write in the seconds after a file came down counts as
Vapor's own there.

## A name or a place that the cloud changed

A file or a folder that gets another name, or moves into another
folder, in the cloud becomes one rename of the same entry on this
device. A folder keeps everything in it, ignored files included. No
file is sent, fetched, or put in the trash, and the index rows follow.
The decisions are in
`docs/specs/2026-11-25-cloud-folder-rename.md`.

**Ids.** The provider trait carries an optional opaque id on a listed
entry, on a change, and on the outcome of a transfer
(`RemoteEntry::id`). The id stays with the object under a new name. A
provider gives one to every object (Google Drive), to every folder and no
file (a cloud folder on a disk), or to none.
The engine stores it and compares two of them for equality; it never
reads one. The sync index holds the id of each synced file
(`sync_index.remote_id`) and of each synced folder (`sync_folders`).
A file gets its id when a transfer of it ends. A folder gets its id
when a scan compares a folder that is on both sides, and at the first
transfer into it. The outcome of a transfer names the folders on its
way that it found or made (`TransferOutcome::folder_ids`). An upload to
Google Drive names only the folder of its file when another one walked
there a moment before. The engine
records the id of each one that the index knows nothing of: no id, and
no row under it but the one of the transfer. A folder whose
rows the index holds with no id for it keeps them to compare with: a
transfer can go into another folder that the cloud made at that path,
and its id would pair the old rows with that folder. Such a folder
gets its id from the next scan that sees it on both sides. When the feed
said that a folder left its path, and the cloud has a folder there again,
the old id goes: the index takes the one that a transfer into the new
folder names, and none when nothing names it. With the old id, the folder
at its new place would pair with the folder that this device has at the
old path. A download also records its folder when both folders, the one in
the cloud and the one on this device, are others than the index knows, and
the cloud is owed no move of it. The rows of the folder that left go at that
moment. A later record would take the rows of the files that came down since
along with them, and a removal of such a file would bring it back. An upload
leaves the record as it is: the feed may not have told yet that the old
folder got another name in the cloud, and its rows find it on this device. So
a file whose row was written in such a folder before the first download can
come back one time.

A scan can find the cloud folder at another path while this device cannot
follow it there as one rename: for example the new path is taken here, or
nothing shows which folder it is. The old path gives up the id in the same
step. The folder that this device still has there is one of the user from then
on, and no later rename of the cloud folder takes it along. While the cloud is
owed a move from the old path the id stays, because that move compares it. It
stays too when only the capitals of the folder changed: that is the same folder
here, and it follows in the same scan, or after the work that runs under it. A
move that the feed reports and that this device cannot follow ends in this scan
too.

Two rare cases are left, and neither loses a file. When both sides get another
folder at a path whose id went this way, the files that come down count as older
than their folder until the next scan: one that another device removes in that
time comes back one time. And a cloud folder on a disk can report a folder that
moved file by file, without the new folder. The files follow here one by one.
The old folder is removed some seconds later, and it stays when something of the
user is in it, for example a file that an ignore rule hides. It keeps the id
until the next scan, or until a new file of the user in it is in the cloud. When
a scan sees the cloud folder at one more place before that, the folder here
follows with the new file in it.

The row of a folder also holds what tells the folder of this device from
another one at the same path: its number on the volume
(`sync_folders.folder_here`). It is written with the id, and alone where the
cloud gives no ids. An upload into the cloud folder writes it again, for the
folder that this device had before the file was read: some programs save a
folder as a whole, as a new one that takes the name, and the user can also put
another folder there while the upload runs. A move of a file in the cloud writes
it too, when it ends: two folders of the user can change names, and then their
files go as moves. A move names no folder of the cloud, so the id stays, and a
folder with no row gets it from the next scan. When the number is not the one
on record, the folder is compared one time. A move writes nothing for a folder
that is no longer at the path when it ends. One order is left: the user gives
the folder another name while the last move into it runs, and takes the name
back. Until the next scan, a file that another device deletes in it comes back
one time. The number counts on a file system of this device: APFS and HFS+ on a
Mac, and the native ones on Linux. A Mac gives no number a second time (HFS+
can, after four billion), so the number alone counts there: a tool that gives a
folder an older time (`touch -t`, `rsync -a`) also changes the time when it was
made. Linux can give a number again at once, so the time when the folder was
made counts too. FAT32 and exFAT make such a number up at each mount, and on a
share it belongs to the server, so the row holds nothing there. When two
folders change names on such a volume and the user deletes or saves a file in
one of them at that moment, the version of before stays in the cloud until the
next scan. The same is true on Windows.

Before the first poll
of a profile the runtime hands every stored id back to the provider
(`Provider::restore_remote_ids`), which is how Google Drive knows the
old path of an entry after a restart. The ids are those of one cloud
root. The provider gets them when that root is ready and is the folder
that the profile adopted: while the root is missing or another folder
is at its path, the profile waits for an answer and hands over none.
A profile that takes another folder as its cloud root (an answer, or a
cloud folder path that the user set) forgets the sync index, and with
it every stored id and every move that the cloud was owed (§Root
identity), and the Drive provider drops the paths it knew. It also
withdraws every open question about a path, and every answer to one
that was not applied yet: such an answer would act on a folder that
its question was not about.

Google Drive learns the path of a new file at the end of its upload too, from the
answer. The feed alone does not tell it in time: it names an object one time in a
page, with its last state. A file that another device removes before the next poll
is in that page as removed only, and an id with no path is skipped. One gap stays.
A removal that a poll reads after the cloud has the file, and before the engine has
recorded the upload, is still found by the next full scan only. The same holds for
an upload with no answer. No file is lost in either case.

**The ids of a cloud folder on a disk.** The id of a folder is a digest of
the mark of its volume and of its number there
(`core/providers/src/filesystem/folder_ids.rs`). On Linux it is the number
with the time when the folder was made. A folder keeps it under another name
and in another place on the volume, and one that is made again gets another
one. So the engine tells a cloud folder from another one that only took its
name.

- **Files have none.** Programs save a file as a new one under the old name,
  and its number changes with each save.
- **The volume counts,** because the engine looks for an id at every path. The
  numbers of a volume count up from a small one, so after a copy onto another
  disk any folder can have the number that another one had before.
- **A cloned disk has the same ids.** That is right: with its mark and its
  numbers it holds the same folders.
- **No folder has an id** on exFAT, FAT32, a network share, and Windows. The
  files are the evidence there, as in `folder_here` above.
- **A cloud folder that came back from a backup**, or was copied, has other
  ids for all its folders. The scan writes them, and nothing goes because of
  an id: the rows of the files decide as before. Vapor compares the content of
  each file one time then, because another folder can hold a file of the same
  size and time with other content. When this device has other
  folders too, as after a whole Mac came back from a backup, the rows of each
  folder go. Vapor then compares each file one time by its content, and a file
  that only one side has comes to the other one, also when it was removed
  there just before.

The feed reports a folder renamed while the daemon runs as one
`Moved` change when it can tell the folder by its inode and its first
entries (§Remote to local); a rename that it cannot tell, and every
file, is worked file by file.

**The rename.** `remote_move::DeviceRenames` makes it, on the tick
thread, as a metadata operation. The old path must be on this device.
Nothing may be in work under the two paths of a folder: while a
transfer or a deletion runs there, the rename waits (**Work under the
folder** below). An upload, a download, a rename, or a deletion that
waits in the queue goes along to the new path in the same transaction,
and so does a move that the cloud is owed under the folder. A removal
that the cloud asked for and that waits under the old path is
withdrawn: a scan can have queued it for the same move, and the
comparison of the folder after the rename asks for the others again. A
file is renamed only when nothing is queued or in work for it, apart
from such a removal. In `two-way` it also has to be as its row tells, when the row knows the
time of the file. A save
of a few seconds ago, or of a time with no daemon, is not in the queue yet, and it is
work all the same: the save stays under the old name, and the old text comes down under
the new one. So a save here and a new name there at the same moment end as two files. The folders above the new path are made, and the
rename is a call that fails when the new path is taken, so nothing is
ever replaced. The index rows, the folder rows,
and the name aliases move in the transaction of the tick. Two callers
use it: the changes poll for a `Moved` change, and the reconcile walk
for a cloud entry whose id the index holds under another path (a feed
that lost its history). When a check fails, or the rename fails, one
log line says why and the device works file by file: for a folder a
walk of the folder that held it and of the one that holds it now, for
a file the removal of the old name and the download of the new one,
where the planner still turns a moved file into a local rename. A move
to a name that an ignore rule hides, or from one, is a removal or a
new entry, never a move in the cloud. That holds
for a move that the cloud is owed, for a move that an
upload or a download finds, and when both sides renamed the entry.
Vapor reads the rules when it would make the move, so a rule that
comes after the rename still stops it. The removal and the new entry
then do what any removal and any new file do in the mode of the
profile (`sync-modes.md`).

**One answer for each spelling.** The rules compare a path as the volume
of the local root takes its name (`name_collision::NameFold`): each
spelling apart, the two Unicode forms as one, or capitals too. The filter
asks the volume at each read of the rules, and takes the default of the OS
when the volume gives no answer. A rule and a path are both turned into a
key, and the globs compare the keys. So a path that the cloud, the
watcher, or the queue spells in another way than the disk gets the same
answer, and no look at the disk is needed for it. Two kinds of rule are
the exception (below).

- An ignore rule takes the widest key (`fold_name_fully`). Two names that
  only some volumes take for one share it, so a rule can hide one name
  too many, and never one too few.
- A `!` rule takes the key of the spellings that are one name on every
  such volume (`fold_name`).
- A key can lose what a wildcard names. `ﬁ` is three bytes and its key
  two, so `?` and a class count another number. `[!a]` names `A` and not
  its key. A star right after a letter can take an accent that is a
  character of its own (`Cafe*`). An ignore rule with such a wildcard is
  asked with the path as it is written too, in both Unicode forms, and one
  match is enough. A `!` rule with `?` or a class shows a name that is not
  ASCII only when both match.
- Most rules, such as `*.log` and `[Dd]ebug/`, lose nothing for an ASCII
  path, so it costs one match. The second one is there only for a rule with
  a negated class.

**Rules that tell two spellings apart.** A rule that is asked with the
path as it is written can hide one spelling of a name and not another:
`Cafe*/` hides `Café` and not `CAFÉ`, and `[!a-z]*/` hides `Photos` and
not `photos`. A `!` rule takes the narrow key, so `/*` with `!/Strasse/`
shows `Strasse` and hides `Straße`. On a volume that takes the two for one
name, a path is the hidden entry, and syncs in no direction, when the
rules hide it with the spellings of the disk put in. From the sync root
down, an entry that is here is judged with the kind that it has on the
disk: a link or a special file is no folder, and nothing below it is on
the way, so the planner meets it as under any name. The part that is not
here is judged as folders down to the last name, which is a file for a
transfer, and a file or a folder for a cloud removal of a path that is not
here. No download lands in the hidden entry, and nothing is sent from it.
In `two-way`, a scan that finds a synced folder under a spelling that such
a rule hides queues the removal of the cloud folder, except in the merge
after an answer about a root. In the one-way modes, in that merge, and
when no row under the folder is left, the scan reports a `collision` event
that names both spellings.

The disk is asked only when a rule with such a wildcard is in force, or
when an ignore rule names the path and a `!` rule brings it back
(`may_hide_another_spelling_of`). That is a check in memory, and the
built-in rules alone never pass it. A path of ASCII letters passes it for
fewer wildcards: `?`, a class with a member that is not ASCII, and a
negated class. The look is a question to the volume, then a read of how
the disk spells each entry on the way up, to the first one with another
spelling, and one `lstat` for each name down to it. An entry that is not
here yet, or is behind a link, says nothing of the folders above it. The
rename that follows a move in the cloud asks the same for the folders of
the new path, and is not made when one has another spelling here. The last
step before a download judges a path as it is written. So a download that
waited while the user gave its folder a spelling that such rules hide can
still land in that folder.

A change of only the capitals of a hidden name is nothing: both names are
hidden. The removal of the old spelling, which can wait in the queue from
before the rule, ends when the entry is here under another one that the
rules hide too. That holds while each folder above the hidden name is here
as the removal spells it. A folder that syncs and has other capitals here
leaves the cloud under the old ones as any folder that got another name
does. The hidden files in it go by the evidence below. A removal in the
cloud leaves a hidden entry here, and its row gets the mark that a scan
gives the row of a hidden name. A scan that lists a folder under a
spelling other than the one of the disk keeps the marks of its rows. A
removal of a name that the rules hide stays on this device: its row got
the mark when the rules came into force. In `two-way`, the expansion of a removed
folder leaves in the cloud each hidden file with no row and no record of
its upload, or with a marked row, and each folder that holds such a file.
In `push-only`, the folder leaves the cloud whole.

**Work under the folder.** A folder that gets another name in the
cloud while a file in it uploads, or just before a save in it goes up,
stays one folder on both sides. Two waits build that, and
`folder_waits::FolderWaits` holds them.

1. *Before the feed reports the rename.* The cloud has nothing at the
   old path, and an upload that made its folders would make the folder
   a second time. So an upload and a move name the deepest folder above
   the file that the sync index knows
   (`UploadRequest::folder_known`). A provider whose cloud has nothing
   at that path makes nothing and answers
   `ProviderErrorKind::FolderGone`. The probe of a deletion, and of the
   upload of a synced file, asks for the folder before it takes a
   missing object for a removal. It asks in the way that it looked for
   the object. The look for a removal walks from the cloud root, so
   with Google Drive it costs one request for each level of the folder.
   The probe makes these requests only when the object of a synced file
   is missing. A deletion whose object left after the probe looks again
   a moment later. An upload makes no request for the guard that it
   does not make anyway, so a new file in a synced folder costs none.
   All work under that folder then waits, with the reason
   `FOLDER_NEWS_WAIT_REASON`, and the feed is read at once. The guard
   asks for no walk.
2. *From the report until the rename is made here.* A transfer or a
   deletion that runs under the folder ends first. An upload to a cloud
   folder on a disk stops at its next step, because its folder left;
   Google Drive lands the object in the renamed folder. New work under
   the old and the new path waits (`FOLDER_RENAME_WAIT_REASON`), and a
   scan leaves out both paths. The removal of a folder above one of the
   two waits too: the files that the rename takes out of that folder are
   still in it. The removal of a file above the new path does not wait,
   because the cloud has a folder under that name now. A file that the cloud moves into the folder that waits
   is not renamed on its own, because that would make a folder at the
   new path. The comparison that follows the rename brings it. When no
   work is left, the tick renames the folder in one step, with its index
   rows and the work that waits. A comparison of the folder follows. A
   scan that pairs a folder by its id, with work under it, waits in the
   same way. The user can remove files of the folder while it waits, and
   the first files that the index knows can be among them. The folder is
   still the entry when the queue holds the deletion of each indexed
   file that is gone from it, up to the first one that is there. It is
   not when the queue holds the deletion of the folder itself, or when
   the folder can be at another path on this device. One of its first
   files there is enough for that, with the size and the time of its
   row, so a copy of the folder counts too. The paths are then worked
   file by file.

| Wait | `two-way` | `pull-only` | `push-only` | It ends |
| --- | --- | --- | --- | --- |
| For news of the folder | Yes | No: nothing goes up | No: a save makes the folder again at once, as the tree of this device says | When the feed reports the rename or the removal of the folder, or of one above it, or when the cloud is seen to have the folder there again; else with a read of the feed that began 5 minutes or more after the wait, or with a scan that compared the folder |
| For the work under the folder | Yes | Yes | No: the cloud object is moved back | With the rename; else 5 minutes after the end of the work that ran at the report |

A read of the feed ends a wait when it ended with no error, also when it
names nothing about the folder. It must begin 5 minutes or more after
the wait: one that began before can miss the rename, however late its
answer comes. An answer that asks for a scan of every folder ends no
wait, because it does not name what it missed: the feed lost its place,
or it is a new baseline. That scan ends the wait. A feed that does not
answer ends none at any time, so a device that was asleep or offline
hears of the rename before it makes the folder. A scan of the whole
scope ends a wait that began before it, except for a folder that it did
not look at: it listed the folder above in the cloud with no error, and
a folder that it found under another path has its rename by then. A scan
that lists the folder at its path in the cloud says that the folder is
back, so the next rename of it has the guard again. After a wait that
ends with no rename, the two paths are worked file by file, and a save
makes the folder. A save that waits is on this device the whole time, so
the wait costs time and no data. When the feed reports the removal of
the folder, a save in it makes the folder again, because keeping data
wins; a walk then compares the folder, and the files that did not change
leave this device with the removal.

*What stays, by decision.* A scan ends the wait also when it could not
list the folder that the renamed folder went into. A wait that stayed
for each incomplete scan could have no end, where the feed never
answers. It needs both at the same time: a feed that is silent, and a
cloud folder that cannot be listed. The user can then see two folders in
the cloud. The one with the old name holds the files that were saved in
that time, and the one with the new name holds the other files and the
earlier version of the saved ones. No file is lost.

The waits count no try, they are never in the count of blocked work,
and `vapor status` shows the reason of each. A later report that
touches a folder that waits is made after the one that waits, in the
order of the feed. The records are in memory. After a start, the scan
of the start pairs the folder by its id, and a save that goes up
before the scan gets there meets the first wait again. In a cloud folder
on exFAT, FAT32, or a share no folder has an id: after a start, the files
of a folder that got another name while Vapor was stopped are worked file
by file (**Ids** above).

**A move of this device that the cloud makes late.** Google Drive can
make the move of a file after its answer was lost. The file at the old
name can be back by then: an editor keeps the old text in a copy and
writes the file new, and the save goes into the object before the move.
Nobody renamed that file. So in `two-way` this device records each move of
a file by its cloud object, in the tick that plans it, and the request
goes out when that tick is saved. The record holds the op-id of the move,
the path of the file that had the object, and the path of the file that
asked (`move.unrecorded.<hash of the id>` in `state_entries`). With no
record, everything goes as for a rename by somebody else. A move ends on
record when its outcome is known:

- the answer says that the cloud made the move, refused it, or took it
  back;
- the feed or a scan finds the object where its row is, and no file is at
  the old path here;
- a listing that was asked for 24 hours after the end of its job, or later, shows
  the object where its row is. A path of the move with queued work, or with a row
  that names no object, keeps the record. So does a move that is still out. An
  object has 4 moves on record at most.

Each move ends for itself, so an earlier one with no answer stays.

Six places ask the record before a file here follows the cloud:

- a change of the feed, also one that names the new path only, as Google
  Drive sends after a start;
- a scan that finds an object under another name than its row;
- a download that would become a rename of a synced file on this device;
- the last look before a removal in the cloud takes a file to the trash.
  The feed can say "removed" for the old name and nothing else, when the
  copy went up as a file of its own before the move was made. The answer
  of an upload can also come after the feed, and write the row again;
- a file at the old name, before it goes over another object there. The user put it
  there after the move, and the row still tells of the object that moved. The old text
  in another object is a file of another device then, and no base of the file here. Both
  stay;
- the second look of an upload at its name, when it finds an object that the index has
  for another file. Any open move of that object counts there, whatever its tag says: a
  save that lands after the move puts its own tag on the object.

When the move is on record, the file loses its row and goes up again, and
the object is compared with what this device has at the new name. A rename
by somebody else is followed, also while a move has no answer: another
device writes an op-id of its own, and the site of Google Drive leaves the
one that the object had. That holds when this device hears of the rename
first. When it looks at the old name before that, it cannot tell the
rename from its own late move: the file goes up again one time, and both
names stay.

*What a user can see.* The object under the name of the copy holds the new
text, so the copy ends as two files, one of them a conflict copy with the
old text. A copy that the user removed in that moment comes back with the
new text. A file that the user renames and renames back at once can end as
two files with the same text, one under each name. When somebody removes the
file in the cloud while the move is on record, the file goes up again one
time: it has a new object then, which no move on record is for. The removal
of a folder in the cloud takes the files of that folder with it, and asks
no record.

*What stays.* A slow upload of the file can answer after the late move, and
the row of the file then loses the id of its object to the copy. When the
user renames the folder of the file in that same moment, the record still
has the old path, and the file can go to the trash of this device. Its text
stays in the cloud under the name of the copy. The same can happen when nothing
tells two equal files apart (§Local to remote, item 14): a move takes the
object of a file whose folder just got another name, and its answer is lost.

**A move of this device into a folder in the trash.** Google Drive takes a move into a
folder that is in the trash, and answers with success. So a move asks for its folder after
the answer, and the object goes back when that folder left. A move with no answer cannot
ask. Two orders lead there:

- Another device replaces the folder that the move names, in the seconds before the move
  lands. Whatever moves is in the trash then: a file, or a folder with everything in it,
  also what the other device saved there a moment before.
- The first move gets no answer. The user moves the folder on, and removes the one that
  the move named. Google Drive makes the first move after that.

Every device reads this as a removal by somebody. So the Google Drive provider keeps a
record of each move that gives an object another folder, as it does for a compared
deletion (§The end of a compared deletion), in the same place. It holds the id of the
object, its place before the move, and the op-id and the folder of each move with no
known outcome: 16 at most, without the ways back. It stays within the length of an entry
of `state_entries`: the oldest way back goes first, and never the move whose op-id the
object has. The provider reads the object by its id at the next poll after a move with
no answer, and when the feed shows the object with the op-id of a move on the record. A
look at an object with that op-id takes the move off the record, so a move has two looks
at most. Any other change of the object costs no request. The feed can show the object
while a request of this device works on it, or right before one, as when a late move
lands close to a newer one. The feed shows that one time only, so the record remembers
it, and one look follows when that request is over. This device can hear of the page
before that look: the file leaves it for some seconds then, and comes back.

The object goes back to its place before the move only when all of this holds: it has the
op-id of a move on the record, it is in the folder that this move names, nobody put the
object itself in the trash, and that folder is in the trash. When its own folder left too,
the folder that its path names now takes it, and is made again when there is none. When
another object has its name, it gets the name of a copy next to it (`~conflict-replaced`),
as after a compared deletion. A folder that only got another name or place keeps the
object, as it does after a move with an answer. An object that a person moved out of the
cloud folder stays there.

*A late move of something that was removed.* Each move takes its object out of the trash.
When the first move of a folder gets no answer, the files can go up again one by one into
a new folder, and the old one goes to the trash. The late move then brings the old folder
back, next to the new one with the same name. The older folder takes the name, and each
file of the new one would read as removed. So no removal ends a record. When a look finds
the object with the op-id of that late move, and another live object has its name, the one
that came back gets the name of a copy. It does not go to the trash again: one to two
seconds after a folder, Google Drive also brings back the files that were removed from it
before, and nothing tells them from new ones.

The way back, and the name of a copy, is a move like each other one. It has an op-id of
its own (`<op-id>-home<time>`), it goes on the record before its request, and it asks
for its folder after the answer. When that folder left too, the next poll finds the
object and goes on. Google Drive can also refuse the request, for a minute or for hours,
and a read before it can fail. So the next look rests for 5 seconds, and after each
failure in a row twice as long, up to an hour. Only a request that went out counts as a
try: a device with a bad connection, or one that was away for days, spends none, and its
record stays until the object is back, for 30 days at most. After 32 tries, which last
for about a day, the record ends. The object stays in the trash of Google Drive then. A
warning in the log names its path and says to take it out by hand within 30 days,
because Google Drive removes it for good after that.

The record ends when the answer comes and the folder was there after it, when Google Drive
refuses the move, when a look finds the object in a folder that is there or where another
act put it, and when the object is gone for good. With earlier moves still open, the record goes on with those. It
ends 24 hours after the last request, with one more look, or after 30 days while Google
Drive cannot be reached. A new name in the same folder leaves no record. The engine has a
record of its own of a move that is out (`move.unrecorded.<hash of the id>`), for a stop
of the daemon before the one of the provider is stored: the first tick of the next start
tells the provider (`note_unrecorded_move`).

*What a user can see.* When another device removes the folder that a move named, between
the landing and the first look, the object comes back although that device removed it
with the folder. Google Drive does not say when a folder went to the trash, so the two
orders look the same, and keeping data wins. When the folder was still there at the
look, the object belongs to it from then on: somebody who removes that folder later
removes the object with it, as after a move with an answer. A folder that goes back out
of the trash can hold files again that the user had removed from it in the last 30 days,
and so can the folder with the name of a copy. When the look fails, or more than 8
objects wait for one, the engine can hear of the page first and send the files up again:
the folder is at both places then. In the one-way modes the provider keeps the record
too. A `push-only` mirror then moves or removes the object again. When another device
gives the object another place before a late move lands, the object goes back to the
place that this device knew.

**A removal of this device that got no answer.** Google Drive can carry out a
removal after its answer was lost, and the daemon can stop between the request
and the answer. The file can be back here by then: the user puts it back from a
copy, or its folder gets another name while the removal waits for its next try,
and the removal leaves the queue with that move. Its row still says that the
file synced, and the object is gone. Nobody else removed it. So in `two-way`
this device records the removal of each file by its cloud object, as it records
a move: `removal.unrecorded.<hash of the id>` in `state_entries`, written in the
tick that sends the request, which goes out when that tick is saved. The record
ends when the answer says that the cloud removed the object, or that the object is
at its place, or when the ignore rules stop the request before it goes out. Each
request ends for itself, so an earlier one with no answer stays. The answer that the
cloud removed the object ends all of them. No error ends one:
the provider can fail after the removal was made. The record also stays when this
device drops the removal, and when it brings a newer version of the object down: the
request can still land on that one. So the feed ends no record either. An object that
no row has can be on its way down at that moment.

A record with no answer ends when a scan lists the object at the path of its row, 24
hours after the request or later. Google Drive carries out no request that is older,
so this one removed nothing. The record says of each request whether it is still out.
While it is, no listing ends it: the device can sleep before the request goes out. The
24 hours of a request begin when its job ends and nobody heard the outcome. That is so
for an answer that does not say it, for a job that ended in a panic, and for one that
the daemon gave up, for the merge of two new cloud folders or for the answer to a
question about a root. A start does the same for each request that was out at the
stop; for a removal, the first tick with a ready cloud root does it. Each request has a time of its own. The records of moves and of saves (§Conflict
handling, "A save of this device that the cloud makes late") say the same of each
request, and an upload is out over all its parts, also while it waits between two of
them. The age alone ends nothing: a
device that slept for some days hears of the removal later than that. Nor does a scan
that did not list the object, because it can have left out the folder, for example
under a mounted disk. The record also stays while work is queued for the file. So a
record lives until a listing shows the object, which is up to 48 hours on a device
that runs. After a removal that landed, no listing shows it. Then the record goes when
no row names the object any more, with the first new record after 30 days.

The record is asked before a file here follows the cloud on the word of its row:

- an upload that finds nothing, or another object, at the path;
- a scan that finds another object there, before the row takes its id;
- the feed, when it names a move of another object to that place, before the row takes
  its id. Another device can use a name in between that this device never had, and the
  feed tells of the last step only;
- a download when it lands over the file, and one that would become a rename of it;
- a download that finds the content of the last sync in another object, before the row
  takes its id;
- a removal here, also of a file in a folder that the cloud removed.

When the object of the row is not at the path and its removal is on record, the
file loses its row and goes up as a new one. Another object at the name is a file
of another device then, and both stay. That is so too when the file here is a new one
in a new folder and the row is of the file that went: a save on the word of that row
would go over the other object. With no file here, the removal is tried again, and it
takes only the object that the row names, as each removal does. A folder that somebody
made again goes when nothing is in it. The record only keeps a file:
with none, everything goes as for a removal by somebody else.

All of these go by the id in the row, so no row is written after half a look. The last
look before an upload asks for the object and for its hash. When the first of the two
fails for now, the look failed, and the upload looks again after the wait of a retry. A
hash counts for the object that the same look found, and a provider that gives the hash
with the object gets no second request. Else a file whose text is in the cloud already
could count as synced with a row that names no object, and a removal on record that lands
later would take the file here.

A row can still name no object: another file has the object now, a `push-only` upload
sent nothing for bytes that the cloud held already, or the write of the id failed. The
next scan that lists the file gives the row its id, and so does the next upload of it.
When the object left the cloud before that, the file follows the cloud and goes to the
trash of this device, also when a removal of this device that had no answer took it:
nothing tells that removal from one by somebody else then.

An id names one object, so the row that gets it takes it from the row that had it.
With a file at that other path, the row there stays and names no object. So does a row
with the mark of a name that left both sides: it is no row of its path already. Else it
goes: its object is at the new path, as after a rename here whose answer was lost. A
removal that still waits for the old path has nothing to take then, and an equal file
that another device puts there stays and comes down.

The row can go at any moment, also while an upload of the file is on its way. The
guard of a `two-way` upload rests on the row that its plan read. So the upload asks for
the row again right before it sends. When the row is gone or holds another hash, the
upload is planned again with what is there now. A removal asks for its row again in the
same way.

The object at the name can change while an upload is on its way too, before the feed or a
scan tells of it. So the guard names the object that the last look found, where the cloud
has ids for files (`provider-onboarding.md`, `SameObject`), and an equal file that another
device put there is another object. When that guard fails at the begin, the upload is
planned again. When it fails later, the upload looks at the name one more time. Both looks
ask the record. With no removal on record, and with the object of the row gone from the
cloud, the upload goes over the equal object, as each edit does ("Another file gets the
name of a save that waits"). This ends: each try takes the id of now, a second guard that
fails later keeps both files, and a plan that fails at its begin waits longer each time.

When the removal lands on a version that nobody compared, the Google Drive
provider takes the object out of the trash again (§The end of a compared
deletion). It does that before the engine hears of the removal, so other devices
keep the version also when this one did not have it yet. When this device sent the
file up again first, the object comes back as a copy next to the new one. That can
happen when one page of the feed names more than 8 such objects, or when the
request that takes one out fails.

*What a user can see.* When another device removes or renames the same file while
the record is open, the file goes up again one time. With a rename both names stay,
and each further rename of the object leaves one more copy. When another device puts an
equal object in the place of the file while the record is open, and the user edits the
file here, the edit gets a conflict copy. The record is there also for a removal that
never reached the cloud.

*A stop with a removal out.* Another device can save the file between the look of the
provider at the object and the request that follows it. The record of the provider for
that is on the disk with the next save of a tick, and a crash can come first. The record
of the engine is there before the request goes out. While the request is out, it holds
what the look saw too: the cloud path, the kind, the size, and the hash. The first tick
with a ready cloud root after the start tells the provider of each removal that was out
(`note_unrecorded_deletion`), and the provider opens its check, or goes on with the one
that it stored. A removed folder has such a record too, because a new file of another
device can go with it. That one ends with its job: a folder keeps no file here. A
profile that takes another cloud folder before that tick tells nothing: the object was
in the folder before. When two removals of one object were out, the check can count one
too many. It then waits up to a day longer. A path that is too long for an entry leaves
the record of a file with no look, and gives a folder none.

A removal can end, or be put off to the next start, in the moment of a stop. No tick
hears of it then, so its record says that it is out, and the provider is told. It keeps
a check for up to a day, and in that time it can undo one removal of that object by a
person or another device, as after a lost answer.

*A limit.* An object that a `cloud-only-files` answer names has no record of the engine.
When the daemon crashes right after the request for it, before the next save of a tick,
and another device changed the object between the look and the request, the new version
stays in the trash of Google Drive for 30 days. The user can take it out there.

*A cloud with no ids for its files* (a cloud folder on a disk) has no such record.
The removal is a call on the volume there, and its answer is not lost. After a stop
between the call and its record, a file that is back stays, and a new one of another
device stays next to it.

**Priority.** When both sides gave one entry another name or place
before either synced, one side has priority and no time is compared.
The side that changed is the side whose path is not the path of the
index row.

| What changed | `two-way` | `pull-only` | `push-only` |
| --- | --- | --- | --- |
| Only the cloud | Renamed on this device | Renamed on this device | The cloud object is moved back |
| Only this device | The cloud follows | The local change is undone | The cloud follows |
| Both | This device's name stays; the cloud object is moved to it | The cloud's name stays; the entry of this device is renamed to it | This device's name stays; the cloud object is moved to it |

When the provider gives the moved object an id, and the index holds
another id where it holds the entry, the cloud moved another object:
one that took the old path after the entry left it. Nothing pairs,
and the device works file by file. Nothing pairs either when the index
holds no id there to compare. A folder that a transfer made or brought
has its id at once (**Ids** above), but for a folder that holds only
folders, which no transfer may have named in time. So this holds for a
folder whose rows came before its id, and for one that a move of a file
made on its way:
until the next scan sees it on both sides, a cloud rename of it goes
file by file. The folder here is a new one then, and the old folder,
when it holds only files that the OS wrote, goes to the trash with them
(§Directory and symlink semantics).

A folder that this device holds at the old path is the entry when it is the
folder that the index knows there (**Ids** above), whatever the user did
with the files in it: a change or a removal of a file here goes to the cloud
under the new name. Another folder at that path is never the entry, also
when it holds the same files, as a copy from a backup does. It keeps its
name and goes up, the index rows under the path go, and the cloud folder
comes down under its new name. Both folders stay, and no file goes to the
trash. A row says nothing about a file that the user put at its path while
the row waits there for a move that the cloud is owed, or while a folder on
the way is another one than the index knows. Such a file is a new one and
goes up, and it stays at its path when another device moves the files of the
old folder one by one. Every removal on this device that rests on a row asks
for that (`DurableStateDb::row_behind_a_cloud_removal`). When the cloud has a
file at the place of a folder, and a folder in it is another one than the
index knows, the user is asked, as for a folder that never synced.

There are two gaps. Google Drive takes an upload into a folder that the
provider found up to 5 seconds before by its id (`FOLDER_WRITE_TRUST`), and
when another device moved the folder in these seconds, a new folder whose
file goes up then counts as the moved one. So does a new folder that a
download lands in before the changes feed names the move of the cloud folder:
a download trusts a folder for up to 60 seconds (`FOLDER_ID_TRUST`). The new
folder then follows the move with all its files, and each file is compared
there, so both versions stay.

A folder that another device puts in the trash in that time is no gap.
Google Drive takes a write for an object in the trash, and makes a new file
in a folder in the trash, and answers both with success. So the provider
asks after each upload and each move whether the folders above the object
are still in the cloud folder. When one left, the write did not land and
the index gets no row for it. The removal that the feed then reports finds
a file that the index does not hold as it is, so the file stays on this
device and goes up again. An edit wins over the removal of its file alone
in the same way. A file or a folder that moved into such a folder goes back
to where the move found it, with everything in it. The move of a folder is made
again when the target folder is there. A single file is moved again too, or its
old object goes to the trash and the file goes up as a new one. An upload into
a file that left can be on top of a version of another device that no one saw:
the check of a replaced version (§Conflict handling) runs for it all the same,
and the copy goes into the cloud root when no folder is left for it.

An upload with no answer cannot ask that, and Google Drive can still make it
seconds later. A look at the path then finds the file with the op-id of that
upload, and it can trust the folder above from up to 60 seconds before
(`FOLDER_ID_TRUST`), when the feed has not told of the folder yet. So the
provider remembers the op-ids of the uploads that got no answer. When a look
finds one of them, the upload is in the file, and a second look reads each
folder up to the cloud root. When a folder left, the path holds no file, or the
one of the new folder, and the save goes up again. A start hands the op-ids of
the upload records to the provider (§Conflict handling, "One writer and a stop
after its upload", and "A save of this device that the cloud makes late"). No
other look sends a request more.

Where the volume does not tell the two apart, the files are the evidence.
The folder is the entry when one of the first 16 indexed files of that path
is in it as it synced, when each of them is at its place with any content,
or when the index holds no file under that path. With none of the indexed
files in it, the deletions in the queue say that the user emptied it, but
only while nothing else that syncs is in it. In each other case nobody can
say which folder it is, and both stay. A copy of the folder counts as the
folder there. It follows a move, and when another device removed the folder,
the copy goes to the trash of this device.

When the folder at the old path is not the entry, or nothing is there, the engine finds the entry
that this device renamed in the folder of the old path: one entry that is new to the index and holds what the
index rows of the old path describe (for a file its size and time, for
a folder its first 16 indexed files, each a file at the same place
under it, 12 of them with the same size and time). Two candidates, or none, mean no pairing,
and the device works file by file. On a volume that folds case, an
entry of the right kind whose own name is another spelling of the old
name is the entry, and no other entry is looked at: this device
changed the capitals, and an edit in it does not make a copy of it
next to it the entry. An entry that this device moved into another
folder is looked for among the new paths in the queue: the uploads,
renames, and scans that this device queued for it, and for a folder
each folder above them, with the same evidence and the same rule of
one candidate. A `pull-only` profile does not look there: its queue
holds the work that undoes the move of this device, and the mirror
goes file by file.

A scan meets the two places in an order of its own, and the queue
names the place of this device only after the scan compared the
folder that holds it. So a whole-scope scan holds a cloud entry whose
id the index holds at a path that is gone from this device, when it
finds no entry that is the same one and this device has no entry
under any spelling of the cloud's name: the entry is left out of the
comparison of its folder. The rows of a name that left both sides stay
too, when the folder or a row at or under the name holds an id. When the scan has compared every other
folder, it lists the folders of the held entries again, on the
workers and under the caps of the throttle state as for any folder,
and compares the held entries and no other. An entry that this device
moved is in the queue by then and pairs; an entry that does not pair
is worked file by file. At its end the scan forgets the rows that it
held, unless this device has an entry at the name again, a move that
is owed to the cloud holds them, or a queued upload of a new file can
be one of their files. A scan holds at most 1 024 names
(`RECONCILE_HELD_NAMES`), each one path in memory, and a held entry
keeps a place for the rows that it pairs with; past that number it
works on what it finds at once. Only a whole-scope
scan of a profile that sends the moves of this device to the cloud
holds entries. The scan of one folder in `two-way` keeps only rows of names
that left both sides, with a mark, and past its end (the end of this
section).

What a scan holds is in memory. A scan that yields to the throttle or
to `Suspended`, or that stops for the provider and keeps its place,
keeps it and goes on later. A held folder whose listing fails at the
second look is set aside as at the first, and a later scan of it
works its entries file by file. A scan that is dropped (a stop of the
daemon, a listing that ends it with an error, an answer about a root,
a scan of one folder that runs in between) drops what it holds, and
the rows that it held stay in the index: a later whole-scope scan
pairs them or forgets them at its end, which after a restart is the
scan of the start. While a whole-scope scan holds the rows, a
file that is put back at the old name exactly as it was synced reads as a
file that the cloud removed, when its upload is planned before the scan
ends. The
copy here then goes to the trash, and the cloud copy is at its new
name and comes to this device. The scan of the start holds other work
back, so this needs a scan that runs next to other work.

A move of the cloud object is owed, not made at once, because no
provider call runs on the tick thread. The engine writes a row in
`name_carries` (where the index rows are, where the cloud object is,
and the path on this device) and queues one intent for that path. It
writes no row when a path of the three is one that the cloud cannot
hold, or when another row has a path at, under, or above one of them:
the two moves would take the same index rows or the same cloud
object. The device then works file by file. The
executor makes the move with one `Provider::move_object` before it
plans any intent at or under the path, moves the index rows, removes
the row, and queues a comparison of the folder. An intent for a path
under the cloud's name waits for the move. A rename in the cloud of an
object that a row still has to move takes the row to the new cloud
place, and the move goes from there; when the cloud gave the object
the name of this device, the row goes and the index rows follow. The
rename finds the row by its cloud path, or by the path of its index
rows when it comes with the id that the index holds there (a scan
that finds the object by its id, or a feed that a start gave the ids
of the index).

Two moves can need each other. The cloud has a folder at a name that
another folder has on this device by now, and the first one is inside that
one: `in` in the cloud is `in/in` here. A move of `in` to its place here
would put it into itself, and the folder above cannot get the name before it
is free. So the object goes back to the place of its index rows first. The
name is free after that, and the move of the folder above takes the object
along. All work under `in` on this device waits for the first move, with no
limit on the tries: a file sent before it would leave with the wrong folder.
A comparison, a download, or a deletion that ran when the feed reported the
folder is about the wrong files, and it is planned again. What was over by then stays as it is:
a file that both folders have under one name is kept in both versions, and a
file that had gone up into the folder comes back with it as one more copy. When
the folder above already waits for the name, its move makes place and is found
again after this one.

A cloud folder on a disk can report the first move late, after a sleep. The
index has the object at the place of its rows by then and nothing at `in`, so the
report is no news, and the folder that is `in` here keeps its name.

When the place of the rows is taken, or its folder left the cloud, the move ends
as one that the provider refuses. The rows go then: this device has the entry at
another place, and with the rows it would read what the cloud has there as its
own removal. A move is also refused when each side put one folder into the
other one: no order of moves gives both sides the places of this device. A
provider refuses a move of a folder into itself for good, never as an error that
can pass, and the two folders are compared file by file then.

While the row is there, the walk leaves the three paths out of its
comparison, so the two names do not read as two entries. A walk keeps
the index rows of a name that left both sides while a row holds them,
or while a queued upload of a new file has the name and the size of
one of their files: they can be the rows of an entry that this device
moved, and they pair it when the cloud's rename is reported. A later
walk forgets them. When the provider refuses the move (the object is
gone, or the name is taken in the cloud), the row and the index rows
of the old path go, and a walk compares the folder as one that never
synced, which keeps the data of both sides. This is the mechanism that
carries a change of spelling (§Directory and symlink semantics); it
takes its three paths from the row.

Content is not part of this. A file that got a new name and new
content keeps both versions as before, a deletion follows the sync
index, and a file where the other side has a folder asks. A cloud
rename of a folder that this device removed brings the folder back
under its new name, because the index row of the old path is no
evidence for a deletion at the new one.

A removal at the new path is another case. Both sides can give an entry
the same place, as when the user moves a folder, another device moves it
back, and the user moves it back too. When the user then removes a file in
it, the index row can still be at the place before. In `two-way` the
deletion finds no row at its own path, so it asks the index for the id of
the cloud object at that path. When the row of that id is at a path where
this device has nothing, the row comes to the path of the deletion, and
the deletion goes on as any other: it waits for an upload that can be the
same file under a third name, and it removes the object only when the
object is exactly what the row last saw. "Nothing" is what a look at the
old path says. A folder that cannot be read, a link, a disk that covers
the path, a file that a rule or a disk hid, and a move that the cloud is
owed there all leave the row where it is, and the cloud file then comes
back. A file that the user changed at the new path, before the row came
there, keeps both versions, because its content was compared with
nothing. A single file that no number of a folder proves has no row while its
content is compared, for a few seconds after the feed said where it is. A
removal in that time finds nothing, and the file comes back. A mirror needs no
row: `push-only` removes what is at the path, and `pull-only` brings the file
back.

When the user removes a folder, the cloud folder can hold files that have no
row there. For such a file a row at another place counts only when it lies
under the place where the index has the removed folder, by the id of the
folder: this device had the file in that folder then. A file that another
device moved into the folder, and that this device had elsewhere, comes
down. So does each such file when the index does not know the id of the
folder.

Only a deletion that the watcher reports asks for the id. A scan that finds
a cloud file with no row at its path, and no file here, downloads it. So the
file comes back when Vapor did not run while the user removed it, and when
the user removed so many files of one folder at once (200 within 2 seconds)
that a scan of the folder takes the place of their deletions.

The row does not say which file was at the new path. So when the user
removes a file, another device moves it in the cloud, and the user makes
and removes another file at exactly that place, the cloud file goes too,
to the trash of the provider: the user did remove it, at its old path.

For the same reason the scan of one folder does not forget the rows of a
name that it finds on neither side, when they hold an id: the feed may
still say where the cloud has the entry. It marks them. For the name itself
a marked row says nothing, like a row from before an ignore rule hid the
file: a file that the user puts back at the name goes to the cloud, and one
that another device puts back comes down. The rows go after a read of the
feed that began after the scan, once no change of this device and no
deletion waits in the queue, and 5 minutes after the last scan that did not
find the name (`RENAME_HALF_WAIT_MAX_SECONDS`) at the latest. At most 1 024 such names
wait (`RECONCILE_HELD_NAMES`), and past that number the oldest go at once.

### Another file gets the name of a save that waits

The user saves a file, and before the save is up another device gives its name to another
file: two files trade their names, or a program puts the old file aside and writes a new
one. What the cloud has at the name then says nothing of the file here, also when it holds
the text that synced last, or the text of the save. This is about `two-way` and a cloud
that has ids for files (Google Drive): the object at the name has another id than the one
in the row.

The look before the upload then asks the provider whether the object of the row is still
in the cloud folder (`Provider::has_object`), under any name. One in the trash is not, and
neither is one whose folder is there:

- It is there. Both texts stay: the save gets a conflict copy, and the file here takes what
  the cloud has at the name.
- The row names no object, because another file here has that object now. Both texts stay.
- It is gone. The upload goes over the object at the name, as each edit does. There is one
  exception: an upload of this device into that object is on record for the other file, for
  example because its answer did not come yet. It could land over the save, so both texts stay.
- The provider does not answer. The upload fails and is tried again later, as after each
  look that fails.

**A save that is on its way.** The upload writes by the id of the object, so the text lands
in it also when another device gave the object another name or folder a moment before. The
answer of the write names the place (`TransferOutcome::left_its_name`). Nobody can tell yet
what that object is: the file under its new name, or the backup of a program that removes it
some seconds later. So the upload stays on record under the id of the object, with the text
that it brought (`upload.unanswered.<hash of the id>`, §Conflict handling, "A save of this
device that the cloud makes late"). While the row of the object holds that text, the file
goes up again when the object leaves the cloud, and when another object has the old name. A
new name for good ends as one file with no copy. The record ends as the others there do, with
a scan that lists the object more than 24 hours later. That is up to 48 hours on a device that
runs, and longer after a sleep.

**The name of a save that comes back.** The object with the save goes, and the file here has the
name of the backup by then (`notes.txt.old`), which says nothing to the user. The record keeps the
path where the user saved the file. When another file is at that path, or is on its way down to it,
the file here is a second version of that one: it gets the name of a conflict copy, it goes up under
that name, and the usual question comes (§Decisions). It keeps the name that it has in these cases:

- Nothing is at that path, and this device knows of no new file there.
- The file holds another text by then, or another save of it went up after that one.
- A rule hides the copy or is not known yet, or the local root is in doubt.
- The path does not fit into the record, or the new name fails. A name can be too long for a copy.

**When another file holds that save already**, nothing comes back. It is the file at that path, or
a conflict copy of it. The worker that asks the cloud about the backup also reads that file here,
whatever its size, and asks the cloud for the content of its object. When both are the save, and the
file did not change since, the backup goes to the trash of this device, as the other device asked.
In every other case, and when somebody does not answer, the save comes back.

No text gets lost by this rule, but there can be a file or a copy too many:

- A file that somebody removes on another device while the record is there comes back one time.
- The backup of the other program can come back one time too, as a second conflict copy,
  when that program removes it before the first one is up. When the user removed the file here
  before this device heard of the new name, it comes down under the new name and can come back
  one time.
- A new name for good ends as two files with the save, one under each name, when this device
  hears of the name while the upload still runs. That needs a large file or a slow connection.
- A person gives the file a new name for good while a save is on its way, somebody makes a new
  file of the old name, and the renamed one is removed within a day. It comes back as a conflict
  copy of the new file, although the two can have nothing in common.
- Two files that trade their names while a save of one is on its way end with one conflict
  copy more.

One order is not covered. When the other device makes a backup of a whole folder, the object
itself has the name and the folder that it had, so the answer says nothing. The save goes with
the old folder then (`docs/tasks/core.md`).

The question to the provider costs one request, and one more for each folder above the
object. It is asked only when another object with one of the two texts is at the name, so
never for an ordinary save. An object that this device made for the same file, in an upload
whose answer was lost, is no other file: its tag is on record for the path.

Until the upload asked, the object at the name is not taken for the file by the plan of the
upload, by a scan, or by a download that brings one of the two texts. That ends when the save
is up, when the file here goes, or when it is as synced again. A scan that met such a save
also does not give the file the new name of the object in its row, when it finds that one
later. The feed is the exception: when it names a move that is made here already, the row
takes the id of that object.

The file here also does not follow its old object to the new name while it holds such a save:
that can be a backup which goes some seconds later (§A name or a place that the cloud changed,
"The rename"). One hole is left. The file follows all the same when its row knows no time of the
file here and the save is not in the queue. The row knows none after the user saved the file
again while its upload ran, and in rare orders after a removal that waited. The save is not in
the queue in its first seconds, or after a crash in these seconds, until a scan finds it. When
the feed tells of the new name first, or a scan compares the folder of the new name first, the
file gets that name with the save in it.

A file that has only another date is no save. It holds the text of its row, so it takes the
object at the name, or what that one holds, with no question and no copy.

So two files that trade their names while both saves wait can each end with a conflict copy
next to them, also when all texts are equal.

## A name or a place that this device changed

A folder that gets another name, or moves into another folder, on this
device becomes one move of the cloud folder: one `Provider::move_object`
for the folder with everything in it. No file is sent, and none is
removed and made again, so the folder keeps its id in the cloud and
another device gets one rename (§A name or a place that the cloud
changed). It holds on every provider that can move an object, with or
without ids, in `two-way` and in `push-only`. A `pull-only` profile
sends nothing. A file that is renamed alone is a move of its cloud
object, as step 14 of §Local to remote says.

**How the folder is found.** The watcher reports a renamed folder as a
folder that left and a folder that came, and a scan after a stop of
the daemon sees the same two. Two intents can pair the names, and both
ask the sync index (a file at the gate asks two ways):

- The deletion of the old name, when it is planned. It looks at the
  folders next to the old name for the one that is new to the index
  and holds what the index rows of the old name describe. It needs no
  hash and no answer of the cloud, so it comes before any file of the
  folder is looked at. It finds a folder that was renamed where it
  was.
- The first file under the new name that reaches the upload gate. The
  index is asked for the same content under the same file name in a
  folder that is gone from this device, and that folder is the old
  name when the file is at the same place under it. It finds a folder
  that moved into another folder. The place is part of the question,
  so a tree of many files with one content (empty files) pairs as any
  other. The index is read one time in a tick for one content and
  name, 4 096 rows of that content at most.
- A file at the upload gate whose content pairs nothing: a file that is
  new, or one that changed. Sent first, it would make the folder in the
  cloud, and the move to that name would be refused. The old name is a
  folder whose deletion is queued and that is gone from this device,
  and the new one is a folder above the file that is new to the index.
  The file waits for the move as the other files do, and goes up after
  it, or one by one when the move is given up. The gate reads the
  newest 4 096 queued deletions (`QUEUED_DELETIONS_READ`), one time in
  a tick, from an index that holds the deletions only, and keeps the
  newest 256 folders among them (`QUEUED_FOLDER_DELETIONS_KEPT`): with
  no deletion queued it reads nothing. The window counts every queued
  deletion: the expansion of a folder deletion queues one for each of
  its files, and enough of them push an older folder deletion out of
  it. A folder deletion that is not seen pairs nothing, and the files
  under the new name then go one by one. The gate tries the topmost of
  the folders that are gone, since the expansion of a folder deletion
  queues its subfolders too: a subfolder that the user moved out before
  the removal of its folder pairs nothing at the gate, and its files go
  one by one. After a stop, the walk at the start queues the
  deletion of the old folder before it lists the new place. The
  deletions of the files that the old folder held wait while the walk
  runs (§Local to remote, item 14), so the walk queues the files of the
  new place first, and the gate pairs the folder before a file leaves
  the cloud.

The evidence is the one of a name that both sides changed: no index
row is under the new folder, the old one is gone from this device, and
the first 16 files of the index rows of the old name are under the new
folder, each a regular file at the same place, and 12 of them at least
with the same size and time. A folder with fewer rows needs the same
share, rounded up, so one to three rows need all of them. Each of
those files is reached through folders of the new folder itself: a
file behind a link is none of its files. A file among those 16 that
left, or more than a quarter of them that changed, means no pairing.
A second folder that could be the old name, or the new one, means none
either. A file that changed goes up after the move, as an upload into the
moved folder.

Names, sizes, and times do not prove a folder. A package tool and an archive
give each file one fixed time, and a new version of a package can have files of
the same sizes next to the old one. So two more things count:

- **The number of the folder on its volume** (`sync_folders.folder_here`).
  Where the index has it and the volume tells folders apart, a folder with
  another number is another folder, also one with the same files. A copy whose
  original is gone goes up file by file then.
- **The content, one time.** Where no number says that it is the folder
  (exFAT, FAT32, a share, Windows today, or a folder that no scan and no
  transfer saw before), the worker that sends the move first reads the files
  that the pair rests on: the first 16, or each file when the cloud moved the
  folder too. With another content in one of them it sends no move, and the
  two names are worked file by file: the object at the old name can be one
  that another device kept, and an upload to the new name would replace it.
  When the cloud moved the folder too, a file that changed or left here ends
  the pair as well. So on such a volume a folder that both sides renamed, with
  an edit in it, becomes two folders. After the move the rows are at the new
  name without the time of the file here. The comparison that follows reads
  each file one time, on a worker and at the pace of the throttle. The same
  content gets its time back, and other content is an edit and goes up. A file
  that was found by its size and its time is compared in the same way.

When another folder took a path, the older rows under it describe the files of the
folder before (`sync_folders.another_since_ms`). They are no evidence for a
removal in the cloud: a copy from a backup can have the same files, and the user
put them there. The first transfer after that, an upload or a move from the new
folder or a download into it, records the folder. While the cloud folder is the same
one, it also asks for a scan of the folder. The row of the transferred file counts from
then on. The scan renews the row of each other file that both sides have, and a file
that only this device has goes up. When the folder gets another path first, its older
rows go, and the files are compared as ones that never synced. When the cloud folder
left the path and this device has another folder there, the old rows go too. A disk
that covers the path is no other folder: the rows of the files under it stay.

A program can empty a folder and make it anew, as `git pack-refs` does with the one of
the branches, and then the next file can come from the cloud. So a download records
the folder that it lands in, and each folder above that one. With no record, each
later version of the file would leave a conflict copy, and a removal in the cloud
would leave the file here. An upload to Google Drive often names only the lowest
folder. A new folder above that one is on record after the next download into it or the
next scan. A stop between the landing and the record leaves the index as it was, and
the download runs one more time.

When both sides gave an entry the same new name and no number proves it, the two
are compared as a pair that never synced, which keeps both versions where they
differ. While the cloud is owed the move of a folder, the number at its old path
stays the one of that folder, also when another folder there goes up. A file that
the user changed just before its folder got another name loses its time too
(§Another file with the same size and time).

A file at the gate that has the size and the time of its row in the old folder
and another content ends the pair at once. A cloud object is told in the same way:
a scan that finds another id at the path of a synced file compares the content,
also when the size and the time are the same. One case is left: when only a scan
sees that a folder was replaced by one with files of the same names, sizes, and
times at the same path, the size and the time count, as in each scan. After a whole disk came back from a
backup, each folder has another number. The files of a folder that gets another
name before the first scan of that device are read one time and move one by one,
and nothing is lost.

A folder that an ignore rule hides, a
folder on another volume, and index rows that were out of sight take
part in none. Neither does a name that the cloud cannot hold, or a
folder with a name at, under, or above a name of another move that the
cloud is still owed. The files of a pair are read one time: the answer
is kept until an intent at, under, or above one of the two folders
completes, and the next file of the folder costs index reads only.

**The move.** The pairing writes a row in `name_carries` (the index
rows and the cloud object are under the old name, the folder of this
device is under the new one) and queues one intent for the new name.
It sends nothing. An intent at or under either name then makes the
move before it is planned, whichever is planned first, and the others
wait for it. Three checks come before
the request. No other intent is in work at, under, or above one of the
two names: such work was planned on the index rows and on the cloud as
they are, and it records its outcome by its own path. The move of a
single file counts by the path that it takes its cloud object from
too. That work can be a large upload that takes an hour. One intent
asks, and its answer stands for all that waits in the queue under the
two names, except for work that waits for a reason of its own. It is put
off together, and it is due again in the tick in which that work ends, or
after 30 seconds when a restart or a pause came between. So it takes no
turn from the uploads of other folders meanwhile. No upload is on its way to the new name: it makes the folder in
the cloud, and a move to a name that is taken is refused. And the
evidence still holds, read one more time. Where the provider has ids,
a worker then looks at the cloud folder under the old name before the
request. It must have the id that the index holds for the folder, or,
for a folder with no id in the index, hold each of its first 16
indexed files that has an id, with that id. A file that this device
holds under another name than its cloud name is left out. Another
object, or nothing in the index to compare it with, means no move. The
request names the folder that the look found, so another folder that
takes the old name after the look does not move. A look that finds
nothing ends the move, on every provider. In a cloud that is no folder of
this device, a folder with no id in the index moves in two steps in
`two-way`. The look at its files moves nothing, and gives the id that the
cloud has for the folder. The engine
plans the move again at once, with that id, so the move is on record
before its request goes out, like each other one. The id is kept in
memory only, for this one move. Where the cloud has no id for
a folder, as on a network share, nothing tells the two apart, and the
cloud can change the folder in the time between the look and the move.
While the move is owed, no
file takes the cloud object of an index row of the folder as its own:
a copy of one of its files, made somewhere else, is sent as a new
file.

The index rows move with the outcome of the move and never before it.
The cloud can have the entry under its new name before the outcome is
here. Neither side has the old name then, and a scan keeps the rows under
it, because they go to the new one.
The write that records the move also moves the rows and the ids of the
folders, withdraws the deletions that wait under the old name and the
uploads that wait under the new one, and queues one comparison of the
folder. The comparison finds what the rename did not say: a file that
changed is sent, a file that is new is sent, and a file that left is
removed from the cloud on its index row, which followed the folder. A
folder of many files costs one move and the listings of its folders.

**When the folder does not move.** The cloud refuses the move when the
new name is taken there, and when no folder is under the old name any
more. In the second case another device may have given the folder
another name that the changes feed has not said yet, and the files of
this device would make a second folder in the cloud. On a provider with
a feed the move waits, as the move of a file does: one settle window,
at most `MOVE_SETTLE_MAX_DEFERRALS` times, with the feed polled at once.
The other intents at or under the two names wait with it. A rename that
the feed reports in that time takes the move to the new place in the
cloud. The waits are counted in refusals of the move, not in time, so a
pause or a `Suspended` throttle, which try nothing, spend none of them,
and nor does a request that never reached the cloud. A change of only
the capitals of a folder waits the same way: the cloud object is under
the old spelling until the feed says otherwise. A refusal of a move
that the feed took to another cloud place while the request was out
answers a move that is no longer owed: nothing is removed, and the
intent is planned again from the row as it is.
A look at the files of a folder with no id in the index that does not
find one of them waits one settle window too, with the feed polled at
once: another device may have removed or renamed that file. The next
look comes when a read of the feed that started after the refusal has
answered, or after `MOVE_SETTLE_MAX_DEFERRALS` windows when no read
answers. It leaves out each file whose removal from the cloud the feed
put in the queue, and its refusal is final. The files left need the
same share as the pairing of a renamed folder (12 of 16, rounded up
for fewer): with fewer, the look refuses, and the folder goes file by
file. The first look leaves out no file: a removal in the queue is a
reason to look again, not to move. When another folder is at the old
name by the time of the second step, the refusal counts as one of the
look: the files are asked one more time, and after that the folder goes
file by file.
After the last wait, or at once for a name that is taken, the executor
removes the `name_carries` row and leaves the index rows where they
are. In `two-way` and in `push-only` each file
goes on as a move of its own into the folder that has the name, where
its name is free there. In `two-way` nothing is replaced; a `push-only`
mirror overwrites a file of that name there that holds other bytes. The
same holds when an upload was on its way to the new name, when the
evidence no longer held, and when the look of the worker found another
object under the old name. When the cloud has no folder under the old name, the folders
that hold the two names are compared too: that scan has both listings.
A pair that was given up is not tried again while the index rows of
the folder are under the old name, so a refusal costs one request and
not one for each file. It is tried again when the index can no longer
pair it (no row under the old name, or a row under the new one) and a
later rename makes the pair again. The daemon keeps 1 024 such pairs
at most, in memory.

**An answer of the cloud from before the move.** A scan asks for the
lists of its next folders, and a page of the feed is read on a worker. The
move can go out in that time, and the list or the page is read after the
move has its answer. It shows the entry at its old place then. Read as it
is, that is a rename by another device, and the entry would get its old
name back on this device. When an older save of the file landed late in
the same moment, that text came down at the new name, and the newer one
went to the trash.

So each question to the cloud and each move has a number from one counter
(`order_ticket`). The daemon notes each move of an index row to another path,
by this device or because it followed another one (`MovesMade`). An answer
with a lower number does not say where the entry is:

- **A list:** the scan does not compare the name at which the list shows the
  entry, nor the name that the entry has now. The id of the object tells the
  entry, so another one at the old name is compared. With no ids, the name, the
  size, and the time tell it.
- **A list of a folder that moved, or of one under it:** it is not compared at
  all, and the folder is walked again at its new place. So it is when this device
  follows a folder to another name or place, and a scan that runs or waits was to
  find it at the old path.
- **A page of the feed:** a change that takes the entry back to a place that it
  left counts as a change of that path alone. The work on it asks the cloud what
  is there.

A rename that another device made in the same moment comes later: with the
next page of the feed, or with the next scan. Each list is read one time, so a
scan ends also while somebody renames in the folder again and again. A folder
gets one more walk for each list that was older than its own move. The notes
are in memory only, and they go when no older question is under way: a stop
ends every question too.

**A stop of the daemon.** The `name_carries` row is durable, and the
wait for the feed is not. A daemon that stops before the move is made
makes it after the next start. One that stops while the move waits for
the feed tries the move again after the start, with all its waits. A
daemon that stops after the cloud made the move, and before the write
that records it, finds no folder under the old name at the next start.
Where the provider has ids and the index holds the id of the folder,
the worker then looks under the new name: a folder there with that id
is the move that was made, also when the feed has not reported it yet.
No request is sent, the index rows follow the folder, and the
comparison of the folder finds each file as its row describes it, with
no hash. A folder with no id in the index is not known this way. Its
rows follow it when the feed reports the move. Otherwise the move is given
up after its waits, and the comparison finds each file under the new
name on both sides with no index row: in `two-way` and in `push-only`
it compares each one time and transfers nothing. The rows of the old name describe a name that neither side
holds, and are removed as such. They are never read as deletions of
the files under the new name.

An upload can find that the cloud holds its bytes already, and end after
its file left with the folder. Its index row then takes the size and the
time that the file had when it was hashed, so the row still tells the
file under the new name. A file that is at the path with another size or
time gives the row no time, and is compared again.

**When the cloud changed the same folder.** A folder that the cloud
removed is not under its old name, so the move is refused, and after
its waits the files of this device go to the cloud under the new name:
a rename is no deletion. A folder that the cloud gave another name is
not under its old name either. The move waits, and the index rows
stay, so the rule of §A name or a place that the cloud changed pairs
the two names when the feed or a scan reports the rename of the
cloud.

**A download into the folder.** A download keeps its staged file in the
folder of its file, so a folder that gets another name here takes the
staged file along. The move of the folder waits for a download in work
under it. A download whose folder left makes no folder at its end, and
it is planned again with no try counted. The move then removes the
staged files that the folder took along, by their exact names under the
new name of the folder, when no link is on the way there.
The name of a staged file follows from the device, the profile, and the
queue row of its download, so the move finds it from the queue, also
after a restart, and two profiles on one local folder never write one
staged file.
After the move, the comparison of the folder downloads the file under
its new name.

In `two-way`, a download into a folder that is not on this device,
while the index holds other files under that folder, waits: the folder
can have another name here that the cloud is not told of yet, and a
download now would make the folder again under its old name, so the
move would be given up and the folder would be in two parts on both
sides. An index row that an ignore rule hid does not count: its file
left sync, and no move of it comes. The check runs when the download is
planned, and again when it gets its place among the transfers, because
the folder can get another name while the download waits for that
place. The wait counts no try, its reason is in `vapor status`, and the
download is planned again from 3 up to 30 seconds. It ends when:

- the folder is back;
- the index holds no other file under the folder, because the user
  removed it. The deletion of the folder does not wait for the downloads
  that wait here, and it keeps each cloud folder that one of them brings
  a file into that never synced here;
- the move is owed, and the download then carries it;
- 5 minutes went by since the first wait of this download in this run
  of the daemon. The time does not start again for a download that then
  fails for another cause.

After the wait the download goes, and makes the folder where it has to.
A waiting download takes only the places of the planner that other due
work leaves, because the work that ends its wait is in the same queue.
One that is due for 5 minutes takes a normal place.

Only the engine makes the folder of a download, never the provider. The
worker of the download makes it before the provider starts, from the
highest folder that was not there at the check, and none above that one.
So a folder that gets another name after the check is not made again:
the download fails with nothing written, and it is planned again with no
try counted and no warning.

A download makes no folder when its plan finds no object in the cloud.
When the object leaves after the plan, or the provider does not start
the download for another reason, the engine removes the folders that
this start made, from the deepest one up, while they are empty. A folder
that another download in work goes into stays until that one ends. The
removal goes into the cache of own writes (§Loop prevention), so the
report of the watcher is no deletion of the user, and a folder of that
name in the cloud stays. That cache belongs to one profile. Another
profile on the same local folder takes the removal for an act of the
user, as it takes each change that a profile makes there, so an empty
folder of that name can leave its cloud.

A `pull-only` mirror puts back what this device does not hold, so its
download does not wait, and `push-only` downloads nothing.

## Conflict handling

This section describes the **`two-way`** policy. In the one-way `pull-only`
and `push-only` modes there is a declared source of truth, so divergence is
resolved in favor of the authoritative side with no conflict copy (see
`sync-modes.md`). Keep-both remains the default because `two-way` is the
default mode.

This section owns conflict *creation*. Everything after a copy exists:
notification, listing, and resolution as a `conflict` decision through
`vapor decisions` and the app surfaces: lives in `conflict-resolution.md`.

When local and remote versions of the same path diverge (both sides modified, or rename collides with an existing name), the default policy is "keep both; never silent overwrite." Concrete mechanics:

- **Winner and loser.** The side whose provider op-id completes first retains the canonical path. The losing side is renamed in-place to a derived "conflict copy" path. On the device that detects the conflict, that is its own edit: the local version moves to the copy, named with this device's `deviceId`, and the cloud's version comes down under the original name. With more than two devices, each losing device makes its own copy, so N concurrent edits leave the file plus N-1 copies, all of them one `conflict` decision.
- **A first contact.** With no index row nobody won a race: two full folders meet, or both devices made a file of one name. The version with the newer modification time keeps the name, and both stay. When this device has the newer one, its upload waits for the older one to come down (`OLDER_VERSION_WAIT_REASON`). The download lands that one as a copy named `{stem}~conflict-older-{timestamp_ms}{ext}`, with the time at which it was written in the name and at the file, and the file here goes over the cloud's with the usual guard. When the older version left the cloud, the upload goes at once. When something stops that download, the cloud's version has the name, as at every other conflict, and the file here goes up as a conflict copy. That is so when the download is blocked, or when this device has no room for it and it came into the queue 10 minutes ago or earlier. As long as nothing comes down, a program that saves the file under its name again gets one more copy. A download that waits behind many others is not stopped. The upload takes it to the front of the queue and waits for it. A time decides about the name only: never about a deletion, and never where a row says which side changed. The version of the cloud keeps the name in these cases:
  - The times differ by two seconds or less, or the cloud's is not known. A time before March 1973 counts as not known, because an archive that knows none gives 1970.
  - This device wrote the object itself, by its op-id. It synced before, and its row went for another reason, such as two names that somebody swapped in the cloud.
  - The file is in a `.git`. Its files say together what the repository is. A bare repository has no `.git` in its path, so its files count each for itself, as everywhere.

  Vapor does not send the time of an edit. So for a file that Vapor put into the cloud, the time there is the one of its upload: an edit of 10:00 that went up at 10:30 is newer than an edit of 10:05 here.
- **Suffix template.** `{stem}~conflict-{device_id}-{timestamp_ms}{ext}` where `{stem}` and `{ext}` are the original basename split at the last `.`, `{device_id}` is the device identifier persisted once at first run under `vapor.json`, and `{timestamp_ms}` is the event time in UTC milliseconds (monotonic-within-device).
- **Device identifier.** Made at first run from the host name: the part before the first dot, normalized to `[a-z0-9-]`, then `-` and four random characters, so two devices with one host name still write different copies. The value is written to `vapor.json` as `deviceId` under the configuration lock and is never regenerated; a later change of the host name does not change it.
- **Collision-avoidance fallback.** If the derived conflict path is taken, append `-{seq}` starting at `2` and increment until free. A path is taken when something is at it on the disk, and when the queue holds work about a file of that name, such as a copy that still has to come down. Two names that differ only in capitals count as one in the queue, because a volume can take them for one. Fallback template becomes `{stem}~conflict-{device_id}-{timestamp_ms}-{seq}{ext}`.
- **Rename-during-conflict.** If the loser is renamed by the user or remote during the conflict write, the conflict copy still lands at the resolved fallback path; the user-initiated rename becomes a separate follow-up intent through the normal scheduler.
- **Deletion against a change.** If one side has deleted the path while the other side has a modified version, the modification wins and is written to the original canonical path (no conflict suffix). "Delete wins" is never the default: data preservation always wins over deletion, and no modification time is compared to decide it. A local copy that is exactly what the index last synced is not a modification: when its cloud object is found gone at upload time (a watcher reported the file again just as the cloud deleted it), the deletion applies here through the executor's own guard and the trash instead of a re-upload that would undo it and whose own events the feed would read as echoes. An upload the user asked for (the merge after a root answer) carries `approved` and is never read that way. A change that lands in the cloud after a deletion read the object, and before its request, wins too: the provider removes only the object that the deletion compared, and the changed object stays and comes down (§Local to remote, item 13).
- **Determinism.** All inputs to the suffix (device_id, timestamp_ms) must be derivable from durable state or event metadata, so the same conflict replayed on the same device produces the same conflict path across daemon restarts.
- **A stop between the two steps.** The local version is first set aside under a temporary name that carries the original name, and the cloud's version is then downloaded under the name. A daemon that stops between the two loses nothing: the next reconcile walk finds the set-aside file, and its comparison of the folder leaves the name alone. A file or a folder that a removal with the trash off set aside comes back the same way. When nothing is at the name, the file goes back there and is compared again, so the empty name is never read as a removal made on this device. When the name holds other bytes, the set-aside file gets its conflict-copy name. In `pull-only` the file always gets its conflict-copy name, which the mirror sends to the trash, and the cloud's version comes to the name. A name too long to fit in the temporary name is not carried there. The walk then compares the empty name as usual: the cloud's version differs from the index row, so it comes to the name and no removal is read, and the set-aside file becomes a conflict copy named `recovered-file`. The same happens with no stop when the name has no room for the one of a conflict copy (from about 200 bytes): the edit of this device that lost ends as such a file. No question asks about it. It stays on this device, whatever the rules say, because a rule can hide the file that it was (`waits_for_a_name` in `path_filter.rs`). When the user gives it another name, it is a new file.
- **A copy after an upload race.** When the upload of this device loses the race, the tick removes the index row of the path, queues the download of the cloud's version and the upload of the copy, and saves. Only then does the local file move to its conflict name, and work at either name waits for that rename. A daemon that stops before the save keeps the file at its name with its row, and the upload runs again. One that stops after the save keeps the file at its name with no row, and the download that waits keeps both versions.
- **One writer and a stop after its upload.** A daemon that stops after an upload landed and before it recorded the outcome finds its own write in the cloud at the next start, and the user may have saved the file again by then (while no daemon ran, or in the seconds after the start). Both sides then differ from the index row, and that is no conflict: the upload read the local file, so every later save is newer than what the cloud holds. The engine knows such a write by a record of its own. In `two-way`, the tick that sends an upload writes the record of the local path into the state database: the op-id of the upload and the content hash of what it sends (`state-schema-migrations.md`). The next outcome of the path removes it. A try that lands nothing because its file changed, while it was read or after its hash was read, takes its own op-id out of the record, so a file that a program keeps writing does not push an earlier upload that landed out of the record. An upload that the engine stops before it asks the provider writes no try. An upload that found no folder at its begin leaves the record too. One that landed, and whose folder was not in the cloud after that, leaves only the hash of what it sent, with no op-id, and the row gives up the time of its object. When the folder comes back, or another device puts a copy of it in its place, the object there holds what this device sent. A copy carries the tag of who made it, or none, so its content decides: another object than the one of the row, which the index has at no other path either, counts as an earlier save of this device when it holds that text, while a file is at the path here. That ends with the next outcome of the path, and when the cloud shows the content of the row again. With no file here, nothing of that counts, and what the cloud has comes down. One limit that a user can notice: when another device saves that very text again on purpose in this time, the file here goes over it, and the text is in the version history of Google Drive. The record holds the hash that the planner read, and a provider commits only bytes with that hash (§Local to remote, item 12), so an object that an upload of the record made holds what the record says. The record lives next to the index row of its path: whatever removes a row removes the record of its path, and a row that moves to another path (a folder that got another name on either side) takes the record with it, with its times. A cloud object holds an upload of this install with no recorded outcome when its tag is a recorded op-id of that path, its hash is the recorded hash, and the index row holds another op-id and is not newer than the record. A path with no index row has had none since the record, since a row never leaves without its record: that is the first upload of a new file, and it is proved the same way. The upload gate then sends the local file over the object, guarded by the hash of the object, also when the file holds the content of the last sync again; a download of the object fetches nothing and queues that upload instead. Only another writer makes a conflict: another device or another install (another op-id), a program that kept the tag and wrote other bytes (another hash), a program that moved the object of another file here (an op-id recorded for another path), an older object that came back with its old tag (a row newer than the record), or a writer that slipped in before the guarded write (the guard catches it). With no proof, the pair is compared as before, and the newest save and the write that landed are both kept, as a copy named after this device: an upload of an older build; a state database that was set aside (the records go with it); a path with a line break in its name, or one too long for an entry of the state database (it gets no record); and a record that could not be written (the log has a warning, and the upload goes all the same). One limit goes the other way. Two uploads of one path land and neither outcome is recorded, and later a restore in the cloud brings back the object of the first one, with its tag. Both uploads are newer than the index row, so the record proves the restored object, and the newest save goes over it instead of a copy. The restored content is an older save of this device, and the backup that it came from still holds it. A version restore in Google Drive does not bring back the tag; a restore from a backup of a cloud folder on a disk that keeps the extended attributes does. It takes two lost outcomes and such a restore. A deletion reads the record too: a file that the user deletes after such an upload, while the daemon runs or while none does, leaves the cloud when the object is exactly what the record says (§Local to remote, item 13). The record is part of the transaction of its tick, and the upload leaves only once that tick is saved, on a disk as on Google Drive: a kill of the daemon while the upload is out does not lose the record. The state database writes its log to the disk at checkpoints and not at each commit, so a loss of power can still take the last saved ticks with it. Such an upload then has no proof, and both versions are kept. A name that an ignore rule hides loses its records, as its row loses its weight: a file removed under the rule was not removed from sync. The provider is told of the write that landed either way (§The check after a Google Drive overwrite).
- **A guard that fails while the upload is on its way.** A guarded upload whose cloud object changed before the commit lands nothing. The refusal does not say what the object holds now, so the engine reads the object one time, on a worker, and the upload gate judges it. What the planner knew of the object counts no longer, and neither does the index row: the one base is what the refused upload was to replace. The same bytes as this device sends are no conflict: another device sent the same edit, the index row takes the object as it is, and nothing is sent. An object that still holds what the upload was to replace was written again with the same content, so the upload goes one more time, and its guard names the object that is there now. When a removal of this device is on record for the object of the row, another object with that content is a file of its own, and both stay (§A name or a place that the cloud changed, "A removal of this device that got no answer"). An object that is gone is a deletion against a change, so the edit goes to the cloud as a new file. An object that holds an earlier upload of this device that no index row recorded gets the newer save, with a guard. A folder under the name is a file against a folder, and the walk of the folder above decides. Other bytes keep both. An upload that goes out again after that look has a guard too, and a second guard that fails keeps both, so a file that another device writes again and again never holds this device in a loop.
- **A late move of this device.** Google Drive can make a move after its answer was lost, and an upload that found the object under the old name would write into the file that has it now. A move changes no content, so the guard also reads the name and the folder of the object: when they are others and the object got the tag of a move of this provider since the upload began (it knows its last 512 moves, in memory), the upload lands nothing and is planned again as in the item above. When somebody else gave the object its new name, the save goes along with it. That can be a backup, and the save is kept for it (§Another file gets the name of a save that waits). A late move that comes after the save is found by the retry of the file that asked for it: the index has the object for another file, and a move of this device for it is on record with no answer, or the object has a tag of this device that is not the one in the row of that file. The second sign is for a move to another spelling of a name, and for one that the cloud is owed: these are not on record. That file goes up again, whatever the object holds by then. When somebody else renamed the object, it has the tag of the row, and nothing goes up again. Two cases are left, and no text is lost in either. A late move that is not on record, with a save that lands after it, leaves the tag of the row too: the file then leaves its name, and its text is at the other one. And a row that got the id of another object from a scan keeps its old tag until the download: one copy too many can stay then. When the changes feed or a scan sees such a move before that retry, the record of the move tells it from a rename by somebody else (§A name or a place that the cloud changed). An overwrite of a `push-only` mirror has no guard: after such a late move the cloud can lack a file, or hold another text under its name, until the next scan compares the two sides.
- **A save of this device that the cloud makes late.** Google Drive can carry out an upload seconds after this device gave it up with no answer. The user can have saved again by then, and that newer save can be up. The object holds the older text again, with a tag of this device, and the record of the path is gone, because the newer upload had an outcome. So in `two-way` this device also records each upload that writes into an object by the id of that object: the op-id, the hash of what it sends, and the time (`upload.unanswered.<hash of the id>` in `state_entries`), in the tick that sends it. An upload ends on record when its answer comes, or when the provider says that nothing landed. One whose answer says that the object has another name by then stays (§Another file gets the name of a save that waits). The age alone ends none, because this device can hear of the write days later, after a sleep. The record of an object ends when a listing shows the object with the content of its row, and was asked for 24 hours after the last upload into it got no answer, or after a start that found that upload in work. The late save is not in the object then, and Google Drive makes it no more. Nothing else ends a record: no newer upload, no download, no conflict, no other name or place of the file, and no restart. An object has 16 uploads on record at most, because a device with no connection tries again and again, and none of these tries may push out the one that the cloud has in hand. An upload in pieces is the same case: an upload session is never taken up again, so only the request with its last piece can land late.

  An object holds such a late save when its tag and its hash are on record for its id, and the row of the path has that id and names another write into that object. When another object comes to the name of a file, as in a swap of two names in the cloud, the row gives up the time of its object until the two sides are compared, and it names no write into the new one. What that object holds is then the text of another file and no late save. A move of the object, here or by another device, puts its own tag in the place of the one of the save, and it writes no content. Google Drive has a mark of such a tag (`vaporMoved`), and the hash alone decides then. The tag of another upload is never passed over: another device can save the old text again on purpose. One order stays wrong. The object has the tag of a move, and somebody puts the text of an upload that is on record back into it: another device that renames the file at the same time, or a person or a program that leaves the tag as it is, up to a day after that upload. The newer save of this device goes over that text then. The text that lost is in the version history of the file in Google Drive. The id is the one that the last look at the path found, because another program can have put another object there since the row was written.

  **A look that fails is no answer.** The look right before a download says what the object holds: an older save of this device, the content of the last sync, or a file that got another name. It has more than one request: for the object, for the folders above it, and for its hash where the first answer has none. When one of them fails for now, a `two-way` download ends that try, and the next try looks again after the wait of a retry. The status says "cannot stat remote before download" with the cause. A file that a program has open on a share, and a cloud root that is away, have a wait of their own. A download with no look could put an older save of this device over the text that the user has. "Not there" is an answer, and nothing comes down. When a provider can never give the hash of an object, the object comes down, unless it can be such a save. Then the download fails, and the file here stays. In `pull-only` the cloud decides, so a look that fails stops no download.

  **The object of a late save leaves its name.** The late text can be over the newest one when the object gets another name, or goes to the trash. Only this device has the newest text then, and nobody who gave the object the name, or who removed it, can have seen it. So a file asks one question before it follows such a change: does an upload of another text into its object still have no answer? When one does, the row of the file goes, and the file goes up as a new one, as after a removal of this device with no answer. With another file at the name in the cloud, both stay. The question comes before a scan, the feed, a landing download, or the look before an upload gives a row the id of another object, for the file that had the object as well. It also comes before this device follows a removal. The new file has an object of its own with nothing on record. So the question ends there, and the next removal is followed.

  The price comes when the older text is not over the newest one, because it never landed, landed before it, or was put right already. Vapor cannot tell these apart until the record of the upload ends, about a day or two after it. A file that another device removed in that time comes back one time. Two files that got each other's names, or a file that got a name in use, leave one copy too many. So does a rename to a free name when an upload of the file looks at the old name before the feed tells of the new one. Only `two-way` records uploads and asks. `pull-only` follows the cloud, and `push-only` puts the files of this device there in any case.

  For an object that holds a late save, nothing comes down. The file here goes over the object, guarded by its hash: the newer save, a save that came since, or the version of another device that came down in between. A file that was removed here since leaves the cloud. A download that was planned for another version, and that fetched such a save because it had to wait for its place, is put away and planned again. The provider hears of the late write as of each write with no recorded outcome, with the hash that the row had, so a version of another device that lay under it is kept as a copy (§The check after a Google Drive overwrite), also when the file leaves the cloud. The tag alone proves nothing: a Mac that got the data of another one has the same device id. With no record, or with no row, the pair is compared as every other one. Another device can see the older text until this device has put the newer one back.
- **A copy that asks for the object of a save.** An editor that keeps the old text in a copy and writes the file new leaves the name free for a moment, and the copy then looks like the file under a new name (§Local to remote, item 14). No move takes the object of a file whose upload is in work, in any stage: a provider with ids would write the new text into the object of the copy. A save with no recorded outcome (a lost answer, a stop) counts too, by its record: the object can hold that save and not the content of its row. The copy goes up as its own file then.
- **Two uploads that land in the same moment.** The guard of an upload is a check of what the cloud holds, then the write. A second device can write between the two, and both uploads then land: the later one replaced a version that its device never compared. That version is not lost. It stays next to the file as a copy named `{stem}~conflict-replaced-{timestamp_ms}{ext}`, where `replaced` stands in the place of a device id because no device chose to make the copy, and the time is when the replaced version was written. The copy syncs to every device like any file and joins the `conflict` decision of the file. The filesystem provider commits a guarded overwrite as an exchange of two files, so the file it replaced is in its hands at once; a volume with no such exchange (exFAT, FAT32, a network share) keeps a check right before the rename as its one protection. Version 3 of the Google Drive API has no conditional write of content, so the Drive provider reads the versions of the file after the upload (§The check after a Google Drive overwrite).
- **A conflict that cannot finish yet.** A keep-both whose download fails (the cloud is away) puts the local version back under its name and is tried again; the local file is never left only under a temporary name.

### What another device changes on a network share

A watcher on a network share reports what this device does there, and nothing of what another device does. So the filesystem provider looks (`core/providers/src/filesystem/looks.rs`). The looks run in the changes poll, on a worker, and `Suspended` stops them with it.

**A round.** A round comes each 35 seconds, and each two minutes in `Throttled`. macOS keeps an old answer about a folder on SMB for up to 29.9 seconds, so a round that comes later asks the server. On NFS a look opens the folder and flushes it, which asked the server 48 of 48 times. One poll looks for 0.4 seconds at most and the next one goes on, so a change of this device is not held up.

**What a round looks at.** The time of a folder says that an entry came, went, or got another name. A round looks at 500 folders, and goes on from there in the next one. Each folder that changed in the last ten minutes is in every round, up to 100 of them, so the place where somebody works does not wait for its turn in a large tree. A write into a file changes no time of a folder. So a round also lists the next few folders in turn, about 100 KB of answers, and looks at each file that changed in the last ten minutes.

| Folders in the cloud folder | Until each was looked at | Until each was listed |
|---|---|---|
| up to 80 | 35 seconds | 35 seconds |
| 500 | 35 seconds | about 4 minutes |
| 2,000 | 2.5 minutes | about 14 minutes |
| 10,000 | 12 minutes | about 70 minutes |

The second column counts folders with no files. Each 600 files are one more round.

**What a listing costs.** A large folder whose turn came pays for its listing: the next listings in turn wait until its answers are worked off. A folder whose time changed is listed in the same round and takes no turn from the others. A poll ends the folder that it lists, also when that takes longer than its 0.4 seconds.

**The memory.** The provider remembers the names, the sizes, and the times that a folder had when the engine listed it first, and after that what each round told. A later listing of the engine is no word that it compared each name: a repeat of a scan looks for some names only. So when such a listing differs from the memory, the next round lists the folder and tells the difference. An upload, a move, and a removal of this device go into the memory when they end. They count for their own name only, so steady uploads into a folder hold up no news of it. The memory takes about 100 bytes for each file.

**How a change comes to the engine.** As an event of the watcher, through the same feed. A file waits until it stays the same, and on a share the last look before the report asks the server. A removal and a new entry of one round can be one move. A folder that came is walked by the engine, one time. That is a scan of the folder in the durable queue, and it compares all that is in it, also after a move. The folder gets into the memory by that walk, so nothing in it counts as told before the engine saw it.

**When a name is gone.** A wrong answer here would take a file of the user off this device. macOS remembers that a name is free, for up to 30 seconds on SMB and about 60 on NFS. Another device that saves with a backup leaves its name empty for a moment, and a look in that moment is remembered. So a "not there" of the memory counts for nothing on a share:

- A name that a listing shows is there. When a look at it finds nothing, the name stays as it is. A server can list a removed file for as long as a program has it open. The rest of the folder is told, and the folder is listed again in each round for up to ten minutes.
- A name that a listing lacks is asked of the server.
- A stale handle (NFS) is no "not there". The server lost the file that macOS remembers, and the name can have another file by then. After a restart of the server each handle can be stale with every file in its place. So the server is asked for the name one more time, and only that answer counts. When it is a stale handle again, or a folder on the way has one, there is no answer: the change is told with a warning, and the engine asks before it acts.
- A name that the folder has in other capitals or in another Unicode form is gone only when a listing says the same.
- The feed asks the server once more after its quiet window.
- The engine asks the provider before it removes the file here, for a scan as for the feed, and the provider asks the server.

The question is a look at a name that nothing has, in the same folder, then an open of the file and a flush. The first one makes the client ask for the folder again. When a file was there and the client remembered none, it was right 48 of 48 times on SMB and on NFS. One question for a folder is enough for all the names that went from it: 120 of 120 times on both. Another answer than "it is not there" is no removal: a refused folder and a share that does not answer say nothing.

The question starts at the top of the share, above the cloud folder, and goes down to the folder of the name. So the look at the marker of the cloud folder, which comes after it, sees another folder that took its place. On NFS the marker was the old one 12 of 12 times without that, and 0 of 12 with it.

**Which file has the name.** macOS keeps the handle of a file on SMB for two to four seconds after its close, and an open to read gets it back. After a program on the server renamed the file and put another one at the name, it showed the old one up to 59 of 60 times. So a look that decides what is replaced opens the file with a shared lock there, for the moment of the look: right 60 of 60 times in each case, with nothing changed on the server. These looks do it:

- The last look before an upload replaces a file, and the look at a claim.
- The comparison of a removed file in the trash.
- The start of a hash. Without it, the content of the old file would count as the one of the new file, and the new one would never come down.
- The start of a download that opened another version than the rounds hold for the file. The version that they hold needs no look: a download notes the size and the time of what it read, so what the server has besides is news to the next round.

**What other devices feel of it: a short error in a program that opens the file.** The look holds the file for about one millisecond (1.3 at most, on a share with no network between), and for as long as three answers of the server take on a slow network. In that time another device can read the file and rename it. A program there that opens it to write gets an error at once: "Resource temporarily unavailable" on a Mac, and on Windows most likely that another process uses the file (not measured). The next try works. It can happen only at these moments, only on SMB, and only for the one file: right before Vapor replaces it with a save of this device, at the start of a hash, at the start of a download whose version the rounds do not hold, and, with the local folder on a share, for the version that an answer to a conflict chose. A round of looks never takes the lock.

**When another device has the file open to write,** the look is refused. An upload over the file waits with that reason, spends no try, and goes on when the file is closed. A read does not wait, because an office program keeps a document open all day. The listing of the folder says which version the server has then, with no open and no lock: right 30 of 30 times for an edit and for another file at the name. When the read has another version, it waits until the system closes the old file.

**A server that gives no such lock.** The listing decides there too, for each of these looks. When it shows another version than the opened file has, the step waits and asks again.

A folder that cannot be read says nothing, and the next round lists it. The news of a round goes out only when the whole round is over and the root is still the one that was taken.

**Not found by a round:** a write that leaves the size and the time of a file as they were. The whole-scope scan each 24 hours does not find it either.

### A new name on a network share

A cloud folder on a network share has no rename that refuses a taken name, and another device can write there at any moment. So a file claims its name first: the last step of an upload of a new file, a move, and the way back from the trash of the cloud folder all go through it (`core/providers/src/filesystem/claim.rs`).

1. An exclusive create of the name. Of two devices one gets it: 3,000 rounds on SMB and NFS had one winner each time.
2. A short fixed text goes into the new file. It ends with an id that names the device and the one try.
3. A look at the root marker, and a look that the file still holds that text, both on the server.
4. The real file is renamed over the claim.

**What a claim is to others.** Every Vapor knows a claim by its bytes. For a listing, a `stat`, a download, and the changes feed nothing is under the name yet, so the text never comes down and never counts as a version. A file that cannot be read is no claim. An upload to a name that another device claims waits with that reason and spends no try, before it sends a byte. A folder with a claim in it is not removed: a file is on its way into it.

**A stop between the steps.** After step 2 the claim stays. The next upload of this device to the name takes it away, because the try that its id names does not run. A claim of another device goes when it is 24 hours old by the time of the server: a small file that this device writes next to it at that moment tells what the server calls now. The clock of no device counts, and a restart changes nothing. An age that cannot be read keeps the claim. The claim leaves its name by a rename to the name of a copy, is looked at once more, and only then is removed. A file that another device put there in that moment goes back to the name, and a disk with a rename that refuses a taken name uses that one. A stop between step 1 and step 2 leaves an empty file, which syncs as a file of the user.

**What stays open.** Two moments of one round trip to the server each. What another device writes under the name between the look and the rename of step 4 is replaced. And a changed file of this device replaces what another device saves between the last look at the old file and the rename, because a share has no exchange of two files either. The look of the second case asks the server too, so an older save is never replaced. The owner accepted both.

**Names that no other device draws.** A removed file goes to a folder with a random name in the trash of the cloud folder on a share, so it needs no claim.

**The root marker.** Two devices can adopt one new folder on a share at the same moment. The marker file is made with an exclusive create and gets its content there, and both devices take the marker that a look at the server finds after that. While the file holds no marker, the adoption fails for the moment and is tried again. After a minute with the same bytes the device that made it counts as stopped, and its file is replaced.

### A save in the middle of a step

Vapor looks at a file on this device, decides, and then renames or
removes it by its path. A program can save the file between the two.
Nobody compared the file that it saved, so each step keeps it:

- **No rename replaces a file.** The payload of a download in
  `two-way`, a file that goes back to its name, and a conflict copy get
  their name with a rename that refuses a name that is taken
  (`fs_ops::atomic_noclobber_rename`). A conflict copy then takes the
  next free name.
- **A landing tries three times.** It moves the file at the name aside
  and gives the payload the name. A file that a program saves in that
  moment is moved aside too. After three tries the program has the name,
  and the download waits: `vapor status` says that it waits for its file
  to stay the same, the wait costs no attempt, and the download comes
  again after it. A file that was moved aside goes when its bytes are
  the ones of the last sync or of the payload, as the next section says.
  Any other one is a conflict copy.
- **A landing and a removal ask the ignore rules again.** A rule can
  hide the file while it downloads, or while Vapor asks the cloud about
  its removal, and so can a new spelling of its folder. The work then
  ends, and the file here stays as it is, in `pull-only` too. While
  Vapor reads the ignore files again, a payload waits for the end of
  that read. In a folder whose rules are not known the work waits for
  them (§A folder whose ignore rules are not known).
- **A removal takes the file that was compared.** A deletion that came
  from the cloud compares the file with the sync index. The size and the
  time from that look go with the removal, also to a worker, and are
  compared again with the file in the trash. With the trash off, the
  file first gets a temporary name in its folder, is compared there, and
  only then goes. A file that a program saved in between gets its name
  back and goes up. When a later save has the name by then, the file is
  a conflict copy. A folder that goes for good goes entry by entry, each
  while it is as that look read it. What came or changed since stays,
  and the folder gets its name back with it.
- **The index holds what Vapor wrote.** The size and the time that the
  index and the echo record of a landing get are read before the payload
  has its name. A file that a program saves right after differs from
  them, so it is an edit and goes up. A local rename that follows one in
  the cloud records the file that was compared, for the same reason.
- **An answer acts on what the question showed.** An answer to a
  conflict compares each version that it moves with the version that it
  listed (`conflict-resolution.md`). With the trash off, `prefer-cloud`
  and `remove` read the times too (§Decisions).

This has limits:

- A save that leaves the size and the modification time as they were is
  not seen.
- A one-way mode has one side that decides. A `pull-only` download
  replaces the file at its name, and a mirror removal takes what it
  finds there. An overwrite has no undo.
- On a network share a Mac has no rename that refuses a taken name. When
  the folder on this device is on one, Vapor asks the server whether the
  name is free, and then renames. The question is the one of §What another
  device changes on a network share, for the folder of the name only. The
  rename goes into that same open folder, also when another device puts a
  new folder at the path. SMB names the target by its path all the same (not
  measured), so there the gap below holds for the new folder too. A volume
  that refuses the question, which SMB and NFS do not, gets a plain look.
  What another device saves under the name between the two is replaced, and
  no trash has it. They are one round trip to the server apart. With no
  network between, 400 renames on each share ended 1.4 ms after the answer
  on SMB in the median (42 ms at most), and 0.5 ms on NFS (5.6 ms at most).
  A plain look asks the memory of the Mac, which is up to a minute old. The
  owner accepted the gap. The question itself took 43 ms on SMB (93 ms at
  most) and 0.3 ms on NFS (13 ms at most). This holds for a download, a
  restore from the trash, a rename that follows one in the cloud, a file
  that gets its own name back, and an answer to a conflict. No empty file
  claims the name here, as one does in a cloud folder on a share (§A new
  name on a network share): a claim leaves the same gap, and one that stayed
  would go up as an edit of the user.
- A folder that a Mac removes when it is empty takes a file with it that
  came in that instant, when the name of the file starts with `._`. No
  call of macOS prevents it.
- An item whose way to the trash is a copy goes entry by entry after it,
  each while it is as the copy read it. A file that a program puts in the
  place of one between that look and the removal goes too.

### A file that a program has open

A program that has a file open writes on into it after Vapor renamed it,
and also after Vapor removed it. Then nobody can reach what it wrote. So
no file of the user goes for good right after a look at it. Four steps
come in this order (`core/daemon/src/files_aside.rs`):

1. The file gets a temporary name of Vapor in its folder. No program
   opens it by its old path after that.
2. Vapor asks the system which program can still write into it: one that
   has it open to write, or that has it mapped so that a write reaches the
   file (`OpenFiles` in `platform-abstractions.md`). One question is for all files
   that wait. The next one comes after 3 seconds, or after 50 times the
   processor time of the last one, so the questions stay below 2 % of one
   core. It comes after 5 minutes at the latest.
3. Vapor reads the size and the times of the file one more time. A program
   that closed the file before the question shows here. A write through a
   mapping sets no modification time, but on APFS the end of the mapping
   sets the change time.
4. The file goes when nobody has it and nothing changed.

HFS+, exFAT, and FAT32 keep no change time that shows the end of a
mapping, so nothing there says for sure that nobody wrote. On such a disk
each old version goes to the trash, by a rename on the same disk, and from
there with the retention window. With the trash off, or on a volume that
refuses a folder for the trash, the look decides. A trash that fails for
another cause, such as a full disk, is no such case: the file gets its name
back or is a conflict copy. A share whose server gives the trash folder and
the local folder two file systems counts as one that refuses the folder,
because no rename goes from one to the other.

The question looks at each process of the user. That takes about 0.1
seconds of CPU, for one file and for a thousand. So the daemon does not
ask for each file: an old version that a download replaced, and with the
trash off a file that the cloud removed, wait under their temporary name.
One pass on a worker asks about all of them, at most 1,000 files with one
question, and ends the files of a question before the next one. The
first pass comes at once.
The next one comes 3 seconds after it at the earliest, and never sooner
than 50 times the time that the last question took. There is no pass under
`Suspended`, none while the profile waits for its local folder, and none
when no file waits. A paused profile has passes too, because they only end
work that is done. A pass that can end no file doubles the distance to the
next one, up to 5 minutes. When five passes could not end a file, the log
names it. It writes one line for all such files, and one when none is left.

**What becomes of a file that a program has.** It goes to the trash, by a
rename, so the program writes on into the file there. `vapor trash list`
gives the reason `replaced` for an old version. With the trash off, or
when only a copy could take the file to the trash, it gets its name back.
When another file has the name, as after a download, it gets the name of a
conflict copy. The same happens to a file that changed while it waited.

**An answer asks for itself.** `prefer-cloud` for a folder, with the trash
off or on another volume, asks about every file in the folder. When a
program has one open, the whole folder gets its name back, and the
question opens again. It names the file, and the program when the system
gives a name. It names an entry that cannot be removed, or a folder that
cannot be read, the same way. A program that works in the folder can open
a file by a relative path after the question. So with the trash off Vapor
asks a second time right before the folder goes. With the trash on another
volume it asks one time, after the copy.
`vapor decisions resolve` for a conflict asks about its version, and the
answer is refused with the same reason.

**A folder with another name.** A file that waits goes along when its
folder gets another name. Vapor follows a rename that it makes itself. For
one that you make, the next scan of the folder finds the file by its
temporary name, which no other file has. A file whose folder is nowhere is
forgotten after 10 minutes.

**A stop.** Each file that waits has an entry in the state database
(`files_aside.`), so the next start goes on with it, however long that
takes. No scan shows such a file, none sends it to the cloud, and the
cleanup of old staging files leaves it alone. The last pass runs when the
daemon stops, and when a profile leaves, but not under `Suspended` and not
while the local folder is away. It waits 2 seconds at most, and at the stop
of the daemon no longer than the deletions leave of their 4 seconds. A file
that it does not end keeps its entry. `vapor profiles remove` and `vapor uninstall` end what a
crash left. When the profile has another local folder at the next start,
that start ends the files in the old one. A file that is not there keeps
its entry for the next starts, until 30 days after the first one that did
not find it. The days begin again when the profile had the folder meanwhile. These three ask no trash. A file that a
program can have open gets its name back or is a conflict copy, also where
nobody can be asked. A file with no entry is one that a crash
left before the entry was written. The next scan gives it its name back or
makes it a conflict copy.

This has limits too:

- The system shows a user the programs of that user. A program of another
  user, or of the system, that has the file open is not seen, and what it
  writes after the removal is lost.
- Nobody can be asked about a file on a network share, and on Windows. With
  the trash on, each old version goes to the trash there. With the trash
  off, or on a share that refuses a folder for it, the look at the size and
  the times is all there is. What a program writes into the old version
  after that is lost. The same holds
  for HFS+, exFAT, and FAT32, where what a program wrote through a mapping
  that it ended before the question is lost with the trash off, or on a
  volume that refuses a folder for it.
- On Linux a second write through one mapping can leave no trace in the
  times of the file. When the program ends the mapping before the question,
  that write is lost.
- A program that works in a folder can open a file of it in the moment in
  which the folder goes, with the trash off or on another volume. What it
  writes after that is lost.
- A mirror asks nobody. Its other side decides.
- A program can have a file in the trash open when the retention of the
  trash ends. The file goes then.

### The check after a Google Drive overwrite

Version 3 of the Google Drive API has no conditional write of content. After a guarded overwrite lands, the next changes poll reads the versions of the file. A commit whose answer did not come gets the same check, because the write can have landed and the retry then finds its own bytes in the cloud and sends nothing.

**What the list says.** Drive lists the versions of a file by their times and by nothing else. A version gets the time at which the last byte of its body was in, about a second before the answer of its commit, or the time that its writer set (Drive for desktop sets the time the file has on its disk). No field of a version and no order of the version ids says when Drive committed it. The figures are in `provider-onboarding.md` (§What the Drive version list says).

**How the check knows the two versions of the upload.** By their ids. Drive names the version under the name of a file in `headRevisionId`, and the provider asks for that field in two answers that it reads anyway: the last look of the upload at the file, which names the version that the upload means to replace (the base), and the answer of the commit, which names the version that the upload wrote. The record of the check holds both ids. The same content can be in the list two times, and an id is one version: a file that gets the content of an upload again later, and a program that writes the content of the base again, are other versions. A check with no id for a version goes by its content, and takes the last version with the content of the upload for the upload: a write whose answer did not come has no id for its own version, and a write that left no record has none for either.

**Which versions count as writes of the same moment.** The check finds the version that the upload wrote and the version that it meant to replace, the base. A version of another writer counts when its time is near the time of the upload's own version: from twice the time the commit took plus 30 seconds before it, to the time the commit took plus 1 second after it. When the base is listed before the upload, every version listed before the base is history. A base that its writer dated after the upload (a clock that is ahead) is listed after it, and then the times alone decide. With no version of the base in the list, the check ends. The history of the file does not become copies: a version from before that window never counts, whatever the list says. A version of the history that is inside the window, and that the list cannot tell from a write of the moment, is kept as a copy, one too many: that takes a base that carries a time its writer set, so that the history is listed after it. The next saves of this device are in the list too, seconds after the upload: the provider remembers its last 512 uploads, by the ids of their versions where the commit named them, and none of its own versions counts as a write of another device. A version with the content of the upload counts for nothing: that content is not missing. A version with the content of the base that is not the base, by its id, is a write of another writer. It gets no copy, because the upload meant to replace that content, and it counts when the check asks who holds the name. One case hides it: the provider remembers a save of this device with that content and with no id (a save whose answer did not come, or a write that left no record), and the version then counts as that save. An upload with no answer that Drive made late has rules of its own: a version with one of these two texts can be the one that it went over (**What a late write went over**, below).

**Which versions are kept.** Of two writes of one moment, the one that holds the name can be listed first (2 of 10 runs against a real account), so when the list holds a version of that moment the poll also reads which version holds the name, by its id. That version is not lost, and no version with its content gets a copy. Each other version of another writer is kept as a copy, whichever device asks; a copy that is there already is not made twice. The upload's own version is kept by the device whose write holds the name, when that device runs Vapor: its upload put its own tag on the file. A file that still carries the tag of this upload was replaced by a program that does not look at what it replaces, and then this device keeps its own version as the copy, also when that program wrote the content of the base again. A version with the content of the base can hold the name under the tag of another device too. An upload of Vapor never writes the content that it found, so that upload did not start from the base, and its check does not look at this moment: this device keeps its own version, whatever the tag. It does the same when the tag on the file came from a move: a move changes the tag and writes no content, so the tag no longer says who wrote what the file holds.

A check can run late, after a stop of the daemon, and find a later write under the name: a version that is neither the upload's own nor a write of that moment, whatever content it has. The list does not say which write of the moment that later write replaced. The check then keeps every version of the moment, the upload's own too. One of those copies is of a version that its next writer saw: one copy too many, and no version lost. Only a version of another writer in that moment leads to a copy. With one writer the check keeps nothing, however late it runs.

**Where the copy goes.** The copy goes next to the file where the file is when the copy is made: into its folder, named after the name it has then. The check reads both with the content that holds the name, and a copy that is tried again reads them again. A file in the trash of Google Drive, or outside the cloud root, has no such place. Its copy goes into the folder that held the file at the upload, under the name it had then, and into the cloud root when that folder is in the trash, outside the root, or gone. Each folder on the way to the root is read, 64 at most: Drive reports a file in a trashed folder as not trashed, and creates a file in such a folder with no error. A folder whose name cannot be a part of a sync path counts as outside the root, because nothing under it reaches a device. The place is read when the copy starts. A folder that moves or goes to the trash while a large copy is on its way takes the copy with it, next to the file.

**A list with no version of the upload.** The write did not land, or the list is behind it. One read does not say which. The check asks again at the next polls, until a read that comes 10 seconds after the first one still holds no such version. A check whose commit had an answer ends there. A check for a write whose answer did not come, or for a write that left no record, waits on (**A write that Drive makes late**, below). The time runs from that first read, on the clock that does not jump. The time of the write is no measure of it: a slow commit lands long after its record was made. This holds for a write that left no record too (§A write that left no record): its upload can have left long ago, and the commit can have come at the end of a slow body. In 166 reads with the test account, each sent the moment the answer of a commit was back, the list held the version every time. The slowest of those reads took 1.7 seconds.

**A write that Drive makes late.** Drive can make a write long after this device gave the upload up, and another device can have saved the file by then. No upload of this device looks at that moment. So the check of the write waits for it for 24 hours. A check that waits is not in the line. It holds up no other check, of its file or of another one, and it sends no request. Its record says that it waits, so a start sends no request for it either. The changes feed wakes it with an entry that names its file. A feed that starts again wakes every one, because the changes before that point are lost.

The check then gives the engine 60 seconds. The engine sees the late write too, and it puts the version that lay under it back when it has that version here. After that the check reads the list one time. With no version of the upload in the list, the file changed for another reason, and the check waits on. It notes the time of that list and of its newest version. After the 24 hours the check looks one last time, also a minute later, because this device can have been away. It ends when the write is not there.

**What a late write went over.** A write goes over one version: the one that had the name at that moment. The versions before that one were replaced by a writer that knew them. The list has no order of commits, so the time of the late version decides where to look:

- **Drive dated it when it made it.** The version right before it in the list is the one. It is at most 30 seconds older than the last look of the upload. With no time of Drive for that look, it is listed after the version that the upload meant to replace, and the engine has to have a record of the upload.
- **Drive dated it when it had the bytes,** long before it made it. A list that did not hold the write yet proves that. Each version that is as new as the newest one of that list can be the one.
- **The late write has the name, and no such list is there.** This device had no connection until then. Each version that is dated after the write was made before it, and the newest of them is the one. This costs one more request, for the version that has the name.

That version is kept as a copy when another writer made it, unless its content is under the name. The ids tell the writers apart where they are known, because another device can save a text that this device knows. It can also be the last save of this device. The engine puts that one back, but not when somebody saved over the late write first, for example the user at another computer. Then it is kept as a copy too. The record of a check that waits holds the ids of the last four versions that this device wrote since, and of the last four with the same text, so a stop does not make one of them look like a version of another device. The text of the late write gets no copy when this device went on after it: when the check waited, or when the list holds a newer upload of this device.

An upload with no answer has no id for its version, and a second try can send the same text. So one version ends the check of one try. The provider notes the id of the version that ended a check, and the check of the other try waits on. 256 checks wait at most for a profile. When one more comes, the oldest one ends, and one that the feed named ends last. Uploads over many files that exist, on a link that drops, can come to that number. A stop that cuts an upload before its commit leaves such a check too, and most of them never get a write.

**The time of a commit.** The upload measures the time from its last look at the file to the answer of its write. With the test account a commit took 1.4 to 3.0 seconds over a fast link (99 commits, with bodies from 100 bytes to 8 MiB). On a slow link it takes as long as its body: 32 and 92 seconds for a body that was sent over 30 and 90 seconds. A write of another program in the middle of such a body is listed 15 and 45 seconds before the upload's own version, so the moment starts at the last look, and no fixed time covers it.

**The check outlives the daemon.** The provider gives the engine a record of the check (the ids of the file and of its folder, its name, the two hashes, the ids of the two versions where Drive named them, the tag of the upload, and the times; no token), and the engine saves it in the state database of the profile. An upload reports the check two times:

1. Before its commit goes out, with the id of the base and the time at which Drive answered its last look at the file. That time comes from the answer, so it is on the clock that dates the versions; when an answer carries none, the clock of this device stands for it. The commit does not wait: the engine saves the record at the end of the tick, while the commit is on its way.
2. With the outcome of the commit, also when its answer did not come. This record holds the time that the commit took. When the answer came, it also holds the id of the version that the upload wrote, and when none came, the time of the last look, and it takes the place of the first one. The engine hears of the new record first and of the end of the old one after it, so a stop between the two writes still finds a record of the write. In a tick both are one write, with the outcome of the transfer. A commit that Drive refused ends the first record and leaves no check. A commit after which Drive holds other bytes than the upload sent landed all the same: the transfer fails and is sent again, and the check is owed for the bytes that Drive holds. A step that never comes to an outcome (a panic in the request) hands its first record to the checks of that run.

At a clean stop the engine saves what the provider reported after the last tick. At the next start the provider gets back the records whose work did not end, in the order of their writes, and runs each check from its start. A profile can also get a new runtime while the daemon runs: its folders, its provider, or its mode changed, or it comes back after a failure or after its folder was missing. A poll of the old provider can then still be out on its thread, and that provider does its checks inside a poll. When the new runtime has the same provider, that provider holds the same records, so the runtime makes its first poll only after that poll ended: two providers never do one piece of work at the same time. The changes of the device sync in that time. The reads of the cloud wait: the poll, and a scan, which starts after a read of the changes feed. Each request of the old poll ends at its timeout, so the wait ends. A record that a build with no version ids stored reads as a record with no ids, and its check goes by content. The versions of the file give the same answer, and a copy that is under its name already is not made twice, so a daemon that stopped in the middle of a copy leaves one copy. A daemon that stopped while a commit was on its way finds the first record. Its check takes the time of the commit from that look to the time of the upload's own version, plus 3 seconds for the answer, and never less than the 10 seconds of a write that left no record. A slow body is covered however long it took. When the commit never landed, the list holds no version of it, and the check waits for a late write.

**Another provider.** Each record is stored under the name of the provider that owes the work, and no provider gets a record of another kind. A profile that gets another provider keeps its state database, so the records of the one before stay there until the profile adopts a cloud folder of the new one. A provider that is set back before that gets them again and goes on. The adoption ends the records of every other provider, in the write that records the new folder: they name ids and paths of a cloud that the profile no longer syncs. The daemon logs one WARNING with their number, and no line when there is none. The position in the changes feed goes in that write too, for each other folder, and so does a slowdown that the provider before asked for. A poll of the provider before that never ends holds up no other provider.

The end of the records deletes nothing. In Google Drive, a file whose deletion was not compared stays in the trash, and a version that was written over stays in the history of its file, for as long as Drive keeps them. In a cloud folder on a disk, such a file stays in the comparing area (**The comparing area**, below), where no list shows it. A worker of the daemon puts it back after the change (**A cloud folder that the profile left**, below).

The provider knows the saves of this device by the records that are still owed, so the checks of one file end in the order of its saves, but for a check that waits for a late write. A check that fails or waits goes to the end of the line with the later checks of its file behind it. If the check of a later save could end first, a stop would leave the earlier check alone, and it would read that later save as a write of another device.

**A write that left no record.** A daemon can stop after Drive committed the write and before any record of the check was saved: a kill in the tick in which the commit went out, or a tick whose writes the database did not take. The record that the engine writes before each upload (§Conflict handling) is on disk before the upload leaves, and it ends only when the outcome of the upload is stored. At the first tick of a start at which the cloud root is ready, the engine reads those records: one read of the state database, and one read of the index row for each record. A record whose index row is not newer than the record, and does not hold the op-id of the newest upload of the record, names a write whose outcome no run stored. The engine tells the provider of that upload, with the time when it recorded that upload, the id of the cloud object that the upload went into, and the hash of the content that it went over (`Provider::note_unrecorded_write`). The id and that hash come from the record of the upload, and not from the index row or from the path. Another device can have put another object at the path since the last sync, or moved the object away after the upload, and a check of a wrong object finds nothing and says nothing. The upload can also have gone over an earlier upload whose outcome no row holds, and it can hold the content of the row again, when the user took a change back. With no such record of the upload, the row gives both, and an upload with the content of the row gives no call. The record decides, and not the object at the path: another device can have written over the upload since, with its own tag, and a program can have put the content of the last sync back. The provider owes a check for each such record, and each check costs a poll one read of the version list of the file at least. A start with no such record sends no request.

The tag of the write tells the engine too. Each upload puts an op-id on the cloud object, and an op-id names the device and the profile that gave it out. When the engine looks at a cloud object for an upload or applies a download of it, and the object carries an op-id of this device and this profile that the index row of the path does not hold, a write of this device landed and its outcome was never stored. The engine tells the provider the path, the hash of the row, the hash that the upload sent, and the op-id (`Provider::note_unrecorded_write`). The hash comes from the record that the engine wrote before the upload went out (§Conflict handling), and not from the object: a program that keeps the tag can have written the object again before this start, and the check must look at the moment of the write of this device, not of that later one. With no record of the upload, the hash of the object stands for it. The local file plays no part: the call comes when the file still holds what the upload sent, and also when the user saved it again and that save goes over the object (§Conflict handling). The Drive provider takes the call as a guarded overwrite of the first hash with the second, and owes the same check from that moment: the engine stores its record in that tick, so the check outlives the next stop too. The call makes no request. For a call from a look, the provider names the file by the id that the lookup of the engine left with it; when it has no id any more, the record holds the path, and the poll reads the ids before the check. The record of the upload bounds the time of its commit, also when a call comes from a look: the record holds the time when the engine recorded each upload, and the upload left after it, so the moment of the write starts there, however slow its body was. The provider sets that time on the clock of Drive by the `Date` header of the answer of the version list. A version with the content of the upload counts as the upload only when Drive dated it after that time: the same content from before is an older version. When the list holds no such version at a read that comes 10 seconds after the first one, the write did not land yet, and the check waits for it. A call for a write whose check waits already wakes that check. An answer with no `Date` header gives no time on the clock of Drive, and a time of this device bounds nothing there: a clock that is behind would widen the moment. 10 seconds then stand for the time of the commit. A call with no time (no record of the upload) has all its bytes out before the tick ended, so 10 seconds stand for the time of its commit too. A write that already has a check, from its upload or from an earlier run, gets no second one, and a check that runs twice finds the copy that is there. The call for an upload that got no answer can come again after its check has ended, as when the file comes down later. In the same run of the daemon, the new check ends when each version that can be the upload is the one that the first check found. It goes on when there is another one: the first can have been a save of the same text by another device, and the upload landed after it, with either of the dates that Drive gives a late write. After a stop nobody knows which version the first check found, and the new check can make one copy of a text that this device gave up. It loses nothing. The same bytes from another writer give no call: a file that a checkout put on two devices carries the op-id of the device that uploaded it first, and a file from a program other than Vapor carries none. A path with no index row, or with a row that holds no hash, gives no call either: with no base, nothing can have been replaced. A new file whose first upload left no record has a call of its own (§The check after a Google Drive create).

A move of this device tags the object too, and it writes no content. The provider marks such a tag: a move writes a second property, `vaporMoved`, with a digest of its op-id. When a check finds that mark for its op-id, the content under the tag is the write of somebody else, and the check ends with no copy. The engine and the changes feed read the first tag only, and an upload leaves the mark as it is.

**How a check ends.** A cloud that cannot be reached, a rate limit, and a missing sign-in spend none of the tries of a check, so it waits through an outage; each poll reads up to 8 checks. A copy is a transfer of the engine (`Provider::take_owed_transfer`), and no poll moves its bytes. It runs on a worker, one at a time, in an upload slot, while the throttle lets uploads and downloads run. Its bytes come down and go up again, so each step takes a grant from both bandwidth buckets and moves no more than the smaller one. A copy that the engine lets go at a checkpoint (a gate that closed, a profile that stopped) is owed again from where it was. A copy that failed is owed again from its first byte, and the engine waits as for an upload that failed before it runs it again: a cloud that cannot be reached or a full Drive gives no loop. A check of a file waits while a copy of that file is on its way. The engine removes a record when its check and the copies that follow from it have ended. A check ends with no copy when the file is gone and when the list shows no write of that moment. A check that waits for a late write ends with its last look. A check ends with no verdict when the list holds no version of an upload that had an answer, when it holds none of the base, when the profile syncs another cloud folder than the one the upload wrote into, when it is older than 30 days, after which Drive can remove a version, and when it failed 20 times. A check that ends with no verdict writes one line to the log, with the file and the reason, and so does a record that is too old when the daemon starts. A copy ends only when the file or the version is gone. When its session or its folder is gone, it starts again: it reads the place of the file and opens a new session.

**What the check cannot do.**

- A version whose writer set its time outside those bounds is not found: a write that lands inside the commit of an upload with a time of another day, or one from a clock that is minutes ahead. The list has the time alone to tell such a version from the history of the file. It stays in the version history of the file in Google Drive.
- A check that runs late keeps one version too many, as described above.
- A device that had no connection from its upload on can miss what a late write went over. Drive has to date the write when it had the bytes, no list may come in between, and somebody has to save over the late write: another device, or this one with its next save. The list is the same then as after an upload that landed in time. The version that is missing is in the version history of the file in Google Drive.
- A newer save of this device whose own answer was lost too gets no copy, when somebody saves over the late write before the engine puts that save back. It is then only in the version history of the file in Google Drive.
- A check for a late write can keep a version too many. When Drive dated the write when it had the bytes, a version that this device had and saved over in the last minute can get a copy. And a person who gives the file the text of such an upload again in Google Drive inside the 24 hours looks like a late write.
- A version whose writer set an older time (Drive for desktop, for a file that it saved with no connection) is not the one right before the late write in the list. It is not found when the late write went over it.
- A stop in the seconds after one of two tries with the same text ended its check can make that version count for the other try too. A version of another device that the second one goes over is then only in the version history of the file in Google Drive.
- A check with no id for the version of its upload goes by content: the write of an upload whose answer did not come, and a write that left no record. When the list holds that content two times, the check takes the last one for the upload. A write of the moment of the first one is then not found, and stays in the version history of the file in Google Drive.
- The device whose upload holds the name keeps the version of the other device. Until that device runs Vapor and its check reads the versions, the version of the other device is only in the version history of the file in Google Drive, which can remove a version after 30 days. A device that sleeps right after its upload keeps the copy waiting for that long.
- A state database that is set aside takes the stored records, the records of the uploads, and the index rows with it (`state-schema-migrations.md`). The checks that waited are not made, and the engine has no base for a write that left no record. A version that such a write replaced unseen is only in the version history of the file in Google Drive.
- What stays open is in `docs/tasks/core.md`.

### Two objects of one name in the cloud

Google Drive lets two folders, or two files, in one folder have one name. A person makes such a pair with a rename or a move in the browser. A path stands for one of the two, the one that Drive made first, and Vapor syncs that one. The other one, with everything in it, is on no path: no listing shows it, and it comes down on no device.

**Equal files become one.** Two files with one content (the same hash and size) need no question. The one that Drive made first stays, on every device, and the later one goes to the trash of Google Drive. A program that puts a backup under the name for a moment makes such a pair too, so a pair stands for 10 minutes first (`EQUAL_TWINS_WAIT_SECONDS`), counted in memory from the listing that showed it (`folder_twins.rs`). Then the engine asks each minute whether this device is ready:

- Something is queued or under way at the path, or the ignore rules of the folder are not known: the pair waits, however long that takes.
- The row of the path names another one of the files: after 30 such looks the user is asked.
- An ignore rule hides the name: the pair is no business of Vapor any more.

One listing of the folder then says who the files belong to and whether they are shared (`Provider::take_equal_twins_out`). A later file of somebody else, or one that is shared while the first one is not, stays, and the question says why. Such a pair is looked at again once a day, so the later file goes by itself when that reason is gone. For the others the provider stores a record, as for a create ("The check after a Google Drive create"), and the next polls take them out within their budget: a new read of both, which asks for the owner and the sharing again, the trash with the mark `vaporTwin`, a read after it, and the way back when the first one left in that moment. A stop between two steps loses nothing. When the new read calls the removal off, the provider asks for one listing of the folder, and the engine sees the pair as it is now. When Google Drive refuses a removal, the later file stays, the user is asked, and Vapor tries again once a day. A `pull-only` profile touches none of them and asks nothing about equal files.

**The question.** All other pairs of a folder are one question (`folder-twins`), with the size and the date of each object. `keep-both` gives each later one a number, by its id (`Provider::rename_objects`). For one name of files, `keep-1` keeps the first of the list, and so on, and for several names `keep-newest` keeps the newest of each (`Provider::keep_one_twin`). What does not stay goes to the trash of Google Drive with the mark `vaporTwin`, so no device reads a removal of the path in it, and it goes only while each file is as the question showed it and the one that stays is still there. Each such file has a record too. It is stored before the first request, so a lost answer or a stop in the middle of a choice ends as the user said. A choice stands above a removal that waits for equal files of the same name. The record of such a file that is in the trash already stays: it is what brings the file back when it must not go. Google Drive refuses to put a file of somebody else into the trash: that file stays, and the question comes again. No answer removes or merges a folder. `skip` ends the asking while the same objects have the name. A mirror changes no name in the cloud, so it offers only `skip`. A profile that becomes a mirror drops the stored removals: `push-only` those of a choice, and `pull-only` all.

An ignore rule can hide one of the objects and not the other, such as a rule about folders. The question says which one is hidden. The feed tells of a change in a folder with such a question, and one listing of the folder answers it. When a name has one object there, the same pass compares that name, and what waited for it goes on.

**No text leaves this device for it.** An object of the pair that is on no path is alive. So "no object at the path" is no removal, and another file at the path is no new version. Vapor asks where the object is that the file here synced with, by its id. This is one look for each reader: a removal in the feed, a scan that misses a file, an upload of a synced file, and a download that finds another file at the path. The answers for a file that has nothing at its path (`Provider::look_for_removal`):

- Its object is in the trash, alone or with a folder above it, it is gone for good, or it is out of the cloud root: the removal goes on.
- It is alive, and the path that it has now stands for it: somebody moved it (`RemovalLook::Moved`). The removal at the old path goes on, and the file is at the new one. When this device has no room there, because a folder has that name here or a file has the name of the folder, the file stays at the old path. It is asked for again when the object comes down under its new name, and else by the next whole scan. A file can take the name of its own folder. That folder is in the way only while something else is in it, or while the user is asked about it. When the other files in it are on their way out, the removal waits for them.
- It is alive, and no path stands for it (`RemovalLook::Shadowed`): the file here stays where it is, with its row. Another object has its name, or the name of a folder above it. Or its new name is one that no path can carry, such as one with a `/`.
- No answer: the removal waits and looks again, as for each look that fails.

When another file is at the path, and the object of the file here is alive with no path of its own (`Provider::is_shadowed`), both texts stay: the file here becomes a conflict copy, and the other one comes down under the name. A file that somebody takes back out of the trash is such another file, when the user made a new one of its name since. Two equal texts make no copy, and the row is the one of the object that has the path from then on.

A folder and a file can have one name too. The one that is here stays, and the other one does not come down. The scan that finds only one of the two under the name judges the pair again. That is the look at the name when one of the two leaves it ("The end" below), and else the next whole scan. When the last neighbour of a file leaves the folder whose name the file has, or the removal of a folder finds a file at its name, that one name is compared in the folder above at once. Then an unchanged file or folder here gives way, by the same looks as above, and the question about a file against a folder that came with the shared name closes. A file whose row does not vouch for it is a question. A folder that leaves one shared name for another one still has no path: its files stay, the file with the first name does not come down, and only the question about the second name is open.

A folder here can hold files of both folders. The rows of those that have no path carry a mark (`displaced_id` is their own id then). A look sets it, and so does the moment in which a folder here gets the id of another cloud folder. A listing takes it off each file that is in that folder. When the cloud removes the folder that has the path, no file with a mark goes. In `pull-only` each file of such a folder gets a removal of its own, which asks where its object is, and the folder goes with a later scan.

A scan and the feed give the row the id of the object that has the path. The row keeps the id that it had as well (`sync_index.displaced_id`), until the two sides are compared or that object has the path again.

This holds in `two-way`. A `pull-only` profile removes no file for a name either, and a file that has the path replaces the one here, as each file of the cloud does there. In `push-only` nothing here goes on the word of the cloud: the names of this device hold, so a folder that got the name of another one gets its own name back.

**What a user sees until one of the two has another name.** A folder `docs` syncs, and somebody gives an older folder the name `docs`. The older one comes down into `docs` here, and the files that were in `docs` stay next to its files. When the folder that got the name is the younger one, it stays here under its old name, and `docs` does not change. Until one of the two has another name:

- An edit of a file that stays so waits, with a reason in the status (`CLOUD_NAME_WAIT_REASON`). By its path it would go up as a new file next to its own object. When the other entry is a folder that an ignore rule hides, the edit ends with the question about that folder, as each edit there does. The wait looks again after one minute, and then after longer times up to 30 minutes. It counts no try. When the folder of the file itself gets the free name, the edit and the new name meet: the edit goes up under the old path as a new file, and the older text comes down under the new name, as for each save that meets a new name.
- A file that both folders have with one text is the one of the folder that has the path, as after a copy of a whole folder. An edit of it goes into that one at once.
- A new file in `docs` goes into the folder that has the path.
- A new file in a folder whose name a file in the cloud has does not go up, because Google Drive takes nothing into a file (403 `parentNotAFolder`). The provider finds that before it sends anything (`ProviderError::a_file_has_the_name_of`). The new file waits with the same reason as an edit (`CLOUD_NAME_WAIT_REASON`), and looks again after 2 seconds at first and 30 minutes at most, because each look reads the whole file. The feed brings the other file, and its download opens the question about a file against a folder. Then the upload ends, as each one under such a question, and the walk after the answer sends it. It also ends when Vapor is about to remove the file with the name, because that removal walks the folder when it is done.
- A file that the user removes here, or moves to another folder, stays in the cloud, in the folder that does not sync. Nothing is at its path there, so nothing is removed. It comes down again when that folder gets a name of its own.
- A file that somebody removes from that folder in the cloud goes here with the next whole scan, at most 24 hours later. The feed gives no path for it.
- Each device makes its own conflict copies, one for each file that both folders have with two texts. So two folders with 300 such files give 300 copies on each device.
- The question comes with the listing that shows both, mostly at once. For a folder or a file that Vapor did not know before, it can come only with the next whole scan. When Vapor made both, and the later one less than 10 minutes ago, it comes with the next whole scan ("A listing while the pair is young", below).

**The end.** With one of the two under a free name, both have a path. Edits and new files sync again. The feed names only the object that left the name, by a new name, by a new place, or by its removal. So the Drive provider keeps which objects share a name, as a listing of their folder or a lookup of the name last showed them, and when the feed says that one of them left, it reports the name for a walk (`FolderMoved`). It keeps an object that left the name until the feed told of it: a listing before that can be one that no scan asked for, such as the one before a removal of the folder. The walk compares that one name in the folder above, and then what is under it. The other object comes down, what somebody changed in it meanwhile comes too, and the question ends when the listing shows one object of the name. This needs no whole scan. It is the same when the user removes the first one on this device: the other one comes under its name a minute later. When the other file comes down before the removal of the first one is seen here, it takes the place of that file as each new version does. The text before is then in the trash of Google Drive, and not in the one of this device. A start of the daemon knows no such name before its own scan, which does the same. The user can have answered that they want to hear no more of the name: then only the question is gone, and the rest is the same. A folder here that also holds files of the second one is not renamed in one step: only the files of the folder that got the free name go there. A listing that shows a file at its own path again takes the id of the other folder off the folders above it, so a later rename of that one takes nothing of this folder along. And a file that goes because its object has a new path is brought down there at once. A row that knows no id of its object cannot ask, and its file goes as before.

**Cost.** Nothing for an upload, an edit, a rename, or a removal of this device. A removal that the feed told of costs nothing more. For one that a scan finds, the request with the id takes the place of the one for the trash. A file that is alive under another path costs one lookup more. One that no path stands for costs two requests for each folder above it, and the other files of its folder use that answer for one minute.

### The check after a Google Drive create

Drive lets two objects in one folder have one name, and a create is a lookup of the name followed by the request that makes the object. Two devices that send the same new file, or make the same new folder, in the same moment both find the name free, and both create.

**Which object a name stands for.** The one that Drive made first, by the time that Drive gives an object when it makes it (`createdTime`), and the one with the lower id when both carry one time. One function gives that order to the lookup, the listing, the changes feed, the cloud root, and the check below, on every device. So the later object reaches no device, and taking it out changes nothing that a device syncs. No request of Vapor sets that time, so the order of two objects that Vapor made never depends on the clock of a device.

The program that makes an object can set that time itself, and a desktop client can send the time of the local file. The rule takes the time as the object carries it. An equal object that carries an earlier time has the name, and an object that carries a later time leaves it to the object of this device. With a time from more than 10 minutes before the upload this check takes no object out: such a file can be a new one, or an old one that somebody just gave the name. The pair then waits as each pair of equal files does ("Two objects of one name in the cloud").

**A file in the second folder of one name.** The changes feed builds the path of a file from the names above it, so a file in the folder that lost the name reads as a file of the path. It is not the object at that path, and a change or a removal of it is no change of the path. The provider compares the folder of the changed file with the folder that its maps hold for the path. When the two differ, a request says which folder the path names. When a request that settles a name fails for a path that has an object, the path keeps that object, and the provider reports the path for a walk of its folder.

**The record.** A create leaves a follow-up record with the engine, like the check after an overwrite: the id of the folder, the name, and the hash and the tag of the upload for a file, or a random token for a folder that an upload makes on its way. A folder carries its token as a property (`vaporMade`). The record holds no token of the sign-in. The provider reports it before the request goes out, and ends it at once when Drive refuses the request. A request whose answer did not come can have made the object, so its record stays. When an answer gives the id of the object, a new record with the id takes the place of the first one, so a check that a stop cuts finds the object by its id, also under another name or in another folder. Each create has a record of its own: a second create of one name does not end the record of the first.

**The read.** The first changes poll after the answer of a create reads the name. It needs no wait. Drive gives an object its time at the end of the request that makes it, and a read that follows the answer of the later one of two creates showed the first one every time (`provider-onboarding.md` §What Drive says of a new object). The creates of one folder share one listing of that folder. A folder that one page of 1 000 does not hold is read name by name. The own object is the one that carries the tag and the hash of the record, or the token.

- The own object is alone, or Drive made it first: the check ends.
- Another object keeps the name, it is a file with the same hash and size, and Drive made it in the time of this upload: the own object goes to the trash of Drive. The same request writes a property on it (`vaporTwin`) with the id of the object that keeps the name. The time of the upload begins 10 minutes before the lookup that found the name free, and ends when Drive made the own object. The record holds how long that lookup was before the create, so two devices that send the same large file count as one moment. A sleep of the device in that time does not count.
- Another object keeps the name with other content, or it is an older file, or one that had another name first (`originalFilename`), or a move of Vapor brought it there, or a file meets a folder: both stay, and the next listing asks the user about the name, as for any two objects of one name. Such a file got the name after the lookup. It can be renamed again or removed, and the path would lose its file with it.
- The own object is not under the name as the create left it (another name, another folder, another tag, other bytes): the check ends.

A check that ends with the own object under the name binds the path, when no look bound it, to the object that the name stands for.

**The echo of a create.** The changes feed reports the object that a create of this device made. While the check of that create is owed, the provider sends no lookup for that entry: it notes where the object is, and leaves the path bound to no object. The read of the check binds it. Until then a look at the path reads the name, as for a path that has no object, so a save, a removal, or a read in that time acts on the object that a lookup at the echo would have bound. A rename in the cloud before the object's first entry, before or after the check, is still one move from the place of the create. A stop of the daemon loses the note. The id of the path and the record of the check come back from the state database at the start, as they do when no echo came.

**What protects the removal.** The device takes out only the object of its own create, and only after a read of the same poll showed both objects with one hash. Nothing is deleted for good.

- The answer of the request is the object as it went. When it was no longer what the read showed (other bytes, another name, another folder, another tag), it comes back out of the trash.
- After the removals of a folder the names are read again. The own object comes back when the other one does not have the name any more: it is gone, in the trash, under another name, or in another folder. The path would have no object, and that would read as a deletion. When the other object still has the name and holds other bytes by then, the own object stays in the trash. It was compared: it held the same bytes as the other one, and those are the bytes that the newer write replaced. With one object that version is gone in the same way, and here the trash of Drive keeps it for 30 days.
- The way back is one request: out of the trash, and the `vaporTwin` property off.
- A read that fails removes nothing, and the check runs again at a later poll.
- The record of the check ends only when both reads were made. When the answer of the request did not come, the read after it failed, the way back failed, or the daemon stopped, the record stays. The next poll, or the next start, reads the own object by its id (or finds it in the trash by its tag, when no answer gave the id), and the object that its `vaporTwin` property names, and finishes: the own object stays in the trash when it went as the create left it (its bytes, its name, its folder) and the other object still has the name, and it comes back in every other case. A folder that stays in the trash first gives what came into it as it went to the folder that has the name, as a merge does ("Two folders" below). An object in the trash with no such property was removed by a person, and is left alone.
- A check that fails 20 times for a reason that time does not mend ends. An object of it that this device put in the trash is taken back out first.
- An object that an upload of this device writes into is not taken out. An upload does not start into an object that is taken out at that moment, or that this device put in the trash as the later one of two: it is tried again, and its lookup finds the object that keeps the name.

**A save before the check.** The user can save a new file again before its check ran. A lookup can have bound the path to the own object before Drive showed the other one, and a save into the own object would be in an object that no device syncs. So an upload whose target is an object of this provider with a check still owed reads the name first. A later twin leaves at once, and the save goes into the object that keeps the name, guarded by the hash of the index row. When Drive shows the own object alone, the upload takes it, and looks at the name one more time before its commit. If another object has the name by then, the upload ends with no write and is tried again.

**Two folders.** The device whose folder Drive made later merges it into the first one. A child whose name is free there moves, with no content written. A file that this device made, with a file of the same hash under its name there, goes to the trash as above. A folder that this device made, against a folder there, is merged the same way. Inside a merge the folder decides, not the time of each file: what is in the folder that stays, stays, and only one device acts. A child with other content there, and a child with a twin there that this device did not make, stay where they are. The own folder goes to the trash when a listing shows it empty. A listing after that request shows a child that came in between. That second listing has no filter for the trash, and counts every child that did not go to the trash by a request of its own (`explicitlyTrashed`): Drive reads each child of a folder in the trash as in the trash, also one that came in after the folder went. Such a child moves into the folder that stays, to a name that is free there, and it is out of the trash with that request. The own folder stays in the trash. Drive brings a folder back from its trash with every entry in it, also the children that this merge put there because the folder that stays has them (`provider-onboarding.md`, "What Drive says of a folder in the trash"), so a way back would undo the merge. A child that came in and whose name the folder that stays holds cannot move: then the own folder comes back with everything in it and stays, because keeping the child wins.

Each pass of a merge reads the own folder by its id, and the folder that stays together with each folder on its way up to the cloud root: Drive reads a folder in a folder that is in the trash as not in the trash. The folder that stays is read the same way after the removals of a pass, before the own folder goes, and after it went. When a person removed it, renamed it, or moved it, or a folder above it, the merge ends: nothing more moves, and the own folder stays under the name with what it holds. When that folder is not in the synced folder any more, what left the own folder comes back first (see below). When a person removed the own folder, its removal is theirs to sync, and the merge ends too. When a pass finds the own folder in the trash with the mark, an earlier pass put it there and did not see its end. With the folder that stays at its path, the own folder stays in the trash, and what came into it moves into the folder that stays. The request that moves such a child takes it out of the trash too: Drive marks what a folder in the trash holds as in the trash a moment after it came in, and a child with that mark keeps it in its new folder. It comes back when the folder that stays left its path, and when a child that came in cannot move. A folder that comes back brings back the children that the merge put in the trash, which keeps data.

**A first folder that somebody removes during a merge.** A person can remove the folder that stays between the look of a pass and its moves, and Drive takes a move into a folder in the trash with no error. The person removed that folder, and not what came into it or gave way to it in the same moment. One rule holds: a merge gives back everything that it moved or that gave way, unless it saw the folder that stays at its place after the last move. Three ends give nothing back. A person removed the own folder, so there is no folder to give back to. Drive refused a step 20 times, which leaves a warning in the log. Or the record of the merge is older than 30 days. So what left the own folder comes back into it before the merge ends, also what left before the removal: Drive does not say which of the two came first. This holds in every merge, also in the one of two cloud roots, and only while the merge runs: mostly seconds, and minutes for a folder with hundreds of files. A person who wanted the folder gone with everything in it sees it come back one time and removes it again.

- **What moved.** The request that moves a child writes `vaporJoined` on it, with the id of the own folder, so neither a lost answer nor a stop parts the two. A child comes back when it is in the folder that stays and carries this id. An entry in another place is left alone, whatever it carries. The way back is one request for each child: the move, out of the trash, and the property off.
- **What gave way.** A child that went to the trash because the folder that stays had it too comes back when that other one is still there. When that folder is gone for good, nothing says what became of the other one, and the child comes back too.
- **A folder inside.** Its own merge can have ended before. The `vaporJoins` on it names the folder that it went into, so a new name, another folder of that name, or a removal of that folder by itself changes nothing. What moved comes back first, and then the note on each folder is followed, because a folder that something left can have moved too. When the folder that a note names only has another place in the synced folder, the files stay in it.
- **What a person did by itself stays.** An entry that went to the trash by a request of its own (`explicitlyTrashed`) stays there, and nothing comes back for it. When the folder that stays only has another name, or another place in the synced folder, nothing comes back either: the person has these files there. With a name that no path can carry, or a place outside the synced folder, they come back.

Before the first child leaves, the merge writes `vaporJoins` on the own folder, with the id of the folder that stays. By it the next start of the daemon knows that a merge was under way, also when only one of the two folders is left, or when a third one has the name by then. One pass brings everything back, one request for each entry, and the changes feed waits for it: with several hundred files that takes minutes. An entry that Drive refuses keeps no other one away, and the next pass asks for it again, 20 times at most. Until all are back, the own folder, a third one, or nothing is under the name, so each listing and each lookup of the path fails and is tried again: a scan would take a file that is not back yet for removed. After a start, a new folder of the earlier run that is not under its name is held the same way until its first check, mostly for one poll. A merge that ends well leaves `vaporJoined` on what it moved. The property names a folder that is in the trash by then, no later merge has that id, and taking it off would cost a request for each child. When the daemon stops right after a good end, before it stored that end, and somebody removes the folder before the next start, everything comes back one time too.

A merge of two cloud roots does the same ("The cloud root" below). The record of its walk names the highest folder, and each folder under it gets `vaporJoins` before something leaves it or a folder in it. There the first cloud root takes the place of the synced folder: a folder that got another name or another place in it keeps its files, until a new folder has its old name. Then they come back first, because a note names one folder. When such a merge ends early while the first cloud root is still there, each folder in the own one is asked for itself. A first cloud root with another name is out of the synced folder, so the files come back from it too. No read waits there: a scan in the moment of the way back can take a file from this device, and it comes down again.

A pass first finishes the removals of children that an earlier pass did not see to their end (the record of a child whose object the folder does not list any more), and only then takes an empty folder out: a child that comes back out of the trash is listed again. The other object of such a child can be in the folder that stays. A merge of a folder in a folder runs first, and the outer one waits for it and spends nothing meanwhile.

From the start of a merge the maps of the provider name the folder that stays, and what the own folder holds comes over step by step. Until a child moved, a listing of the path and a lookup under it read the own folder too, so a scan does not take that child for gone from the cloud and put its local copy in the trash of the device. A listing reads the own folder before the folder that stays, and a lookup that finds the name in neither folder reads the folder that stays again: a child that the merge moves in the meantime is in one of the reads. A name that the folder that stays holds stands for its object there; a name that only the own folder holds stands for the child in the own folder. Such a child is not where its path says yet: no map of the provider keeps it, and a write to it, or to a path under it, waits until the merge moved it. A read of the own folder that finds no folder is tried again; it never says that the path is empty. The same holds after a start, before the check of a folder of this device that Drive made later than another one of its name, and for a folder of this device inside it. In the time of a merge no write of this device goes to the path of the folder or under it: an upload, a deletion, and a move are refused and tried again, and so are a new folder and a move into the own folder by their ids. An upload of this device that is on its way into the folder lands there first, and the merge moves its file. A save of a file in a new folder whose check is still owed reads the name of the folder first, and waits for the merge when the folder is the later one of two. A child that another device adds during the merge moves like any other. A folder that keeps a child stays. Its token goes in that step, so it is no folder that a device still takes out, and the walk that follows asks the user about its name at once.

The record of a file waits for the record of the folder that holds it: a merge takes the record of a child as the proof that this device made it. A file that moved keeps a record for its new folder, where it can be the later one of two again.

**What the device itself learns.** After its own object left, the path is the other object:

- The maps of the provider bind the path to the other object at once, and forget the id that left.
- The changes feed reports the own object in the trash. The request that put it there wrote the `vaporTwin` property in the same step, so the entry carries it. An object in the trash with that property is no removal of its path, on this device and on every other one, also after a restart with the old id restored: the provider drops the binding and asks for a walk.
- The engine learns the id of the object at a path from a listing. The provider reports the path for a walk of the folder that holds it (`FolderMoved`), one change for each folder, when the removals of a burst are done. A poll that keeps the cursor of the feed keeps no memory of these walks: when the tick that reads it fails before it queues them, the compare waits for the next whole-scope walk, at most 24 hours later and at each start, and nothing is removed.

An object that carries the property and is not in the trash (a person took it back out by hand) is an object like any other: it is listed, and it syncs. When a person removes it later, the feed entry still carries the property and does not say who removed it. The provider reports the path for a walk, and the walk finds no object under the name: the deletion goes on from there, by the evidence of the sync index.

Drive empties its trash after 30 days, and the feed then gives the id of the object and nothing else. A device whose index row still holds that id gets the removal of the path. The engine asks Drive for the path before it removes a local file, and only a lookup that answers "no object" confirms a deletion: it finds the object that keeps the name, and removes nothing.

**A listing while the pair is young.** Two files with one hash that both carry the tag of an upload, or two folders that both carry a token, give no question and no warning for 10 minutes after Drive made the later one: its device still takes it out. The check runs at the first poll after the create, and 10 minutes are ten polls at the slowest cadence. With the test account, two devices that filled one empty folder at the same moment with 121 files in 11 folders made 61 pairs: 58 files went to the trash and 3 folders were merged, the last one 106 seconds after the start, at most 7 in one poll. After the 10 minutes, and for every other pair at once, the listing asks. A pair of a new file and an older one with the same content waits the 10 minutes too when both carry a tag of Vapor, because a listing cannot tell how long the upload of the new one took. Nothing asks for a listing at the end of the 10 minutes: the question comes with the next one of that folder, at the latest with the daily scan.

A burst that takes longer, or a device that was away, leaves pairs that are older than that when their turn comes, and a listing can have asked about them. A question about a name goes when a walk of everything finds one object under the name. So when an object leaves that was older than the 10 minutes, the walk that the provider asks for is one of everything, and the question goes with it.

**Cost.** A create costs what it cost before: the lookups of its path and the request that makes the object. The check adds one listing for all the creates of one folder that one poll finds due, and nothing more when the name has one object. A removal is one request, and the removals of one folder in one poll share the listing after them. A poll starts 8 requests here at most, the number that the check after an overwrite has, and the reads that a removal owes come on top. A burst is worked off over several polls, and so is a merge: a read of each folder in each pass, one request for the note on the own folder, and one request for each child.

**A stop of the daemon.** The engine stores the record with the tick, and the next start hands it back. The check runs from its start. An object that a removal of the earlier run put in the trash is found there and read again, as above, so a stop between the request and its reads leaves no object in the trash that was not compared. A merge lists its folder again and goes on.

**A create with no answer that comes late.** The request for a new file or a new folder can end with no answer, and Google Drive makes the object some seconds later. The next try found the name free by then and made another one. The check of the first create finds no object, and its record does not end: it waits for the feed, which tells of the object when Google Drive makes it. The name is then checked again, and the later one of the two goes, as for two devices: a file that comes more than 10 minutes after the second one stays, and the path asks about it. The record waits for 24 hours at most, for 256 creates of a profile at most, the newest ones. It costs no request and holds no other check back meanwhile. No upload waits for the object: the next one looks for the folder under its name, finds none, and makes it. A start of the daemon checks each of these creates one more time. An upload that comes before that check reads the trash under the name too, because the stop can have cut a join, and makes the folder at once when neither read finds it.

**A create that left no record.** A daemon that is killed in the tick of a create has stored no record of it. A new file has no index row, so `Provider::note_unrecorded_write` has no base to give. The record of the upload tells the engine instead (§Conflict handling): the engine wrote it before the upload went out. When the engine looks at a path with no index row and with such a record, for an upload or after a download of the path, it tells the provider the path and, for each upload in the record, its hash and its op-id (`Provider::note_unrecorded_create`). The record decides, and not the object that the path names: the path can name the object that another device made first, with the object of this device next to it. The Drive provider owes the check of a create from that call, and the engine stores its record in that tick. The call makes no request. When the provider does not hold the id of the folder, the poll reads it first. An upload that the provider knows from its own run has its check already and gets no second one. The row that follows the look takes the record of the uploads with it, so the engine tells of an upload one time; a look that runs again before that row tells again, and the provider starts nothing new. The cost is one read of the name for all the uploads of that name, one time. When the name holds no object with the tag of such an upload, the check reads the trash under that name one time too: a removal that a stop cut can have left the own object there, and the check finishes it as for any other record. When neither read finds an object, the create can still come late, and its record waits as above.

**The cloud root.** The walk to the cloud root makes each folder of the path that is missing (`Provider::ensure_cloud_root`). Two devices that start one profile at the same moment both find the path free, and both make it. After its creates the walk reads the path again and takes what the path names: the folder that Drive made first, when Drive shows it by then. The walk leaves one follow-up record for the folders that it made: the folder above the highest one, the names, the ids, the time, and one random token that each of these folders carries (`vaporMade`). The check of the record runs at the first poll after the walk, and again when the changes feed shows a folder at the place of one of these folders. It reads each of them from the highest one down, and stops at the first one that Drive made later than another folder of its name. That folder merges into the other one, as two folders do above, and a folder of the walk inside it merges into the folder of its name there. The other folder must be one that Vapor made (it carries `vaporMade`), at most 10 minutes (`TWIN_GRACE`) before the own one. A file there, a folder that a person made, and a folder from another time end the check, and the path asks about them as for any other folder. The same rule holds for each folder of the walk below the one that merges: where the folder made first holds an object of its name that is no such folder, the merge stops. The check only starts the merge. The merge acts from the next poll or call on, when the engine has stored its record, so a stop after any of its requests leaves the record.

The first device has a record too. Its check reads each of its folders, because the device that made the highest one first can have made a lower one second. The record ends when each folder keeps its name and the later folder shows next to the highest one. It also ends when no check is due and the feed shows that later folder in the trash with the mark of a later twin.

- The walk took the folder made first (the common case). The folders of the walk hold nothing. The merge lists them, and the highest one goes to the trash of Drive with the `vaporTwin` mark only after that listing showed it empty. The engine has no part in it: the cloud root that the profile adopted is the folder made first.
- The walk took its own folder, because the read after its creates did not show the other one yet (the rare case). The profile adopted the later folder, and files went into it. The provider moves nothing out of that folder on its own: it reports a change of the cloud root, and the check of the root finds another folder at the path. The engine holds the profile while the provider merges the folder, and then takes the folder made first as the cloud root (§Root identity, "Two cloud roots of one path").

A child of the later folder moves when its name is free in the folder made first. A file whose name a file there holds goes to the trash with the folder only when this device made it and it still holds what this device sent, whatever the other file holds: the device has that content, and with no index row the scan after the switch keeps both versions. While the record of the walk lives, the records of the creates in its folders wait for it, so the merge knows what this device sent. Anything else stops the merge, and nothing goes to the trash: a file that another device or a person made or changed, a folder that this device did not make, a folder of the walk that has no twin there, a file against a folder, and a folder that holds more than one page of a listing (1 000 children). Both folders then stay, and the profile of the later one asks `root-replaced`, as for any other folder at the path. No child gets the name of a conflict copy.

The folder made first is read again before each round of moves, and the merge stops when it left its place. When a person removed it or gave it another name, what moved into it comes back first. A listing of Drive can be behind: when the listings do not show a folder of the walk, the merge reads it by its id before the highest one goes to the trash, and waits when it is still there.

A child that comes into the later folder while it goes to the trash is found by the listing after that request, as for any merge: it moves into the folder made first at a free name, or the folder comes back out of the trash and the merge ends. In the common case that folder is then outside the cloud folder of every profile: no file is lost, what it holds does not sync, and nothing asks. A folder that comes back loses the `vaporTwin` mark in the same request, and the cloud root that went to the trash inside it loses its own after that.

The record lives 20 minutes (`ROOT_RECORD_LIFE`, two times `TWIN_GRACE` of 10 minutes): 10 minutes for a check to find the other folder, and 10 more for the merge that it starts. A check that finds no other folder in the first 10 minutes ends the record, and so does a merge that ends or stops. A folder that an upload of this device still writes into waits for it within that time. A merge spends at most 64 requests in a poll or in a call of the engine, and at most 3 more for its end. The way back of what moved comes on top, and so does one note for each folder below the highest. They are no part of the 8 requests that a poll has for the checks of files and folders: one pass over a path of four new folders takes more than those.

A merge whose time is over gets one last step. When its folder is in the trash and holds nothing that moved nowhere, the merge is done. In every other case the folder stays, or comes back out of the trash, and the merge ends with no switch. A last step that Google Drive does not answer keeps the record and runs again at the next poll or call, with one INFO line the first time: a folder with files that moved nowhere never stays in the trash because of an outage.

The engine stores the record with the tick, and the record says which folder merges into which. A merge that a stop cut goes on from what Drive holds at the next start, whatever its age: a record whose time passed while the daemon was off gets its last step.

**What the check cannot do.**

- A person, or another program than Vapor, moves a file from another folder to the name that this device sends at that moment. Google Drive made that file at most 10 minutes before the upload began, it always had that name, and it holds the same content. It counts as made there, and the new file of this device goes to the trash of Drive. When that file then goes or moves again, the path has no file, and the content is in the trash of Drive for 30 days. A move by Vapor leaves its tag on the file, so it is known.
- In a merge of two folders the same can happen with a file of any age, because a merge asks for no time: another device makes the folder first and moves an older file into it, and this device makes the folder at the same moment with a new file of that name and content. The new file goes to the trash of Drive. When the older one then goes or moves again, the path has no file.
- Two devices make one new file at the same moment, and an older equal file gets that name before their checks. Each check compares with the older file only, so all three stay, and the listing asks about the name. Nothing is lost.
- A device that sleeps during a large upload can leave two equal files, and the listing asks about the name. Nothing is lost.
- A folder that an upload makes on its way has a record in the provider only, and the engine records the uploads of files. A daemon that is killed in the tick in which such a folder is made has stored no record of it. A pair of folders that this create made stays, and the listing asks about the name after the 10 minutes (`docs/tasks/core.md`).
- Two cloud roots of one path that cannot merge (a child that cannot go, more than one page of children, a folder of the path that has no twin there) both stay, and the profile of the later one asks `root-replaced`.
- Two devices with two cloud roots in one new folder (`/Shared/A` and `/Shared/B`) can both make that folder. The path of the later one then names the folder made first, which does not hold the rest of that path, so its profile asks `root-missing`. The two folders do not merge while the question is open: the engine polls no changes for such a profile. Nothing is lost. The answer that makes the folder again makes it in the folder made first, and the files of the device go there.
- A file that a writer puts into the later cloud root after its record ended stays in the trash of Drive with the folder, for 30 days. In the rare case such a write is a request that a transfer of this device sent before the engine stopped it: the device still has the file, and the scan after the switch sends it to the folder made first.
- A create that the engine tells of is not checked in three cases. In each of them a second object of the same name stays when another device made the name in the same moment, and nothing is lost.
  - The file is in a folder that this device made as the later one of two, or below it. The record that the engine gives holds the path, and the path names the folder that Drive made first. The check reads the name there, finds no object of this device, and ends. The merge of the two folders has no record for the file, so the later folder stays with it, and the listing asks about the name of the folder.
  - The path still has its index row: the cloud lost the object, this device changed the file, and the upload made a new object. The engine tells of a create only for a path with no row.
  - The profile is `push-only`. The record of an upload is written in `two-way` only (§Conflict handling), so the engine has nothing to tell.
- The device of the later object does not run for longer than the 10 minutes. The other devices ask about the name meanwhile. The question goes with the walk of everything that follows the removal.
- A person puts the own object in the trash in the seconds between the read of the check and its removal, or takes it back out, edits it, and puts it back while a read of the check is owed. Google Drive has no conditional update, so the check cannot tell that removal from its own. It takes the object back out of the trash when the other object left the name or the object went with other bytes, and the file comes back on every device. Keeping data wins.
- A daemon that stops in the tick of a removal, before the end of its record is stored, reads the removal again at the next start. When the user removed the file in between, the other object is gone, and the own object comes back out of the trash. Keeping data wins.
- A person deletes the first object in the seconds before the device of the later one makes its check. The later object then has the name alone, so it stays, and the file comes back on the device that deleted it. An equal object in the trash is no evidence of the sync index, and a deletion goes on that evidence only: the user deletes the file one more time.
- What stays open is in `docs/tasks/core.md`.

### The end of a compared deletion

A deletion in the cloud that compares (§Local to remote, item 13) takes the object out of its name first, into the trash of the provider (for a cloud folder on a disk: the comparing area of its trash, below), and then compares what it took with what the engine saw. While the object is in that trash, no listing shows it. When the deletion cannot end the comparison, nothing else brings back a version that it was not meant to remove. So both providers keep a record:

1. The deletion reports a follow-up record before it takes anything out (`provider-onboarding.md`, `take_follow_up_changes`). The record holds the cloud folder of the profile, the path, what the engine saw, and the time. Google Drive adds the id of the object and the op-id of the deletion. The filesystem provider adds the identity in the root marker of the cloud folder, and the place of the file in its trash when the file is there.
2. The deletion ends the record when the comparison ends: the object was the one compared, or it went back to its name.
3. A record that is still open goes to the next changes poll. The poll runs on a worker, under the throttle and the retry rules of the poll, and never on the tick thread. One poll reads 8 records at most, from the one after the last record of the poll before, so a record that keeps failing does not keep the others waiting. When the page of the feed names an object of a record that waits, the poll reads up to 8 more.

A record stays open when the answer of the trash request is lost, when the request that puts the object back fails, and when the daemon stops between the two. The engine stores the record with the tick, and the next start hands it back, as for the checks above. After a crash before that tick, the engine tells Google Drive of the deletion by its own record (§A name or a place that the cloud changed, "A stop with a removal out"). The poll reads the object again (Drive by its id, the filesystem provider at its place in the comparing area), and each answer but the first one ends the record. When another version went back and an earlier request for the object can still land, the record stays for that one:

- **Not in the trash.** Drive does not mark the object `explicitlyTrashed`: the request did not land yet, or a person took the object out. Drive can carry out a request seconds after its answer was lost, on a version that nobody compared. So the record stays for 24 hours after the end of the last request for the object, also over a stop of the daemon, and it costs no request: the provider reads the object again only when the changes feed names it, one time after a start or after a feed that lost its place, and one time at the end. A later deletion of the same object takes the place of the record and counts the requests before it that got no answer. The record stays until each of them landed one time, or until the object is gone for good. A deletion that Drive refuses, with a reason in the answer, leaves no record of its own, because its request never lands. What a user can see in these 24 hours, one time for each request with no answer:
  - Another device removes a newer version on purpose, and it comes back.
  - The removal of an empty folder never landed, the folder got files again, and a person puts it in the trash of Google Drive. All that is in it comes back. When the folder has another name by then, its files come back under the old one.
  - The user changes the profile to `push-only`, and the mirror removes such a version. It comes back, and the mirror removes it again.
- **The version that the deletion compared.** The object stays in the trash. The filesystem provider moves it into the day of the trash of that moment, and with the trash off it removes the file now.
- **Another place.** On Google Drive the request goes by the id of the object. So it also takes an object that got another name or another folder after the look: by another device, or by a move of this device that the cloud makes late. The answer holds the name and the folder of the object as it went. When one of them is not what the look found, the object comes out of the trash where it is, with one INFO line. The path does not name it any more, so the removal is over. The file stays in the cloud under its new name and comes down here, as it does when the new name comes before the removal. The user removes it again when it should go. A folder above it with another name changes neither the name nor the folder of the file, so then the removal holds. After a crash the provider takes the id of the folder from the ids that the engine gives back at a start, and with none the name alone decides. When a move of this device landed late and a second object has the name by then, both can stay in the cloud, with the same content, and the user is asked about the name (§Conflict handling). When the request got no answer and never landed, and another device moves the file in the next 24 hours and then removes it there, the file comes back one time.
- **Another version.** The object goes back to its name, with one INFO line. When another object has the name, the version comes back as a `~conflict-replaced-<ms>` copy next to it, named like the copy after an overwrite. The user sees it the same way: a `conflict` decision in `vapor decisions` and on `vapor timeline`. Nothing is replaced. Drive takes the object out of its trash and gives it the new name in one request, so the folder never holds two live objects under one name. The filesystem provider makes the copy with a rename that replaces no file. A deletion that compares in its own run puts back the same way. Drive takes an object out of the trash into the folder it was in, also when that folder went to the trash since or left the cloud folder, where no device sees it. When the folder of the object is not under the cloud root, the same request moves the object into the folder of its path, which Drive makes again when the path has none.
- **A folder.** Drive takes a folder with what it holds. An entry that came in after the deletion listed the folder moves out of the trash, as in the deletion. When it cannot move, the folder comes back whole under a free name, with one WARNING.
- **Gone for good.** Drive answers 404, or the file left its place in the comparing area. The record ends with one WARNING: if that object was not the version that the deletion compared, that version is lost. For the filesystem provider, a missing file is that answer only in the cloud folder of the deletion: a folder at the path that carries the root marker it had then. A disk that is not mounted takes the folder away, or leaves an empty folder at its mount point, and the check of the root can make a folder at a path that is gone. Such a folder is no answer: the record waits, and spends no try.
- **Another cloud folder.** The profile syncs another folder now. The record ends with no request and one WARNING. On Google Drive the object stays in the trash. In a cloud folder on a disk, a look into the folder that the profile left puts it back (below), and one INFO line then says so. For the filesystem provider, a cloud folder whose name got other capitals since is the same folder: when the paths differ, the record is of the cloud folder of now if it holds the identity of that folder's root marker.
- **No place.** The filesystem provider moved the file and did not note its place before the daemon stopped. The record ends with one INFO line, and the first poll of the run puts the file back (**The comparing area**, below).

The removal of an object that a `cloud-only-files` answer names leaves a record of the same kind before the object leaves its name. It holds the key, the kind, the size, and the modification time that the question named. The poll ends it in the same way: the object that the question named stays in the trash (with the trash off, the filesystem provider removes it now), and another version goes back to its name. The filesystem provider finds the object in the trash by the bytes of its name, which need not be text. Google Drive puts the other version back as it puts back the object of a compared deletion (**Another version**, above): into the folder that it was in while that folder is under the cloud root, and else into the folder of its path, which Drive makes again under the cloud root. The walk to that folder takes only folders: when a file has the name of a folder on the way, the folder is made next to it, the listing keeps the file at that path, and the user gets an `unsyncable-name` question about the name. An object that another act moved out of the folder that the question named comes out of the trash in the folder where it is now. When another object has the name, the version comes back as a `~conflict-replaced-<ms>` copy next to it, and nothing is replaced.

On Google Drive, a compared deletion of a folder can end at a poll with the folder back at its path and with files in it that do not sync. A poll has no way to ask the user: one WARNING says so, the files and the folder stay in the cloud, and the next removal of the folder asks.

A read that fails is tried again at the next poll. An error that says that the cloud cannot be reached now (no connection, a rate limit, a sign-in that is owed, a cloud folder that is not there, full storage or a quota that is used up, a disk that is busy or does not answer in time) costs no try. A disk that is mounted in the folder of the deletion costs one: it can stay there. Any other error costs one try, and the 20th try ends the record with one WARNING that names the error. A record older than 30 days ends with one WARNING, at the next poll or at the next start: Google Drive empties its trash after 30 days.

One object has one open record. A new deletion of the object replaces the record, and waits while a poll reads the object. The engine stores the new record and removes the old one in two writes, and a stop between them leaves both: the next start takes back the newer one and ends the older one, since the newer deletion found the object under its name. A provider holds 4 096 open records at most. At that cap, a deletion that needs a new record fails with a transient error before it takes anything out, and the engine runs it again later.

**The comparing area.** The filesystem provider takes the object of a compared deletion into an entry of its own in `.vapor/cloud-trash/comparing/<install>/<profile>/` of the cloud folder, never into a day of the trash. `<install>` is named after the device id of the install, as the folder of the install in the trash of a volume is. When the comparison ends, the object that the deletion compared moves into a day by a second rename, or goes with the trash off, and another version goes back to its name. So each compared deletion costs one more rename on the volume of the cloud folder. The folders that the entry needed go when they hold nothing. No reader of the trash looks in the comparing area: the list, a restore, and an empty of `vapor trash`, the purge (`trash.retentionDays`), and a take of room see a file only once its comparison ended, on every device and in every profile on that cloud folder. A provider makes its entries, and looks for the ones that a stop left, in the folder of its own install and profile only. A record comes from the state database of its profile, so it ends its entry in the folder of that profile under any install: the device id can change between two runs. A daemon that is killed after the second rename and before the tick that stores the end of the record finds the record and an empty entry at the next start. It then looks at the path of the object in each day of the trash since the deletion began. The object with the size and the time that the deletion compared is the proof that the deletion had ended, and one INFO line says so. With no such object a WARNING names the path. Where the look says nothing (the trash is off, or a part of it cannot be read), the WARNING says that the end could not be checked, and why.

A path in the comparing area is longer than the path of the object in the cloud folder, by about 66 bytes and the length of the profile id. A path in a day of the trash is 30 bytes longer. One call to the OS takes a path of 1 023 bytes at most on macOS and 4 095 on Linux, counted from `/`. A compared deletion whose longer path is past that limit removes nothing: the move fails, and the error names the path and says that the file name is too long. The engine tries again after the wait of each retry, 15 minutes at most, and gives up after 10 000 tries (about 100 days). `vapor status` shows the path as blocked with that reason after five tries. The object stays in the cloud folder until it, or a folder above it, gets a shorter name.

A stop between the take and the end leaves the object in the comparing area. At the next start of the same profile, its record ends it as above. An entry that no record names (the record never noted its place, the state database was set aside, or the profile was made again) goes back at the first changes poll of the run, on a worker: to its path with no replace, and next to it when the path is taken, as a restore names it (`notes~restored-2026-12-07.txt`). A folder whose name is a folder there goes into it, by the same rule for what it holds. It comes back with no op-id, and syncs as a file that is new in the cloud. One INFO line names each path. Keeping data wins: nothing tells what the deletion compared. A move that fails leaves the entry with one WARNING, and the next start tries again. An entry of a provider that still lives in the daemon (a runtime of the profile that still ends) is not of an earlier run: its deletion can still run, and a later start puts it back.

The move with no record needs a device id that `vapor.json` holds, and the folder of that id. An install that cannot store one gets a new id for each run, so the folder of an earlier run is another one, and so is the folder of the old id after a change of `deviceId`. An entry that no record names stays there, in `.vapor/cloud-trash/comparing/<install>/<profile>/`, and so does an entry of an install that is gone. No device lists or removes such a file, and a person can move it back by hand. A record whose place is outside the comparing area of its profile (a day of the trash) moves nothing: it ends at the next poll with one WARNING, and its file stays where it is, listed and restorable when it is in a day.

**A cloud folder that the profile left.** A profile that gets another cloud folder, or another provider, has no next run in the folder before. So the write that adopts the new folder notes the one before in the state database (`root_identity.cloud_left.<hash>`: the path and the identity in the root marker), when it is on a disk and has an identity. A worker then looks into each noted folder: right after the adoption, at each start of the profile, and each 30 minutes while a folder is away. A look does what the first poll of a run does with the entries that no record names: each object goes back to its path, or next to it, with no replace and one INFO line. No record tells what the deletion compared, so the object also comes back when it is the one that the user deleted. The look acts only in a folder that carries the identity of the note. Another disk at the same path gets nothing, and a look makes no folder and no marker.

A note ends in one of three ways:

- Nothing of the profile waits in the folder any more, which is the first look in almost every case.
- The profile adopts that folder again and looks there itself.
- 30 days passed since the change, and one more look could not end it: the disk never came back, or it refuses the move. One INFO line names the folder. A file that a stopped deletion took out then stays at `.vapor/cloud-trash/comparing/<install>/<profile>/<entry>/` in that folder, under the path that it had. No list shows it, and a person can move it back by hand.

Each folder gets its look on a thread of its own, and all of them get 5 seconds together, so a disk that hangs holds up no other folder. A disk that does not answer in that time, or that refuses the move, gets its next look at the next start of the profile. A disk that leaves in the middle of a look, and a folder that another program keeps locked, get a look again in the same run: the note ends only after a look that found the folder there before it swept and after it listed what is left. When several files wait there and one of them can go back later, the look comes again for all of them, and the last look names the files that stay. A folder that another one replaced at the same path is not noted, because Vapor does not know where it went. The same holds for a link at the path that leads to another folder now.

The removal of a profile looks into the folder that the profile has and into each noted one. It starts after the last look of the profile ended, or after the 5 seconds of a look whose disk hangs or is slow. A slow one can still go on then. No file is lost, because no move replaces one, but the log can say that a file stays there that did go back. The user can have moved the adopted folder with no run of the profile since, so the removal looks at the path in the configuration too. Two paths can lead to one folder, and the looks that start together take turns there. A removal looks one time, so its log names each file that stays, also when the disk was only busy. Two mount points of one volume are the exception: the system gives the folder two resolved paths, so two looks can overlap in it, with the same line in the log. On a Linux volume with no rename that refuses a taken name, the file can then get a second name next to its own. A copy of the folder carries the same marker. When the user removes a profile that names the copy, and the disk of the adopted folder is unplugged or its marker is damaged, no line says that a file can wait there.

**Putting back is the safe side.** The poll cannot tell why a version is in the trash. An earlier put-back of this device can have landed with its answer lost, and another device can then have deleted that version on purpose. The poll puts it back all the same, because keeping data wins over a deletion (`AGENTS.md` §4). The other device then deletes the file one more time.

**A stop of the daemon.** A stop (SIGTERM, `vapor service stop`, a profile that ends) loses no record:

1. No new compared deletion starts. A deletion that waits for a worker fails with a transient error and runs after the next start.
2. The engine stores what the provider reported.
3. The engine waits for the compared deletions that run, 4 seconds at most for all profiles together (`STOP_WAITS_FOR_DELETIONS_SECONDS`).
4. The engine stores what the provider reported again.

The first save holds every record that a deletion reported before the stop. The second save holds the records that deletions reported during the wait, and the ends of the deletions that ended. A deletion that still runs at the end of the wait and had reported its record is in a save, and the next start ends its comparison.

**A runtime that fails or ends while the daemon runs.** The engine suspends a profile after a panic of its tick, after five tick errors in a row, and after a tick that the state database did not save. A compared deletion or a move of files that do not sync can still act in the cloud at that moment, and its provider holds the record of what it does. Another job of the workers, such as a hash, a probe, or a step of a transfer, can still run too. The engine trusts no part of the failed runtime for that work:

1. No new compared deletion starts, and the move of files that do not sync stops before its next object.
2. The engine gives the workers that run, the records that the last tick took and did not save, the provider, and the path of the state database to a thread of their own, `vapor-profile-suspended`. A tick keeps what it took from the provider until its commit holds it, because the take is destructive.
3. The thread waits for the workers until the deadline of a stop, 4 seconds, and stores what the provider reported, through a connection to the state database of its own.
4. When a worker still runs, the thread writes an INFO line and waits with no deadline, first for the compared deletions, then for each move of files that do not sync, then for the other jobs of the workers. It stores again after each end.

When no job of a worker runs, no move of files that do not sync runs, and no record waits, the engine starts no thread. A new runtime of the profile starts only after the thread ended, so the drop of the earlier runtime waits for no step of a job on the tick thread, and the other profiles tick on. When the time of the next try comes first, the profile stays suspended, and the reason in its status ends with "it starts again once the work of its earlier run ends". A profile whose runtime ends while the daemon runs (removed, disabled, held, or with other folders, provider, or mode) waits for its workers in the same steps, on the thread on which its runtime ends, and a profile on one of its places is composed after that thread. A stop of the daemon waits for these threads until the same deadline as the compared deletions of the other profiles.

A worker whose call never returns holds its profile. A request to a cloud API fails when no data comes for 120 seconds (`HTTP_SOCKET_TIMEOUT_SECONDS`). A call to a cloud folder on a disk whose volume does not answer has no such bound: the profile stays suspended, or the place of a profile that ended stays taken, until the call returns. Until then, a move of files that do not sync or another job that ends behind it in that order waits for its store too. The stop of the daemon does not wait for it past its deadline.

The longest stop adds the tick under way, the two saves, the wait of 4 seconds, and the 5 seconds for which the process waits for its workers (`SHUTDOWN_JOIN_LIMIT_SECONDS`): about 9 seconds and a tick. Three bounds end a stop with SIGKILL:

| Who stops the daemon | Bound |
|---|---|
| `vapor service stop` on macOS | 10 seconds after SIGTERM (`STOP_KILL_AFTER_SECONDS`) |
| launchd (a bootout, a logout) | 20 seconds, the default `ExitTimeOut`, which the job of Vapor does not change |
| systemd (`vapor service stop` on Linux) | 30 seconds, the `TimeoutStopSec` of the unit of Vapor |

When the process has waited these 5 seconds, it writes one line to the log that names what still runs and how long, such as `an upload (7.2 s), the end of a profile (5.0 s), the workers of a profile (5.0 s)`, and ends. One of these held it. The line names no file.

The state database and the statistics do not make a stop wait for the disk. What the daemon commits is in the log of the state database, and it outlives the process, as after a kill. The close of the last connection would move the log into the database and wait until the disk has both. On a busy disk that and the last write of the statistics took more than the 5 seconds. So a process that ends leaves the log where it is, and the next start reads it. The log is small: while the daemon runs, the commit that finds 1,000 pages in it, about 4 MB, moves it into the database. From the begin of a stop no commit does that. Four waits stay, and each is rare: the first commit into an empty log waits one time, a write of the statistics that moves its own log at that moment is finished first, a transfer that is under way writes its file to the end, and a profile that left a moment before closes its database as always.

A stop does not end the watches of the folders. On macOS the end of a watch (`FSEventStreamStop`) waits for an answer of `fseventsd` with no limit. No answer is needed: the state is stored, and the watch goes with the process. A watch that ends while the daemon runs is ended, and its thread waits. When that is the thread of a profile that left a moment before, a stop waits for it until the deadline of 4 seconds.

The last save ends at about 4 seconds and a tick, before each bound. The wait for the deletions and the wait for the workers together stay under the shortest bound, and `constants.rs` asserts that at compile time.

**What the record cannot do.**

- A daemon that is killed (a crash, SIGKILL, a power loss) before the end of the tick that stores a record loses that record. On Google Drive the engine has a record of its own for a removal that was out, and tells the provider at the next start (§A name or a place that the cloud changed, "A stop with a removal out"). A `cloud-only-files` answer has none: there the version stays in the trash of Drive, and the user can restore it by hand for 30 days. In a cloud folder on a disk the version stays in the comparing area, and the first poll of the next run puts it back at its path (**The comparing area**, above).
- A deletion that reports its record after the wait of a stop, after the last save, leaves no record of the provider on this device. When its request goes out and the process ends before the comparison, the next start goes on as after a kill.
- A mirror deletion compares nothing and leaves no record (§Sync modes).

## Decisions

A decision is a question the daemon parks when an irreversible action
rests on evidence that could be read two ways, and only the user can
say which reading is right. The rules:

- **Scope is the smallest thing that is ambiguous.** A decision holds
  one path or one profile. Everything outside the scope keeps syncing.
  The daemon is never paused because a question is open.
- **Durable and listable.** A decision lives in the profile's state DB
  (`pending_decisions`), with its kind, scope, question, a short option
  list, and JSON evidence. `vapor decisions list|show` read it with or
  without a daemon; the app drives the same command. `vapor status`
  reports the open count (`decisions`), and a `decision` timeline entry
  marks both the opening and the outcome.
- **Answering.** `vapor decisions resolve <id> --choose <key>` records
  the answer in the DB; the daemon applies it on its next tick, or at
  its next start, and marks it applied. Each kind has one applier; an
  answer a build cannot apply is logged and left answered-but-unapplied,
  never silently consumed. An answer whose apply fails (the cloud is
  away, a file is locked) is tried again after 5 seconds, 60 seconds,
  and then each 10 minutes, with one warning for each reason. An
  answer about a sync root is tried again after 5 seconds, then at the
  pace at which a first contact makes the folder: each 15 seconds for
  the local root, each minute for the cloud root. So a user who gives
  the permission or connects the disk waits no longer than that. A
  probe of the cloud root that gets through, after a probe that found
  the cloud away, tries at once an answer that failed for want of a
  route; a refusal keeps its wait. `vapor reconcile` (the app's Sync
  Now) and `vapor resume` try each waiting answer at once, and its
  waits start again.
- **An answer is for the question that was read.** The daemon can
  rewrite an open question under its number, when a version of a
  conflict changed for example. So each question has a `mark` in
  `vapor decisions list|show|resolve --json`
  (`core/daemon/src/decision_mark.rs`): a hash of its kind, scope,
  path, text, options, evidence, and of what each option loses. It
  holds no time, so the mark stays while the question does. `vapor
  decisions resolve --mark <mark>` refuses an answer to a question that
  has another mark now. The command writes an answer in one
  transaction with the check that the question is still the one it
  read, with a mark and without one.

  An answer can wait for the daemon (a pause, a daemon that is
  stopped), and the settings can change in that time. The answer with a
  mark keeps the `loss` that the user saw, in the state DB. When the
  answer would lose more at the moment when the daemon applies it, the
  daemon opens the same question again, with its new `loss` and under
  its number, and a `decision` timeline entry says why. The earlier
  answer is not applied later. The daemon looks before each try, and
  not while a worker carries out the answer. A try that failed, or that
  a restart ended, can have removed a part: only the rest waits for the
  new answer. `prefer-local` ends with a deletion in the queue, and
  from there it is a deletion like any other: it goes by the trash
  setting of the moment when it runs.
- **What an option loses.** Each option in `vapor decisions
  list|show|resolve --json` has a `key`, a `label`, and a `loss`:
  `none` (the answer removes and overwrites nothing), `trash` (what it
  removes goes to a trash, so an undo exists), or `permanent` (what it
  removes or overwrites is gone for good). A surface asks for a
  confirmation before an option with `permanent`, and judges nothing by
  the kind or by the words of a label. Where an answer loses one part to
  a trash and another part for good, the worse value wins. A kind or an
  option that the build has no rule for reads `permanent`. `vapor
  decisions list|show` print the same in words under each option of an
  open question.

  The core computes the value when the command reads the question
  (`core/daemon/src/decision_loss.rs`), from the `trash` setting and the
  provider of the profile at that moment. The state DB does not store
  it, so a question that was asked before the trash was turned off says
  `permanent` after that. For a question that was answered, the value is
  the one of now too, and says nothing about the answer that was given.
  What `vapor.json` does not say counts as no trash, because the daemon
  then keeps the setting that it read before: a `trash` group with a
  value of the wrong shape, and a file that does not parse or does not
  name the profile. So does `trash.retentionDays` 0: the next purge
  takes the file.

  The daemon applies an answer under a setting that is at least as new
  as the answer. Before an answer acts, the tick looks whether
  `vapor.json` is still the version that the daemon read (one `stat`).
  When it is not, the answer waits until a tick has read the new one. A
  `conflict` answer needs no such wait: the command applies it, under the
  file that it just read.

  | Question | Option | `loss` |
  |---|---|---|
  | `root-missing` | `recreate` | `none` |
  | `root-replaced` | `reattach` | `none` |
  | `folder-names` | `rename`, `skip` | `none` |
  | `folder-twins` | `keep-both`, `skip` | `none` |
  | `folder-twins` | `keep-1` and so on, `keep-newest` | `trash` (the one of the provider) |
  | `unsyncable-name` | `rename`, `skip` | `none` |
  | `type-mismatch` | `keep-both` | `none` |
  | `type-mismatch` | `prefer-local` | `trash`; `permanent` for a cloud folder on a disk with the trash off |
  | `type-mismatch` | `prefer-cloud` | `trash`; `permanent` with the trash off |
  | `cloud-only-files` | `keep` | `none` |
  | `cloud-only-files` | `remove` | `trash`; `permanent` for a cloud folder on a disk with the trash off |
  | `conflict` | a version | `trash`; `permanent` with the trash off; `none` when it is the only version left |
  | `one-way-mode` | `enable` | `permanent`: an overwrite has no undo |

  The value is what the answer itself loses, not what a mirror does
  later: the confirmation of the mirror (`one-way-mode`) says that. So
  `recreate` and `reattach` read `none` in a mirror too: both end its
  confirmation, and the profile asks again before the mirror overwrites
  or removes anything. A version that a `conflict` answer keeps in a
  mirror is an edit like any other there (`conflict-resolution.md`,
  the one-way caveat). The undo of `cloud-only-files` `remove` on a disk
  is by hand: `vapor trash` does not list such an object
  (`sync-modes.md` §Safety).
- **A question with no option.** Some questions offer nothing to
  choose: a `root-missing` question in a mode that makes no folder on
  that side (Root identity below). It is open, it counts in
  `decisions`, and it closes by itself when its cause goes. `vapor
  decisions list|show` print what the user can do in place of options,
  with the command for each, and `resolve` refuses an answer with the
  same words and changes nothing.
- **Kinds today.** `root-missing` (profile scope, option `recreate`
  where the mode allows it) and `root-replaced` (profile scope, option
  `reattach`), both under Root identity below;
  `type-mismatch` (path scope) for a name that is a file on one side
  and a directory on the other, with `keep-both` (the local side moves
  to a conflict name and the cloud side comes down under the original
  name), `prefer-local` (the cloud side is removed, guarded, and the
  local side goes up), and `prefer-cloud` (the local side goes to the
  trash, or is deleted when the trash is off, and the cloud side comes
  down; a local folder moves on a worker, and the answer is applied on
  the tick after the move lands). With the trash off nothing brings the
  local side back, so an item that changed after the answer stays, and
  the question comes again. Vapor reads the change time of the file or
  the folder, gives it a temporary name in the same folder, and compares
  the change times of all that is in it with the time of the answer. Then
  it removes the item or gives it its name back. The change time is the
  one that the system keeps, and no program can set it. On a Mac only
  APFS has one that counts: not exFAT, FAT32, HFS+, or a share. There the local side gets the name of a
  conflict copy, and the answer is over. After a stop in the middle the next start gives
  the item its name back, and the question is open again: an answer from
  before a stop removes nothing. A rename that the disk refuses removes
  nothing either, and `vapor status` shows the reason. When the clock of
  this device was set back after the answer, a save can carry a time
  from before the answer, and that file goes. The stored texts say what an answer
  removes and never name the trash, because the user can turn the trash
  on or off before the answer. A link or a special file here that has
  the name of a cloud file or folder gets the same question with
  `keep-both` and `prefer-cloud` only: it never goes up, so nothing
  would take the place of the cloud side. Both answers move the link
  itself.
  An answer applies only while the name is still what the question is
  about: a file against a folder, or a link here against a cloud entry.
  Vapor reads the side here, and the cloud side on a worker.
  When a side is gone or both are of one kind, the answer is recorded
  as applied with nothing to do, nothing moves, and a walk follows.
  When a link took the name here after the question opened, or a file or
  a folder took the name of the link, no answer moves anything either:
  the answer is recorded as applied, and the question about what has the
  name now opens in the same write.
  `keep-both` and `prefer-cloud` first remove the index rows at the
  path and under it: they describe what synced before the clash. With
  no file here they would read as removals made on this device, and
  the cloud side would go. `prefer-local` also acts only while the
  cloud side is what the question showed. The question keeps the cloud
  files that the index could not vouch for when Vapor asked, each with
  its size and its hash or time: the cloud file at the name, or the
  files of the cloud folder that the asker had listed. A walk that did
  not list the cloud folder keeps none. The look of the answer reads
  them again, and lists a cloud folder to its end. When the cloud
  holds another such file, or another version of one, nothing moves:
  the answer is recorded as applied, and a new question names that
  file. A file that left the cloud since asks nothing. Else the
  removal rests on index rows of what the look read, and no answer
  stands in for a row. In one write, each of those files gets a row
  with its size, its cloud time, its tag and id, and its hash when the
  look read one; the deletion is queued; and the answer is recorded as
  applied. With a folder here, the rows under the name go first, and
  the cloud file at the name gets such a row. So the cloud side goes
  into the trash of the provider also when it synced and changed
  since, as the question showed it. The rows of the other files of a
  cloud folder stay. The deletion compares each file with its row, so
  a file that another device adds or changes between the look and the
  deletion stays, and the question opens again at once. A file that
  the look did not list, as one past the 10 000 entries that a look
  lists at most, has no row: its deletion is refused, and the
  question opens again for it. The question names a place in the cloud
  only. Another device can have moved a file there that this device
  still has at its old place, because the new one is taken here. The row
  of the old place holds the id of the object that goes. In the same
  write that row goes too, and the file at the old place goes up again
  as a new one (`send_again_what_lost_its_object`), unless a rule hides
  it by now. The id decides, so this counts also for a file whose
  content the index vouches for. An edit that waited there for its name
  in the cloud is due at once. When the deletion is refused after that,
  the user has the file two times. One case is left: a file with the
  content of the one that the index knows at the name, which comes there
  between the look and the deletion, or which the look did not list. The
  deletion takes it, and the file at its old place goes to the trash
  here too. A row of a look that read no hash and
  no tag holds the size and the time only. Its deletion compares
  those, and the id where both have one, and reads no content: a
  write between the look and the deletion that keeps the size and the
  cloud time is not seen, and the file is in the trash of the cloud
  for the retention. When the question opens again, the earlier
  answer no longer holds. The write that opens it removes the
  deletions of that answer that wait in the queue. A deletion of that
  answer that is under way checks the question twice: when its look
  at the cloud comes back, so a cloud folder expands no more, and
  right before its request, in the pass that sends it. Each pass reads
  the open questions of this kind once. Only a deletion whose request
  is out ends its one file. A deletion that ends at a check counts no
  try and leaves no failure. An answer that is written and not
  applied yet holds the name as the open question does. A row of a
  look lives only while a deletion of the answer at its path uses it.
  It is known by two things: it has no local time, and it was written
  at the moment when the answer acted. An upload whose file changed on
  its way leaves a row with no local time too, and that row stays. The
  deletion that ends (done, refused, or failed for good) takes the row
  at its path with it, and the last deletion of the answer takes every
  row of the look that is left. So each end costs the same, however
  many files the cloud folder holds. The rows go too when the question
  opens again, when every deletion leaves the queue, and when they
  move to another path (a rename in the cloud, a change of spelling).
  A deletion that a move of its cloud object makes needless leaves the
  queue, and it ends in the same way. A row of a look says what the
  cloud held and not what synced, so it is evidence for one thing
  only: the removal that the answer ordered. A deletion goes by it
  while a deletion that the answer queued waits or is in work at its
  path or above it. One that waited since before the answer, or that a
  walk queued next to the one in work, then removes what the answer
  removes, and asks nothing. The user can put a folder at the name
  before the removal ends. For a file in it such a row counts as no
  row. Its upload keeps both versions and never replaces the cloud
  file, and so does a download over it. A removal or a move in the
  cloud takes nothing from this device. When the user removes the file
  again, and the removal of the answer is done with its path, the
  cloud file stays and comes down. A new file of this device does not
  take the cloud object of such a row as its own under an earlier
  name. `keep-both`
  and `prefer-cloud` remove the rows at and under the name before
  their look. The look starts as a deletion starts: not under a pause,
  not without the cloud root, and not under `Suspended`. Both sides
  stay untouched while it is open, the question is asked once, and an applied answer gets
  `DECISION_APPLY_GRACE_SECONDS` to land before the walk may ask about
  the path again. It closes by itself when a walk finds the name no
  longer a file against a folder (§A file where the other side has a
  folder).
  `one-way-mode` (profile scope, option `enable`): the data-loss
  warning of a `pull-only` or `push-only` profile, which holds the
  profile until it is answered. Its evidence says as `asksAgain` why the
  question gives a reason (`sync-modes.md` §Safety).
  `folder-names` (path scope, the folder, options `rename` and `skip`)
  for the names in one folder that one of the two sides cannot hold,
  one question for all of them. A name is no sync path when it has a `/`
  or a `\` in it (a separator on Windows), when it is `.` or `..`, or
  when it is no valid UTF-8 (possible on Linux; macOS refuses to create
  one). The provider's listing reports such a name of the cloud
  (`enumerate_with_unsyncable`), and the walk finds one here. The disk of
  this device can refuse a name too: it is too long, or it has a letter
  that the system does not know yet
  (`FilesystemCapabilities::refuses_name`). The walk asks the disk about
  each name that only the cloud has, before anything is downloaded. A
  download of such a name, and a removal of it here, end with nothing done:
  no file here can have it. And most disks take two names that differ only in capitals, or in the form
  of an accent, for one name. The second file is here as a conflict copy
  then (§Directory and symlink semantics), and it is in the list with the
  name that it has in the cloud. The record of the copy (`name_aliases`)
  says that it stands for a second file, and its own name never does: when
  a file with an ordinary conflict copy gets other capitals, the copy keeps
  the old ones in its name, and a copy can get other capitals itself. The
  `conflict` question that is open then stays open under its number, and a
  copy that comes later under the new name is one more version in it. It
  takes in a name in other capitals only when it saw that file before: its
  evidence has the size and the time of each, which a rename keeps. It has
  the last name of the file too, because no file has that name while a new
  version is on its way. A file in other capitals can be another one, such
  as a second file whose record is gone, and an answer would remove one of
  the two. So the question closes when another file took the place, and no
  new question pairs a copy with a file in other capitals. Nor does one of
  `1.0.0-alpha.2`, which asked about two different files too, with one
  answer for all of them. Both files stay then.
  `rename` gives that copy its number here,
  and the upload of the new name moves the same object in the cloud. When
  the first file is gone, the copy is in the list with its name of now and
  its real name (`why` is `real-name`). The evidence lists each name with its side, its key at the provider or its
  bytes here, and the new name (`core/shared/src/new_name.rs`): a `-` for
  each sign that cannot be saved, a cut between whole letters for a name
  that is too long, and a number before the ending for a name that the
  folder has on either side. The question shows ten of them, and `vapor
  decisions show` all. `rename` does exactly that list. In the cloud each
  object is renamed by its key, on a worker (`Provider::rename_objects`),
  so it keeps its versions, its shares, and its link. Here it is a rename
  that replaces nothing. A new name that something took since gets the
  next number. What has another name, another place, or is gone since the
  question is not touched. While a download of a copy that gets a new name
  is queued or runs, the answer waits: the newer text comes to the name
  that the copy has now. The wait ends with the download, also with one
  that fails for good, and after 10 minutes in any case
  (`NEWER_TEXT_WAIT_SECONDS`). Then the copy gets the new name with the
  text that is here, and the newer text comes down as one more copy. A copy
  that an ignore rule hides is in no such question and keeps its name, and
  an answer waits while the ignore files are read. A walk of the folder follows: it syncs what has
  a good name, and what is left or came new is asked about again. An
  answer that a hold or a stop ended goes on from the start: what was
  renamed has another name by then. A name that the disk or the backend
  keeps as it is stops no other one, and is asked about again. The mode of
  that moment decides what the answer may do: a profile that became a
  mirror after the click renames nothing that the mirror would remove.
  `skip` ends the asking about the
  names of the list, and about no other one. A `pull-only` profile
  changes nothing on either side, so it offers only `skip`, and so does
  `push-only` for a name in the cloud, because the mirror would remove the
  renamed file. Each mode gives a copy its real name, because the cloud has
  the file under it. A copy gets that name or none, and never a number: of
  several copies whose real names this device takes for one, the question
  offers it to the first, and the others are pairs again after the answer. Nobody is asked two times about one file: an entry that an
  open `cloud-only-files` question of the folder lists is not in this one,
  whichever of the two came first, and a look at the names after the answer
  to that question asks about what is left. Nothing waits for the answer: each file stays on
  its side.
  A walk that compared the folder and finds none of these names withdraws
  the question. A change in a folder with an open question reads the names
  of that folder again, with one listing for each poll, and walks nothing
  under it. When somebody gives an object of Google Drive such a name, the
  feed has no path for it, so the provider reports a name that nothing has
  in its folder (`NAME_OF_NOTHING`): the same listing opens the question at
  once, and ends it when the object goes to the trash. One that moves to
  another folder stays in the question of the old one until the next scan of
  everything, because the feed names the new folder only. A cloud folder on a disk shows such a name with the next scan of
  everything. `1.0.0-alpha.2` asked about each file with
  `unsyncable-name`: such a question goes away when the one of its folder
  is there, and a `skip` of then counts on. `unsyncable-name` (path scope,
  options `rename` and `skip`) for a name that is taken, one question for
  each, because the walk follows that one name. A name here that
  the cloud folder holds under other capitals, and cannot hold twice, is
  the first case: the question names both, and is one question for a
  folder with all that it holds (§Directory and symlink semantics). It
  closes at the walk of the name, with no wait for a whole scan. The second
  case is a file here whose name a cloud folder has that an ignore rule
  hides (`build/` and a file `build`). The upload cannot take the name,
  and no answer may touch a folder that the user hid. The scan queues no
  upload for such a file, and a save of it asks the cloud one time and
  walks nothing. A removal of the file here leaves the folder alone, in
  `push-only` too. A `type-mismatch` question that was open when the rule
  came ends at that scan, and an answer to it moves and removes nothing.
  In both cases `rename` gives the entry here the same name with a
  number. The third case is two objects of one name in Google Drive, with
  `skip` alone. The question
  says on which side the file is. Nothing waits for the answer: the
  file stays on its side only and the
  question is the user's notice. A rename by hand fixes it too (or, for a hidden
  folder, another rule), after which the
  next whole-scope walk finds the name gone and withdraws the
  question (a walk decides that when it has seen the whole scope, not
  after each slice of it). A question under a folder that the walk did
  not compare stays: a folder that it set aside or could not read, a
  folder whose rename to the cloud's spelling waits for work under the
  name, and a folder that is still owed a move. `skip` stops the asking
  for that name. A
  name of that kind in the cloud folder of the filesystem provider is
  left where it is, with one warning in the log. Watcher events for
  such a path are dropped at the callback bridge, since the durable
  queue is UTF-8. `cloud-only-files` (path scope, the local folder,
  options `remove` and `keep`) for a folder removed on this device
  whose cloud folder holds files that no listing shows: a Google Docs
  file, a shortcut, a name that cannot be a sync path. No deletion
  compared them, so they do not go with the folder
  (`provider-onboarding.md`, `DeleteOutcome::KeptFor`). The cloud
  folder stays with them, the folder comes back here empty, and the
  question names the files, ten at most, counts the rest, and says
  that the evidence of the question in `vapor decisions list --json`
  names each one. The deletion writes the question before its intent
  completes, so a stop between the two keeps the question. A file
  that took the name of the folder here, or of a folder above it, stays,
  and no folder is made
  at its path. The question then says that the file stays, and what
  each answer does to it. After `remove`, the folder goes from the
  cloud when it holds nothing more, and the file goes up in its place.
  With the file at the name of a folder above, the removal of that folder
  ends when the cloud kept this one, and `remove` starts it again, with
  nothing needed at the path here.
  The empty folder here goes too, with the files that an OS wrote into
  it. With the trash off it first gets a temporary name, and goes only
  when it still holds nothing else. Else it gets its name back, and
  Vapor looks again after a wait that `vapor status` shows.
  A link or a special file that took one of these names stays too: the
  question says so, `remove` takes only the files out of the cloud, and
  nothing behind a link is touched. After each answer that leaves the
  folder in the cloud (`keep`, a file that the cloud refuses to remove, a
  link here), a walk of what has the name here asks the `type-mismatch`
  question at once. `remove` for one folder asks nothing again about
  another one that the user keeps.
  While the question is
  open, or its answer is not applied yet, no `type-mismatch` question
  opens about a file or a link at that path or at a folder above it, and a
  save of the file walks nothing. After
  `remove`, that holds
  until the deletions that the answer queued have ended. An earlier `remove`
  answer at a path also holds the question while a later deletion
  waits there. One case turns the order around: the cloud folder holds a
  file that this device never compared. The folder then stays whatever the
  answer is, so the `type-mismatch` question takes the place of this one,
  which is withdrawn. After `prefer-local`, the removal comes to the files
  that do not sync, and the user is asked about them again. The files can
  leave the cloud with no answer, which no
  changes feed says. So a scan that finds a file here held by an open
  question removes the folder again: with nothing left in it the folder
  goes, its question is withdrawn, and the file goes up. The file waits
  for that until the next scan, which `vapor reconcile` starts at once.
  With a link here no scan can find that out, and the question about the
  link waits for the answer. A
  scan that finds no folder at the name in the cloud withdraws the question
  too. Such an
  object can be a folder (a name that cannot be a sync path): the
  question and its options call it a folder that goes with all that
  it holds, never a file. Only the folder itself is compared: a change
  deep inside it does not change its time, and it goes with what it
  holds then. The evidence holds the cloud folder and, for
  each object, the key of the provider, the name, the kind (`file` or
  `directory`), the modification time, and the size of a file where
  the backend gives one (a shortcut has none). No provider
  gives the number of items in such a folder without one more call,
  so the question gives none. `remove` moves each
  named object to the trash of the provider while it still has that
  name, that folder, that kind, that size, and that time
  (`Provider::remove_unlisted`, on a worker). With the trash of a
  cloud folder on a disk turned off, the object is removed for good,
  as a compared file is. The question and its options name no trash,
  because the user can turn it off while the question is open: the
  `loss` of the option says it. An object that a listing shows by then is
  left to sync. An object that the backend refuses (Drive denies the
  account; on a disk, a disk is mounted in the object, or the volume
  does not allow the move) stays, the summary of the
  answer names it, and the folder stays. The answer waits while a
  deletion waits: while a root is
  held, in a pause, while the cloud root is not ready or in question,
  and under `Suspended`. A file that changed stays and gets a new
  question. Then the
  folder goes, through a deletion that compares like any other: a
  local folder that holds something of the user stays and syncs, and
  a cloud folder that got a new file keeps it. When every named
  object was gone already, the cloud root is checked before the
  answer is spent. `keep` leaves the
  folder and the files where they are. A second removal of the folder
  while the question is open brings the folder back. When it finds
  no object that the question does not name, the question stays, and its
  text says what has the name of the folder here now. An answer covers only what the user saw, so when it finds one,
  the open question is withdrawn and a new question names every
  object; an answer to the old question fails and says that the
  question changed. The new question keeps the version that the old
  one named of each object, so `remove` never takes a version that
  the user did not see. A removal after an answer asks again. The
  question is one of `two-way`: when the profile changes to
  `pull-only` or `push-only`, an open question and an answer that was
  not applied yet are withdrawn. The worker of an answer stops before
  its next object when its answer is withdrawn, when the cloud root
  is another folder, when the cloud root is missing or in question,
  and at a stop of the daemon. The object in work ends with its
  record, the others are not touched, and a stop waits for that
  within the wait of the compared deletions. An answer that a hold
  stopped stays and waits behind the hold. The answer that a stop
  left is applied again at the next start. A profile that the engine
  suspended after a failure, or that ends, waits for the worker and
  stores its record before a new runtime of it starts, as for its
  compared deletions (§The end of a compared deletion). A `push-only`
  mirror asks nothing (`sync-modes.md`). `conflict` (path scope, the conflicted file) for a
  file with keep-both copies, with one option per version keyed by its
  file name; the versions not kept go to the trash. Nothing waits for
  the answer, the files are the record, the decision is rewritten in place when a
  version arrives or goes, and it closes when no copy is left however
  they went, but not while the local root is away (§Root identity).
  `vapor decisions resolve` applies a conflict answer itself,
  since it is local file operations (`conflict-resolution.md`). Further
  kinds land with the feature that needs them and are listed here.

### What stops a whole profile

Only conditions under which no file can be synced correctly stop a
profile. Everything else is file-scoped and leaves the rest of the sync
running.

| Condition | Effect | Way out |
|---|---|---|
| A sync root is missing (a volume unplugged, a folder deleted or moved), or the first contact of a mirror finds no folder to copy from. Any other root of a first contact is made, and so is a cloud folder path that the user set and that names no folder, except in `pull-only` | profile holds; nothing is created or deleted anywhere; a `root-missing` decision is open | the root comes back (the hold lifts on its own), another folder or another mode for the profile, or `recreate` (not for the cloud root of a `pull-only` profile or the local root of a `push-only` one) |
| The system refuses to make the local folder of a first contact (no write permission above it, a disk that is not connected) | profile holds with no question; the status reason names the folder and the cause, and one log line marks the start of the hold | the folder can be made, or is there: each root check (15 seconds) tries again, and the profile starts with no restart. A `push-only` profile never tries: it waits as in the first row |
| The system does not show the local folder that the profile adopted (no permission on a folder above it, a privacy rule of macOS, an I/O error). It can be there, so it is not missing | profile holds with no question; nothing is created or deleted anywhere; the run state is `error`, and its reason names the folder and the cause. A privacy rule of macOS (Files and Folders) and the permissions of the folder give different error numbers, so the reason tells them apart: `cannot read …: macOS keeps Vapor out; …` and `cannot read …: permission denied; …`. The error of a change says less, because a locked folder gives the number of the privacy rule too: the reason names macOS there only when it also refuses the list of the folder | the folder can be read: each root check (15 seconds) looks again, and the profile syncs with no restart: its watcher starts again, and a whole-scope scan finds what changed in the meantime; a folder that turns out to be gone is the first row |
| A sync root is replaced (a different folder at the same path, an emptied one) | profile holds; nothing is synced into the stranger; a `root-replaced` decision is open | the original root comes back (the hold lifts on its own), or `reattach` (merge, no deletions) |
| Vapor cannot read an ignore file at the top of the local folder, or cannot list the local folder for one (§A folder whose ignore rules are not known) | profile holds with no question; nothing is created, sent, or removed on either side, and the run state is `error` with the name of the file and the cause; an answer to a question waits too | the file can be read, or is gone: a look each minute, the watcher, or `vapor reconcile` finds that, and a scan of the whole tree follows |
| The cloud gives no answer (no network, a network with a sign-in page of its own, a proxy that lets nothing through) | new work and scans wait in the queue and spend no try, and what already runs comes to its end; intents keep accumulating durably. One request with no answer stops new work only until any other request gets one, so a weak network that loses some answers stays about as fast. Until then the cloud folder is checked at once. After two checks in a row with no answer the cloud counts as away, and each try that failed for it is taken back. A rate limit, a server error, a full cloud, and a refused sign-in are answers, and do not count here | any request gets an answer: a check of the cloud folder (one runs each 15 seconds, and one that hangs that long gives way to a new one, except while the folder is not adopted yet, and at most ten hang at one time), a poll of the changes feed, or a part of a transfer. The work goes on at once |
| This device has no room for a download (§Room on this device) | that download waits with no try spent; uploads, deletions, and the downloads that fit go on; the status reason (`downloads wait: …`) and a `device-full` timeline entry say so, and the queue row records the wait, so a daemon that restarts still says it | free room on the volume of the local folder; a read each 15 seconds sees it and the downloads come down, and `vapor reconcile` (the app's Sync Now) tries them at once; a download whose write found no room (a quota) tries again on a wait that doubles up to 15 minutes, or at once on `vapor reconcile` |
| The cloud storage is full (a cloud folder on a disk first takes room from the oldest days of its trash, §Room in a cloud folder on a disk) | uploads wait and are tried again each 15 minutes without spending an attempt; downloads and deletions continue; the status reason and a `cloud-full` timeline entry say so. The queue row of each upload records the wait, so a daemon that restarts still says it, and the state ends when no upload and no transfer that the provider still owes waits for room any more | free space in the cloud, or another cloud folder, or the same one copied to a larger disk under a path of its own: when the profile takes it, each upload that waits for room is due at once, and so is all work that waits for its next try after an error, and none loses its count of tries. When the same folder comes back, the profile says that it is full until the uploads get through; a quota of the user on the volume of a cloud folder is not seen before the write fails, so Vapor takes no room from its trash for it, and a file that you delete counts for the quota until it leaves that trash (`vapor trash empty`); the next try sends the uploads, and `vapor reconcile` (the app's Sync Now) tries them at once, after a restart too; a file that changes while its upload waits, as a smaller version, is tried at once, and so is one that changes while its upload runs |
| No usable configuration (no `vapor.json`, a file that does not parse, no valid profile) | the daemon stays up, syncs nothing, and creates no folder, and the reason says what to do; the run state is `unconfigured` with no profile set or every profile disabled, and `error` with a problem in the file | `vapor init` (or `vapor profiles add` for the profile alone), `vapor profiles enable <id>`, or a fix to the file; the first profile composes live |
| A one-way profile whose warning is not acknowledged | profile holds; a `one-way-mode` decision is open, at a first contact as soon as Vapor looked into the folder that the mirror copies from | `enable` (`vapor decisions`, the app, or a yes to `vapor init`), a confirmation on the terminal by `vapor profiles add`, or a change of `syncMode` |
| A profile that cannot be composed | that profile is suspended and listed with its reason; a provider that is unknown and two folders that overlap are found before the local folder is made, so such a profile leaves no folder behind; the others keep syncing | the configuration is fixed (the daemon reads it again), or a restart |
| A profile whose state database cannot be opened, or whose runtime cannot be built (a disk that is full, a file that another process holds) | that profile is suspended and listed with its reason; the others keep syncing; the runtime tries it again after 1, 5, and 30 minutes, then each 30 minutes | the cause goes away; the next try composes it |
| A profile whose tick panicked, failed five times in a row, or was not saved by the state database (a full drive at the commit) | that profile is suspended and listed with its reason; the others keep syncing; the runtime composes it again after 1, 5, and 30 minutes, then each 30 minutes. A profile that composes and fails again before it ran for the wait it had reached continues from that wait | the cause is fixed; the next retry composes it |
| The provider refuses the sign-in (an expired or revoked token, none stored) | profile holds; nothing is leased and the feed is not polled; an intent that hit the refusal returns to the queue without spending an attempt; status sets `signInRequired` | `vapor auth login --profile <id>` or Sign In in the app, which tells the daemon; its check of the root lifts the hold at once and the queue resumes as it stood (`operations/provider-auth-operations.md`) |
| The configuration becomes invalid while the daemon runs | the daemon keeps the last valid configuration and reports the error | `vapor config` fixes it; live reload picks it up |
| The daemon crash-loops | the lifecycle guard stops restarting it | `vapor service` after the cause is fixed |
| The user pauses (`vapor pause`, for one profile with `--profile`) | every profile stops, or the one that was named; a profile that is composed later starts paused when the pause covers it; a hold that comes and goes meanwhile (a root that went away, a full cloud) does not end the pause; ingest keeps capturing intent durably; `state/pause.json` keeps the pause over an end of the daemon and a start of the device | `vapor resume` (for one profile with `--profile`), after which the state says what still stops work, if anything does |

Never a whole-profile stop: a conflict, a name collision, a type
mismatch, a single failed transfer. Those hold their own path and, when
a person has to choose, open a decision.

### A file that keeps failing

A transfer that fails is tried again with a growing wait, up to 15
minutes between tries. That holds too when a look at a folder on the way
to the file fails, here or in a cloud folder on a disk: such an error says
nothing about the file, and it can pass in a moment. Once Vapor knows that
a folder on this device cannot be listed, the work in it waits as the next
section says, and spends no try. After five failures in a row the file counts as
blocked: `vapor status` takes it out of the queued count and names it
with the reason of the last try (a file that cannot be read, a target
that is locked), so a file that no retry will fix does not show as
work in progress for good. A refusal for a rate limit is no such failure
(§One refusal and many). A try that failed because the
cloud was away is taken back (§What stops a whole profile), so an outage
blocks no file, and the tries from before it stay. One case keeps its try:
a request on a dead connection that ends only after the cloud answers
again, up to two minutes later. A wait for a free place, or for other work
on the same file, does not replace that reason. Work that has not failed
and only waits for other work, as the removal of a folder waits for its
files to leave, counts as blocked once it waits 2 minutes. A blocked file gets
one comparison of its folder, with both listings, which finds what the
intent alone cannot see. Three things make the next try due at once: a
new event for the path (the cause may be gone; an event within ten
seconds of a failed try is taken for the trace of that try and is not
counted), a `vapor reconcile`, and an answer of the user about the
path.

### One row for one path

The queue has one row for a path and a kind of work, so a file that
cannot sync counts one time. An upload and a rename of a path are one
kind of work, because both send the file at the path. The watcher
reports a save that a program made with a rename as the one, and a scan
asks for the same file as the other. A request for a path whose row
waits joins that row.

A request that comes while the row is in work gets a row of its own: the
work can have read the file before the change. When the work ends with
no result, the first row takes the other one in, with the better place
in the queue and the higher approval of the two. It is due with that
request, but for the ten seconds after a failed try and the pause that a
provider asks for, and the next try reads the file as it is then. The tries stay. So a blocked file stays
blocked until a try succeeds, and a file that changes during each of its
tries is blocked too, after some of them.

Rows with different cloud paths stay apart. So do two scans of one
folder: the one in work can have passed a folder before the change that
the other one is for. Two removals of a path stay apart too, because the
time of a removal is evidence: it says what synced after it, and whether
the user asked for it or Vapor queued it again. So a removal that a scan
finds during a try can count two times until one of the two is done.
Version `1.0.0-alpha.2` could leave two rows for one file, and a start
joins them.

### A folder whose ignore rules are not known

An ignore file that is there and cannot be read (no permission, a disk
that gives an error, a link to nothing) says that the user hides
something in its folder, and not what. An upload of a hidden file cannot
be taken back, and in a one-way mode the mirror would remove the hidden
file. A wait can end. So the folder of the ignore file waits, with
everything below it, until the rules are known. A folder on this device
that cannot be listed waits the same way: it can hold an ignore file
that nobody sees. A kind of ignore file that is turned off
(`useGitignore`, `useVaporignore`) is never read and holds nothing.
Vapor looks for no ignore file in `.git`, so no rule there is unknown. A
folder in `.git` that cannot be listed gives its reason in the same way,
and a mirror can still move it to the trash with the folder above it.

While a folder waits:

- Nothing at a path below it is uploaded, downloaded, or removed, on
  either side and in every sync mode, and no scan enters it or asks the
  cloud for it.
- Work that is in the queue for such a path stays there. The planner
  puts it back with the reason and spends no try. The same holds for
  work that was planned before and whose transfer did not start: while
  it waits for a slot, while its file is hashed, and while the cloud is
  asked. A worker that moves a folder to the trash, or removes the files
  of an answer from the cloud, asks before each step and stops. With the
  trash off, the removal of a folder is one step that goes to its end: a
  `pull-only` mirror removes that folder with its hidden files when the
  rules are known too, so this takes nothing that the mode keeps. A
  transfer that runs goes to its end, and so does the work that a
  provider owes for a write of before the wait: it moves or puts back
  objects that were in the cloud already.
- An answer to a question about a path below the folder, at it, or above
  it is carried out when the rules are known. It also waits while the
  rules are read again. The answer to a conflict is another case:
  `vapor decisions resolve` keeps the version that the user names and
  moves the others to the trash on this device at once. What follows
  from it for the cloud waits like any change in the folder.
- A watcher event or a change in the cloud below the folder becomes no
  work of its own. One walk of the folder is in the queue and stands for
  all of them. It is durable, so a restart loses nothing. A removal here
  of a file that the rules hide is no removal from sync, and only the
  walk can tell, when it has the rules.
- The folder is not removed, and neither is a folder above it. Such a
  removal waits as a whole. A path that spells the folder in another way
  is the folder, where the disk says so.
- The name of the folder belongs to the folder above it, whose rules are
  known. A rename of the folder, or of one above it, goes to the other
  side as one move, sends no content, and takes the wait along. When too
  many files changed for the index to prove such a rename here, the
  removal of the old name waits too: the new one is next to it, is new
  to the index, and sends nothing yet. A folder that the user moves to
  another place keeps its name, and the removal of its old place waits
  the same way. The cost: when you remove a folder while a new folder
  with the same name waits somewhere else in the sync folder, the cloud
  keeps the removed one until Vapor can read the ignore file of the new
  one.
  A limit: a folder that gets another place and another name before Vapor
  sees the first change is not seen as the same folder. No file leaves
  this device. The old copies go to the trash of the cloud, and the new
  place sends nothing, so the cloud has these files only in its trash
  until Vapor can read the ignore file.
- An entry that the cloud moves out of the folder is not renamed on this
  device. The file here can hold an edit that a rule hides, and at its
  new place the edit would go to the cloud. The entry comes down as a
  new one, and the removal of the old one waits. For the same reason no
  upload takes its cloud copy from the folder.
- An entry that the cloud moves into the folder is renamed on this
  device, where the provider has an id for it. The rename sends nothing,
  and a removal here with a download later would leave the only copy of
  this device in the trash. A move that the cloud is owed waits when it
  takes an object out of the folder or puts one in: `push-only` does not
  take such an entry back before the rules are known.
- A file that the user moves out on this device syncs at its new place.
  For one that the user moves in, the removal of the old place goes to
  the cloud, and the file goes up when the rules are known.
- The other folders of the profile sync.

`vapor status` and `vapor blocked` give the folder as an item with the
action `reconcile` and a reason that names the ignore file, and each
file that has work in the queue as one more. They count as blocked from
the first moment, with no try and no time of a next one. When the folder
has a second ignore file that cannot be read, a repair of the first one
puts the name of the second one in each reason. When the folder is the
local root itself, the whole profile holds (§What stops a whole
profile): its state is `error` with the reason, no item counts as
blocked, and a scan of the whole tree follows when the hold ends. The
daemon log has one WARNING when a folder starts to wait and one INFO
line when it ends.

The wait is asked for in two places. Each way in asks early: it gives the
status its reason, and spends no work. The last step before a change asks
again, right next to the change, because an early question can be old and
a new way in can miss it. It is one function,
`SharedEventPathFilter::may_start`, and it says no in three cases: the
rules of the folder are not known, the ignore files are being read again,
or a rule hides the path since the work was planned. In the cloud the last step is one function:
the worker that starts an upload, a download, a move, or a removal
(`run_job`). On this device it is the check that also asks whether the
local root is still the adopted one: before a removal, a conflict name, a
move by content, and a rename as the cloud did, and in the worker that
moves something to the trash. A last step that is refused changes
nothing, and its work goes back to the queue, with no try spent. Work
that waits for a slot and only for the read keeps its place and its plan.
So does an upload that waits at a checkpoint, for the throttle or for its
share of the link. When a rule hides its file by then, or its folder
waits, the upload is given up: nothing of it is a file in the cloud yet. A
folder that the cloud renamed waits for the read too, because file by file
a mirror would take its hidden files to the trash. Work that goes back is due 1 second later at
the earliest, never at once: work that the planner does not hold would
otherwise be sent and refused at each tick. A new function that changes
something in the local root needs both checks, and a place in the test
`each_last_step_on_this_device_asks_for_the_rules`.

The wait ends with a reload that can read the file, or finds none. The
watcher reports a repair in most cases, and the report asks for the
reload. Some repairs give no event, so a worker tries what could not be
read again each `IGNORE_RULES_RETRY_SECONDS` (60), and at once on
`vapor reconcile`. It asks for the reload only when there is something
to read, because a reload reads the whole tree and holds the work of the
profile meanwhile. Then the walk and the queued work are due at once,
and the planner judges each path by the rules. The daemon asks for the
reload too when it renames the folder, or one above it, as the cloud
did. While the ignore files are read, no change of the feed is applied: a
move in the cloud is made here at once, and the rules in force can be
those of before. So an edit of an ignore file delays the changes of the
cloud until the read is over, as it delays uploads and downloads, and a
read that fails delays them for `IGNORE_RULES_RETRY_SECONDS` more. A read
that such a rename crossed is made again, because it can find the folder
at neither name. Vapor also asks for a read when it lands a download on an
ignore file, and when it puts a folder back from the trash: the file was
away for a moment, and a read in that moment missed it. A limit: a program
that writes ignore files faster than the tree can be read keeps the feed
and all planned work waiting until it stops.

### A cloud folder that cannot be listed

A listing of a cloud folder that fails is never read as an empty
folder. The walk sets the folder aside and goes on with the others, as
it does with a folder of this device that it cannot read (above). A folder that
is set aside is in no comparison, on either side and in every sync
mode: nothing under it is transferred or deleted, its index rows stay,
and the open questions about names under it stay open.

The retry class of the failure decides what the walk does:

| Failure of the listing | What the walk does |
|---|---|
| No such folder | reads the folder as empty: the cloud removed it |
| A fault of the folder: Google Drive refuses the folder, the folder changed while it was listed | sets the folder aside and goes on |
| A network fault, a folder of a cloud folder on a disk that cannot be read | sets the folder aside and goes on; a second one in a row, with no listing that worked between them, stops the walk |
| A rate limit, a store of secrets that is locked | stops the walk at once |
| A refused sign-in, a cloud root that is away | holds the profile (§What stops a whole profile) |
| The folder that the walk is about | ends the walk with the failure |

A walk that stops keeps its place. Its scan waits for the retry delay of
the class and goes on from the folder where it stopped. One refusal for a
rate limit costs it two seconds: the listing is asked for again, and
nothing else slows down. When the provider names a time, or refuses
again and again, the wait is longer and the rest of the queue slows
down too (§One refusal and many). The listings that were on their way
are asked for again then, since their answers would be old. What the
walk found before the stop (a question, a folder set aside) is acted on
at the stop. The count of failures in a row starts again at zero. A stop
after the walk compared a folder also starts the count of tries of the
scan again: a scan that moves on between its stops never counts as
blocked, and only stops in a row with no progress add up, those for a rate
limit not at all.

The place holds only while no other walk runs, because the profile has
one walk at a time. So every other scan of the profile waits until the
scan that stopped goes on and ends, and the daemon log says so one time
("Scans wait for a scan that stopped to go on from its place"). `vapor
status` shows the scan as `waiting`, with the failure as the reason and
the time until it goes on.
A walk that ends its slice with folders left to list holds its place
the same way: another scan waits until it ends, so two long walks do
not take turns and start again from their roots.

A scan that waits takes no turn. Its row stays in the queue as it is: it
is not leased, it is not put back each second, and it counts no try. The
scan of the walk in memory is the only one that is looked at, so it goes
on when it is due, however many wait behind it. Scans have a turn of
their own in each tick and take no place in the batch of the other work
(`start_a_scan` in `core/daemon/src/runtime.rs`), so transfers and the
rest of the work go on in every state but `Suspended`. A scan needs a
planner place and a read token. Where one of each is open, the scans of a
profile and its other work take them in turns: a scan that is due takes
them when they come free, and the tick in which a scan gave them back
belongs to the other work. So a hash takes a read token only after the
scans had their chance in the tick.

When new ignore rules hide a folder, its waiting scan ends in the step
that queues the scan of everything, which has the rest to compare. A walk
under way lists no folder that a rule hides since the walk found it.

The place is dropped
when the walk can no longer be trusted: a root that came back or was
attached again, and an answer about a root, start a scan that reads the
tree from its root. `vapor reconcile` takes the place of a scan of one
folder that stopped. A scan of the whole tree that stopped goes on from
its place at once, and one more scan of the whole tree follows it, as
for any request that comes while such a scan walks.

Each folder that is set aside gets one scan of its own, one row in the
durable queue for each folder, so a restart keeps its wait and its
count of tries. The wait follows the retry class of the failure and
grows with each one, as for a transfer: 2 seconds doubled up to 15
minutes for a transient failure (a network fault, a folder that cannot
be read, a folder that changed while it was listed), the wait of §One
refusal and many after a rate limit, and 15 minutes each
time after a permanent failure (`RECONCILE_UNREADABLE_RETRY_SECONDS`).
After five failures of its own scan, six with the listing of the walk,
the folder counts as blocked, as a file does: `vapor status` names it
in `blockedFiles`, with the action `reconcile` and the reason of the
last try. A wait behind another scan does not replace that reason. A
folder with a permanent failure therefore shows 75 minutes
after the walk set it aside. `vapor reconcile` (the app's Sync Now)
lists every such folder again at once, and any scan of the whole tree
that lists such a folder ends its wait. A scan that does not reach the
folder (the walk does not go into a folder above it) leaves the wait as
it is. The daemon log has one line
when a folder is set aside ("Cannot list a cloud folder"): a WARNING for
a permanent failure, which the user may have to act on, and INFO for a
failure that passes on its own. It has one INFO line when the folder
can be listed again ("A cloud folder that was set aside can be listed
again").

### One refusal and many

A provider that counts requests refuses some of them when many go out at
one time, and says nothing more. Google Drive did so for 327 of about
211,000 requests of a large first sync. The retry rule
(`core/daemon/src/retry.rs`) tells such a refusal from a provider that
wants a pause:

| Refusal | The work waits | The rest of the profile |
|---|---|---|
| With no time named, now and then, or while lanes of small work that are in use are wider than the slots | about 2 seconds | goes on; the lanes get narrower by half, and grow back slowly |
| With no time named, again and again | 15 seconds, doubled with each try up to 15 minutes | a slowdown: one transfer in each direction and one planner request at a time, and no lanes, until that wait ends |
| With a time (`Retry-After`) | at least that time, up to 1 hour | the same slowdown |

A refusal comes again and again when one of these holds:

- It is the tenth one of the profile in 10 seconds, or the profile had
  refusals in three different seconds of them. The refusals of one second
  count as one moment, because the requests that were under way together
  are refused together. A refusal that made lanes in use narrower is not
  counted here: the lanes answered it. It counts for a listing of a scan,
  which goes in no lane, and when no lane is in use: only large files go,
  or `resourceLimits.concurrentTransfers` closed the lanes.
- It is the third refusal in a row of its work.
- A slowdown is in force.

So the lanes give way first, and the slowdown is for a provider that still
refuses when they are down at the slots, for one that names a time, and
for one with no paced lanes.

The profile counts, and not only each piece of work. A file that was
refused goes behind the files that wait, so with a long queue no file is
refused twice, also when the provider refuses all of them. Each profile
counts for itself, also when two of them have the same account.

A refusal says nothing of the file. It costs no try, however often it
comes, and never makes a file count as blocked (§A file that keeps
failing). The stored reason of the row says how many came in a row ("the
cloud asked for fewer requests 3 times"), so a restart knows them, and
each other reason ends that count. A large upload that is refused at its begin follows the same
rules. An upload that is under way goes on in a slowdown, which only
starts fewer new ones.

Google Drive counts uploads and not listings, by a measurement of
2026-12-30 with files of 20 KB at most. The account got about 108 uploads
each 10 seconds and saved up some more, 10 a second went on for two
minutes with no refusal, and 40 listings a second did too. Above that, it
refused what was too much for 1 to 4 seconds of each 10 and took the rest.
A pause of 15 seconds after such a moment gives away what the account got
meanwhile. Three first syncs of 6,060 files in all, nearly all of them small,
took 794 seconds with that pause, and the same three took 698 seconds with
lanes that give way. 395 and 257 requests were refused (2026-12-30). The
pause can still come. An upload that begins while Google refuses is refused
too, so one such phase can halve the lanes down to the slots, and a phase
that goes on there starts the pause. It came one time in these runs, and 14
times with the rule before. Each new folder counts as an upload too. By a
model, a provider that takes one upload a second gets as many requests as
with the pause.

### A file where the other side has a folder

A name that is a file on one side and a folder on the other is settled
by the walk of its folder, which has both listings. The index says who
made the swap. When one side made it and the other side still holds
what was last synced, the swap applies like any deletion and any new
file, with no question: a folder here over a synced file removes the
cloud file and uploads the folder; a file here over a synced folder
removes the cloud folder, file by file under the usual guard, and then
uploads the file; a file in the cloud over a synced folder sends the
local files of the folder to the trash, when each one is exactly what
was synced, and downloads the file (a synced folder with nothing in it
just goes); a folder in the cloud over a synced
file sends the local file to the trash and downloads the folder. When
both sides changed, or the name never synced, the walk opens the
`type-mismatch` decision. For a folder here over a cloud file that
synced and changed in the cloud since, the question says so. An intent
that meets such a name (an upload
onto a cloud folder, a download onto a local folder with content) does
not retry: it asks for that walk at once, so the swap is carried out,
or the question is open, seconds after the change. When the walk
already queued the removal of what holds the name, the intent waits
for that removal instead: a walk asked for again would queue the same
work again, with no pause while the removal runs. While the question
is open, such an intent asks for no walk: a save of the file, here or
in the cloud, waits for the answer. Nothing goes up under a folder
here whose name has an open question either, and a removal that the
cloud asked for takes nothing out of it, because the answer can keep
the folder. Both hold until the answer has acted. The answer walks the
folder again, and that walk decides about each file. A removal that ends
so asks the cloud nothing, and asks for a look at the name: a question
that came with a shared name ends there when only one of the two has it,
and the removal comes again. While a question stays, no walk queues a
removal below its name, nor the download of a file over a folder there,
so that they and the look do not call each other again and again. When
somebody removes a folder above the name in the cloud, the file there
goes too, so nothing is left to decide, and the folder here goes as for
each removal.

A file here over a synced folder replaces the cloud folder with no
question only while the index vouches for each file in the cloud
folder. Vapor never deletes a cloud object that it did not compare,
and a file against a folder asks, so any other file in the folder
opens the `type-mismatch` decision. Its question names one such file,
and says whether it never synced here or changed in the cloud since
the last sync. The index does not vouch for a file with no row, a file
whose row has the mark of an ignored name, or a file that fails the
quick check of its row and the hash that its listing carries. A folder
counts by the files that it holds, as in a removal: an empty folder
that another device put in the cloud folder leaves with it, and no
file leaves that way. A file that no listing shows (a Google Docs
file, a shortcut, a name that cannot be a sync path) is outside this
check. The removal keeps the cloud folder for it and asks the
`cloud-only-files` question (§Decisions). Until that answer and the
deletion that it queues have ended, no `type-mismatch` question opens
for the name. The removal of the cloud folder reads its
listing each time no other work waits under the folder, so a file that
another device adds while the removal runs stops it too. What the
removal took out before that was as synced and gone here: that
deletion stands whatever the user answers. The removal of each entry
still compares the object before it removes it. An entry that it keeps
loses its row, and the question opens at once with that entry as the
reason. A download into the cloud folder while the file is here
brings nothing down. When neither the file nor the entry ever synced,
it reads the entry with one stat and asks the same question with that
entry, as the stat read it, as the reason. While the question shows a
file of the folder, or its answer waits to act, such a download asks
the cloud nothing. Else it asks for the walk, so a folder that the cloud put over a synced file still
comes down with no question. While the question is open, the walk
decides nothing for the name and does not look into the folder. A
question that the walk opened with no reason, because the index had no
row left under the folder, gets one from the first such download or
removal: a new question, in the write that withdraws the first one.
An answer to the first one then changes nothing and names the new
one. A mirror asks nothing: `push-only` removes the cloud folder
with what it holds and uploads the file, and `pull-only` sends the file
to the trash, then walks the cloud folder and brings it down.

When a `two-way` profile becomes a mirror, its open `type-mismatch`
questions and the answers that were not applied yet are withdrawn: the
source of truth of the mirror decides.

A `type-mismatch` question closes with no answer at the next walk of
its folder that finds the name no longer a file against a folder: one
side is gone, or both sides are of one kind. It closes too when a file
and a folder in the cloud shared the name, and only one of the two has
it now (§Two objects of one name in the cloud). While a link here has the
name of a cloud entry, a question stays open: one that was asked about
a file or a folder gives way to the question about the link, in one
write, and the other way around. A change that can end
the question asks for that walk at once. On this device, that is an
event at the name, or at a folder above it, when the entry there is
gone or of the other kind: one look at the path. In the cloud, it is a
removal of the name or of a folder above it, a file at the name where
the cloud had the folder, or an entry under the name where the cloud
had the file. The walk lists the folder that holds the name, compares
that name only, and then walks the name. The open questions are read
once for a tick with events, and once for a page of the feed with such
a change. A save on either side walks nothing. A removal from the
cloud of an entry under a name that is a file here finds nothing to
remove on this device, and ends. The walk of a folder
higher up closes the question when the name above it is not a folder
on both sides. What the user did there then syncs as it would with no
question. A name that the walk leaves out (an ignored name, a disk, a
name that the provider leaves out of its listing, a name outside the
pass) keeps its question, and so does a question asked after the walk
read the cloud listing of the folder.

## Root identity

The folders a profile syncs are the folders it adopted, not whatever
sits at the configured paths. Without that check an unplugged volume
reads as "every file was deleted", an empty folder at a mount point
gets mirrored into the cloud, and a re-created cloud folder swallows a
re-upload of everything. The mechanism (`core/daemon/src/root_identity.rs`,
`core/providers/src/root_marker.rs`):

- **Identity.** The local root carries a hidden `.vapor-root` marker
  (an internal name: never synced, hidden from listings and feeds,
  dropped by ingest). The cloud root carries whatever the provider
  offers through `Provider::root_identity`: the same marker on a
  filesystem-backed root, the folder id on Google Drive. A backend
  without one records an empty identity and is only checked for
  presence. A marker with an empty id is no marker: adoption replaces
  it. A cloud root that a profile recorded with an empty identity, on
  a backend that gives one, gets an identity at its next check, and
  the profile records it as another folder: its sync index starts
  empty, and nothing is deleted on either side.
- **Adoption.** On a profile's first contact with a root (nothing
  recorded in `state_entries` under `root_identity.local` /
  `root_identity.cloud`), the root is created when missing, unless a
  mirror copies from it (below, "No empty source of truth"), the marker
  is read or written (`Provider::adopt_root` on the cloud side), and
  the identity is recorded. Vapor creates a sync root on its own only
  on a first contact: this one, and a cloud folder path that the user
  set later (below). It happens only for a profile whose two roots the
  user set: neither root has a default. A local root that the system
  refuses to make is no question: the profile holds, its status names
  the folder and the cause, and each root check tries again. A
  `recreate` or `reattach` answer that cannot be carried out, on this
  device or in the cloud, goes the same way: the status names the
  root and the cause in place of the question, the answer stays and is
  tried again, and no second question opens. For a root that went away
  while the profile ran, the tries come after 5 seconds, then each 15
  seconds for the local root and each minute for the cloud root, and a
  profile that the user paused stays `paused` in the status meanwhile. A profile that started without its
  local folder tries at each root check. A local root that is a
  symlink is followed to the folder it names. Two
  adopters that find no marker at the same moment (two profiles of one daemon on one
  cloud folder, two devices on a shared one) end with one identity:
  the marker is published with a hard link, which fails when the name
  is taken, so the first marker stays and the other adopter reads it.
  On a volume with no hard links, and when a file that is no marker
  has the name, the marker is renamed into place, and of two adopters
  that reach that step at the same moment the last one wins. The
  marker is flushed to disk before it gets its name.
- **A local root that takes no marker.** A full disk, a quota that is
  used up, or a read-only volume can refuse the marker. The profile
  then knows the folder by its number on the volume and its creation
  time (`root_identity.local_folder`), and syncs on. The daemon logs one
  WARNING when this starts. Each root check tries the marker again,
  into that folder only, and logs a try that fails at DEBUG. When the
  marker lands, the profile records its identity, keeps its sync index,
  and logs one INFO line. Until then another folder at the path is
  another root: the check asks the `root-replaced` question, and the
  guards of the tick and of a worker hold the work, as for a root with
  a marker. An answer whose marker does not fit records the folder the
  same way. FAT and exFAT keep no creation time for their top folder,
  the top folder of a card. That folder is known by the mark of its
  volume instead (`fs_ops::volume_mark`): the UUID that the volume got
  when it was formatted, which stays with the card at any path and
  differs from card to card. A mark that macOS makes up for one mount
  counts as none (`platform-abstractions.md`). macOS reads it with
  `getattrlist`; Linux
  takes the name of the link in `/dev/disk/by-uuid` that leads to the
  device of the volume. The record holds a digest of the mark and never
  the mark: the evidence of a question shows the record, and a mark can
  name a card of the user. A full card does not wait for room at the
  first contact, because its mark tells it from another card.
- **The questions about paths.** What is at a path says something about
  the profile only in the folder that the profile adopted. While the
  local root is missing, replaced, unknown, not readable, or not looked at
  yet after a start, the open questions stay as they are, and the list shows them.
  An answer waits for the root, and an answer to a `conflict`, which the
  command applies itself, is refused with the reason. A root can also be
  swapped between two checks. So the daemon looks at the root again
  after it read the versions of a conflict, after each slice of a walk,
  before a walk gives a cloud file a conflict name because a file here
  holds its name in other capitals, before the plan of an intent goes on with an answer of the cloud, and
  before an intent asks what a name is. When the folder is not the
  adopted one, the read counts for nothing: the question stays, the walk
  starts again later, and the intent waits. A slice that ends while the
  marker file is one that no worker read yet stays with its walk until a
  worker read it. When it is the marker of the profile, and the folder is
  the one that the slice ended in, a program only wrote the marker again,
  one time or more. The slice counts then, and the walk goes on from its
  place. On a volume that gives a folder no creation time and no mark,
  the state of the marker file tells the folder, and a second write of it
  starts the walk again.
  When the root is back, one look at the conflicts and the scan of the
  return bring the questions into line with the disk.
  An answer of the cloud is of the adopted cloud folder, or it is no
  answer: see "The cloud folder on a disk" below. One gap is left here. A
  local folder that leaves and is back within one slice of a walk, half a
  second, can close a question about a file against a folder or about a
  name. No file moves. When a check saw the swap, the scan of the return
  asks again, under a new number, and else the next scan of everything
  does, at the latest a day later.
- **A local root that nothing tells from another folder.** Some folders
  take no marker, and have no creation time and no volume mark: the top
  folder of a read-only or full FAT disk with no serial number, and
  each folder of a disc or a disc image (macOS gives those no creation
  time and no mark). On Linux it is a folder whose file system keeps no
  creation time (`statx` gives none), when it is not the top folder of
  a volume with a mark. On Windows no volume has a mark yet. Another
  disk at the path of such a folder would read as the same root, and
  the files of the first one as deletions. So the profile holds until
  the folder takes its marker one time (owner, 2026-12-23):
  - **The state** is an empty identity with no record of the folder. It
    is written at the first look that finds nothing to compare, so a
    restart keeps the hold. No work is leased, polled, or scanned, and
    neither the guard of the tick nor the one of a worker takes any
    folder for the root.
  - **The status** is an error that names the folder, the cause, and
    what to do. `vapor status --json` sets `localRootUnknown` on the
    profile, and `localRootFull` too when the cause is a full disk. No
    question opens, because no answer could end the hold. A disc can
    never take a marker, and the reason then says to choose another
    folder.
  - **Each root check** has a worker try the marker again. It writes
    only into a folder that nothing tells apart either. A folder with a
    creation time or a mark is another folder and gets the
    `root-replaced` question: the empty folder under the mount point of
    an ejected card is one, and a mirror over it would empty the cloud
    folder. With no folder at the path, the profile asks
    `root-missing`, and makes none.
  - **The end.** When the marker lands, the profile takes the folder as
    an answer takes one: the sync index and the queued deletions go,
    the next scan merges with no deletion, and a one-way mode asks for
    its confirmation again. Nothing proves that this is the folder that
    the profile or the user knew. From then on the marker tells the
    folder, also when its disk is read-only again.
  - **An answer** that meets such a folder (`reattach`, `recreate`)
    waits until the marker lands. The empty folder that a waiting
    `recreate` answer made is the answer's: a check only reads it, and
    the answer gives it its marker.
  - **Another path.** The profile adopted nothing at the path before,
    so another folder that the user gives it is a first contact, with
    no question. What the state database holds about the path before
    goes when the profile is composed, with a confirmation of a one-way
    mode for that path and an answer that was not applied yet. Only a
    path that leads to another folder is another path. One that leads
    to no folder can have its disk away behind a link, so the hold
    stands and the profile asks `root-missing`. The same folder under
    another name (other capitals, a link above it) keeps the hold too.
  - **A confirmation for another path.** A hold that starts, or goes on
    after a start, ends what the user confirmed or answered for a mirror
    of any other path. The held folder can have had another name, and
    the profile can have left another path before a look at it. Such a
    path can come back with another disk at it.

  A root that an older build adopted with no marker and no record of
  its folder has the same state. When its folder has a creation time or
  a mark, the profile asks `root-replaced` once.
- **Where the adopted root is.** Next to each identity the profile
  records the place of the root (`root_identity.local_path`,
  `root_identity.cloud_path`): the local root with its links resolved,
  and the provider with the cloud folder path. The place tells a
  folder that the user set from the adopted root gone missing. Both
  look the same to a check: no folder at the configured path. A
  profile that a build with no such record adopted reads as "still at
  the same place", and the first check that finds the adopted identity
  writes the record.
- **A cloud folder path that the user set.** When the configuration
  names another cloud place than the adopted one (another path, or
  another provider) and no folder is there, that is a first contact:
  the profile makes the folder, adopts it, and fills it from the
  device, with no question about the folder. It holds for `vapor
  profiles set --cloud`
  and for an edit of `vapor.json` alike, so an editor that saves a path
  half-typed leaves a folder for each save. The worker that checks the
  root makes the folder, in two steps. The first check finds the place
  free and makes nothing, and the tick records that the profile makes
  a folder there (`root_identity.cloud_pending`). The next check makes
  and adopts it. A daemon that stops between the folder and the record
  of its adoption finds a folder with an identity that it does not
  hold, and the record says that the folder is its own, so it adopts
  it and does not ask. The record counts for a short time only
  (`CLOUD_ROOT_CREATION_RECORD_SECONDS`): one request of the attempt
  that makes the folder, which can end at its timeout with the folder
  made, and the wait before the attempt after it. A folder that is at
  the place later than that is one that somebody else made, and it
  asks. A folder that is at the new place already is
  one that the profile did not adopt, and it asks as a replaced root
  does. A `pull-only` profile makes no folder this way. The new folder
  would be an empty source of truth, and after the confirmation of the
  mode the mirror would move every file of the device to the trash. It
  waits and asks, as for a root that is missing. In `push-only` the
  folder is made, and the confirmation of the mode asks again, because
  another pair of folders is another mirror.
  A path that names the adopted folder another way is no other place.
  Only the provider knows what a path means
  (`Provider::same_cloud_place`), so the worker that checks the root
  asks it whenever the path differs as text from the recorded one.
  The filesystem provider resolves the deepest folder on the way that
  exists, links included, and compares the names below it by the case
  rule of its volume: `/Volumes/Disk/cloud` and `/volumes/disk/CLOUD`
  on a volume that folds case, or a path through a link to the folder
  above, are the adopted folder, also while it is missing. A missing
  root under another spelling is waited for and asked about, and is
  never made again. Google Drive gives every path a slash in front
  before the comparison, so its paths have one spelling.
- **Checks.** At every start and every 15 seconds afterwards
  (`ROOT_CHECK_INTERVAL_SECONDS`), each root through a worker: the
  tick thread reads no marker and makes no folder, except the local
  one of a first contact when the profile starts. The check of the
  local root resolves the configured path first, also at the first
  look: a link that got another target since the start leads the
  profile to that folder. A provider whose
  changes feed reports each change that can move the cloud root
  (`changes_feed_reports_the_root`, Google Drive) has its root checked
  by the feed instead. A page with such a change starts a check in
  the tick of the poll, in place of a check on its way that read the
  root before the change, and the check holds the profile as any
  other. No new work is leased until a check that started after that
  page found the root, so no transfer from the page goes to a folder
  that moved. Between two such pages the cloud root is checked every 10
  minutes (`CLOUD_ROOT_CHECK_FALLBACK_SECONDS`), for a report that
  never came. That holds while the feed vouches for the root: it
  polls in the throttle state (`Throttled` too, each 60 seconds), its
  last page landed less than two of its cadences ago, no poll failed
  since, no page is left to read, and its cursor is older than the
  last check that found the root. Else the cloud root is checked
  every 15 seconds, as under `Suspended`, where the feed is not
  polled, and under a hold for the sign-in, which stops the feed. After a cursor that expired, the first check that runs
  after the new cursor comes before the feed vouches again: a change
  between the last check and that cursor is in neither. A check of a
  Google Drive root is a request for each folder of its path, so an
  idle profile sends none between two polls. For the local root
  the worker reads the marker, and at a first contact makes the
  folder and writes the marker; the tick that harvests it applies what
  it found. A missing root holds the profile and opens a
  `root-missing` decision; a present root without the recorded
  identity holds the profile and opens a `root-replaced` decision,
  unless the provider merges the adopted root into it (below, "Two
  cloud roots of one path").
  A system makes the folder of a mount point before the disk is there. So
  a folder with no marker at the path of a missing root gets a second
  look 10 seconds later, and for the cloud folder with the next check after
  that. Until then the profile stays held for the
  missing root, the status says that Vapor looks again, and nobody is
  asked which folder to sync. An answer to the question about the missing
  root never waits for that look.
  Each root has its own hold, so a root that comes back lifts its own
  hold only. While held, nothing is leased, the status reason names
  the decision, and ingest keeps capturing intent durably. A profile
  of the daemon leases nothing before the first look at its local
  root (the status reads "checking the local folder"), unless the
  marker is the one that a worker read before (below). A look that cannot
  say which folder is there does not end that wait for a profile that
  adopted no folder yet: the guards have nothing to compare. A marker that cannot be
  read (a folder the OS has not let Vapor into) counts as a root that
  cannot be reached, not as a replaced one: the profile waits, nobody is
  asked, and the status names the cause until a look reads the marker. A root that is held for
  either question is checked again at the same pace. An event that the
  watcher gives for the local root itself, of any kind, starts a check
  of the root at once and is never a transfer: a root that went away
  can be reported as made or changed.
- **The question names the folder that is there.** A third folder can
  take the place of the one that a `root-replaced` question is about.
  The evidence of the question names the folder: `found_identity` is
  the id of its marker, or the folder id of Google Drive, and
  `found_folder` is the number of a local folder on its volume and the
  time when it was made, from the metadata that the worker of the check
  reads. The number alone tells nothing: the top folder of each volume
  has the same one. The number of the volume is no part of it, because
  a disk can get another one each time that it is connected. A folder
  with a marker is known by its marker. A folder that had none stays the
  same folder with a marker in it: an answer that a stop cut short, or
  another profile on that folder, gave it one. When a check finds
  another folder than the one that the question names, it writes the
  question again under its number. Its mark changes with it
  (§Decisions), so `vapor decisions resolve --mark` refuses an answer
  to what the user read before.

  A folder that the system does not show, or whose marker cannot be
  read, says nothing about which folder it is. The question stays as it
  is, and an answer waits until a check reads the folder again.

  Two kinds of folder with no marker cannot be told from another one,
  and the question stays as it is. One is a cloud folder on a disk: the
  provider gives no identity for it. The other is a local root with no
  creation time on a volume with no mark; there, an answer that a stop
  cut short after the marker asks a second time. Google Drive gives each folder its id.

  A tool that gives a folder an older modification time can move its
  creation time too (on a Mac, the end of `cp -Rp`). Such a folder reads
  as another one, and the question is written again once.
- **Two cloud roots of one path.** On Google Drive two devices that
  make one new cloud root at the same moment make two folders of that
  path (§The check after a Google Drive create, "The cloud root"). A
  device that adopted the later folder finds another folder at the
  path at its next check. That is the one exception to the
  `root-replaced` question (owner, 2026-12-06): the probe first asks
  the provider whether the adopted root merges into the folder at the
  path (`Provider::root_merge`). The state in Drive is the record, so
  the answer holds after a restart too.
  - `UnderWay`: the profile holds with no question. Nothing is
    leased, a removal of files that do not sync stops, and an open
    question about the cloud root is withdrawn. The status shows the
    profile as starting, with the reason "merging two cloud folders
    named ... into one; sync waits until the merge ends". The daemon
    logs one INFO line when the hold starts and one when it ends. No
    try is counted.
  - `Done`: what the adopted root held is in the folder at the path,
    or in the trash with the adopted root. The probe adopts the folder
    at the path, as an answer that adopts a folder does: the sync
    index goes, the outage is forgotten, and a whole-scope reconcile
    runs with the merge flag.
  - `None`: the merge cannot go on, or it is not one. The profile asks
    `root-replaced`, as for any other folder at the path, and the
    INFO line that ends the hold says so.

  The provider moves files out of the adopted root, and puts it or a
  folder that holds it in the trash, only when the probe says that it
  may: the profile holds for the merge, the user did not pause sync,
  the throttle state is not `Suspended`, and no work of the profile
  runs (no transfer, scan, or removal, and no poll of the changes
  feed). A pause that outlasts the time of the record ends the merge,
  and the profile asks. Work that still runs 120
  seconds after the hold began (`ROOT_MERGE_DRAIN_SECONDS`) is
  stopped, and its rows go back to the queue at once. A worker that is
  at a request ends that request first, and the provider has no leave
  before it did: a deletion and a poll can take an object back out of
  the trash, and an object that comes back into a folder in the trash
  would stay there. So no work of the profile is in flight across the
  switch. A request that a stopped transfer sent and that got no
  answer can still land in the adopted root: the provider reads the
  folder again after its moves, and moves what came in.

  The end of a profile (a stop of the daemon, a change of its
  configuration, a suspension) waits for a probe that merges, as it
  waits for the compared deletions, and stores its record. A stop that
  cannot wait longer leaves the merge to the next start. A root whose
  path the user changed since the adoption has no twin at the new
  path: the provider is not asked, and the profile asks about the
  folder there.

  The merge itself ends within 20 minutes of the walk that made the
  folders (`ROOT_RECORD_LIFE`), and only a cloud that does not answer
  makes it longer. After that the provider answers from what Drive
  holds: `Done` when the adopted root carries the mark of a later twin
  of the folder at the path and it, or a folder above it, is in the
  trash, and `None` in every other case. A folder that a person took
  back out of the trash is no end of a merge, and the profile asks
  about it.

  A one-way profile keeps its confirmation across the switch. It names
  the two paths, and the folder at the cloud path is the one that the
  profile would have adopted if Drive had shown it at the first
  contact. In `push-only` the mirror then makes the folder made first
  an exact copy of the device: what only that folder holds goes to the
  trash of Drive, and a file that differs is overwritten. A
  `pull-only` profile makes no cloud root and sends nothing. It can
  have adopted the later folder while Drive did not show the first one
  yet, and the mirror then makes the device folder a copy of the folder
  made first.
  The default of `root_merge` answers `None`: on a backend whose
  folder holds one object under a name, another folder at the path is
  never a twin.
- **The provider takes the root it was checked to be.** A provider
  works in the cloud folder that it took last. Two calls take a root:
  `Provider::ensure_cloud_root` makes a folder that is missing, and is
  for a first contact, a place that the user set, and the answer
  `recreate`. `Provider::take_cloud_root` takes the folder that is
  there and never makes one, and is for a root that the profile
  adopted. A check reads the identity at the path and calls nothing
  else while the provider holds the adopted root. It has the provider
  take the root only when the provider does not hold it: at the start
  of a profile (a new provider), after a hold (a missing or replaced
  root, a refused sign-in, a transfer that found the root gone), and
  for each folder that it adopts. The take gets the adopted identity,
  and the provider takes the folder only when it carries that
  identity. It answers with the identity of the folder at the path,
  from the same read, and the check compares that one: a second read
  of the path could find another folder. A root that went away
  between the read and the take is missing for the take too, and the
  profile holds with a `root-missing` question. Another folder that
  took its place in that moment has another identity: the provider
  keeps the root that it works in, so a transfer in flight, or one
  that starts before the profile holds, writes nothing in that folder,
  and the profile asks `root-replaced`. A folder that the user answers
  for is taken with the identity of its adoption. When another folder
  stands at the same path on a disk, a path names it too: a transfer
  that runs before the check can write its file there, and a deletion
  removes only a file that is what the engine compared, into the
  trash. Work from a handle of the held folder would close this; it
  is an idea in `docs/tasks/core.md`.
  A change of the cloud path composes the profile again, with a new
  provider. On Google Drive a check of a root that the provider holds
  costs one request for each folder of the path, and the take costs
  one more walk of the path. A root adopted with no identity is known
  by its place alone, and its take is not checked again.
- **A cloud root that gets another spelling.** The filesystem provider
  holds the cloud root with its links resolved. When the folder gets
  other capitals on a volume that folds case (`vapor` to `Vapor`), the
  path that the provider holds still opens it, and every path under it
  resolves to the new spelling. A call whose path resolves outside the
  held root resolves the root again. When it leads to a folder with
  the identity of the root that the provider took, the provider holds
  the new spelling and the call goes on. The identity decides, never
  the path: a link at the path of the root that leads to another
  folder is not followed, and the check of the root asks about that
  folder. The changes feed keeps the root that it watches. A poll on
  another root ends that watch, because a watch reports nothing from a
  folder after its name changed, starts one on the root of now, and
  expires the cursor, so a scan finds what changed in between. The
  changes that waited under the root before are dropped with it. A
  call reads the held root one time and does all its work under it, so
  a root that another call holds meanwhile never splits an upload, a
  move, or a deletion between two folders.
- **A local root path that leads elsewhere.** The runtime watches the
  local root with its links resolved, as they were when the profile
  was composed. Each check of the local root first resolves the
  configured path again. It can lead to another folder (a link that
  got another target) or to the same folder under another spelling
  (other capitals on a volume that folds case). Then the profile
  leases nothing more, its runtime ends, and the profile is composed
  again on that path, as at a start. Another folder is a folder that
  the profile did not adopt: the profile holds with a `root-replaced`
  question, and nothing of that folder syncs. The same folder under
  another spelling carries the adopted marker, so no question opens.
  The sync index and the queue go, as for a local folder at another
  path (below), and the startup reconcile checks each file one time,
  as after a restart. With no index row, nothing is deleted on either
  side. The new runtime watches the new spelling: on macOS a watch
  reports no file under the root after its name changed. A link whose
  target goes away is a missing root: the profile holds with
  `root-missing`, and a link that leads to the adopted folder again
  lifts the hold. An answer about the local root looks where the path
  leads too. While the path leads to another folder, the answer waits
  for the profile to be composed on it. `recreate` makes no folder
  through a link whose target is missing: the answer waits for a path
  that leads to a folder.
- **The check before destructive work.** Fifteen seconds is long
  enough for a swapped root to look like a tree of deletions. So the
  executor looks at the local marker again before it leases any
  intent, and before each deletion in the cloud. It looks one more
  time right before each step that moves or removes something in the
  local root on an answer that can be minutes old: the removal that a
  cloud deletion asks for, the removal of local-only content by a
  mirror, the landing of a download, a rename that carries a cloud
  rename, a rename that a scan makes (a file that was set aside before
  a crash, an entry that takes the spelling of the cloud), the
  conflict copy that an upload makes of the file of this device, and
  the answer to a question about a path. A file of another
  folder at the same path, with the size and the time of its index
  row, is no file of the profile. In a root that is another folder at
  that moment nothing moves. Work of the queue goes back to it with no
  attempt spent, and the roots are checked at once; a scan leaves the
  entry as it is. The look comes
  before the first look at the item, because the item is missing in
  another root, and a missing item reads as a removal that is done. A
  removal that runs on a worker waits for the worker, and a folder
  takes time: the worker reads the marker itself, before its first
  look at the item and right before each step that moves or removes
  it. The tick thread reads
  no content there: each worker that reads the adopted marker records
  the size and the modification time of the file
  (`root_identity.local_marker`), and the check compares the file with
  them. A marker that is not that file (another size, another time, no
  file) defers the work and starts a worker that reads it, and the
  work waits until that read says why: the adopted marker, which lets
  the work go, or another root, which opens the decision. Doubt holds
  the work and never lets it go. The record is in the state database,
  so after a restart it counts for as long as the marker has the same
  size and time; a marker that was rewritten in the meantime is read
  again first. A root that is not the adopted one defers the work and
  marks the root suspect, and the next check opens the decision. A
  root with no marker is compared, on the tick and on a worker, by the
  number and the creation time of its folder, which its metadata
  gives, or by the mark of its volume for the top folder of a card.
  With neither, no folder passes the check.
  The cloud side has the same check before each
  local removal that a cloud state asks for: the worker that finds the
  cloud object gone then reads the identity of the cloud root
  (`Provider::root_identity`), after that answer and never before it.
  That covers a cloud deletion applied in `two-way` and in `pull-only`,
  and the removal of local-only content by a `pull-only` mirror. The
  workers share these reads: a read that started after a worker's own
  call returned says the same to that worker, so a burst of deletions
  costs a few reads and not one for each file. A removal that finds the
  root in doubt starts the check of the cloud root at once. A root
  that is another folder, is missing, or cannot be asked defers the
  removal and marks the root suspect in the same way.
- **The cloud folder on a disk.** Another folder can take its path at
  any moment: a disk leaves and another one mounts there. So the disk
  provider looks at the root marker in each request
  (`core/providers/src/filesystem/taken_root.rs`), and in a folder that
  is not the one it took the request fails with `CloudRootUnavailable`:
  - An answer (a listing, a `stat`, a page of the changes, "not found")
    gets its look after the read. A download and a hash open their file
    through the open root, so each byte is of the root that was taken,
    also when another folder takes the path while they are read.
  - An upload gets it once its staged file is made. The commit renames
    that file, which is in the root that was taken, so in another folder
    it finds no source. Only a commit that fails looks again, because
    "the target is gone" is no conflict there, and a commit whose tag goes
    into a file next to the target, before it writes that file.
  - A step that takes an object away from its name (the last rename of a
    move, a deletion) opens the root folder, looks at the marker through
    that open folder, and acts through it. A folder that takes the path
    in between is not touched. The folders that the step needs on its way
    are made below the open root too, so a root that left is never made
    again. A tag that goes by the path gets a look of its own first. The
    folder is open for that step only, because a disk with an open folder
    cannot be ejected. Windows has no such call here yet, and works by the
    path after the look.

  On a disk of this device a look is one `stat` of the marker file. The
  volume, the number, the size, and the times of the file say that it is
  the one that was read before; when one of them changed, the content is
  read again. On a network share a `stat` can be seconds old and still
  tell of the folder that went, so each look there opens the marker, which
  asks the server, and reads it. A listing
  of a folder costs one look whatever the number of files in it, a small
  upload costs two, and a move or a deletion two to four. A marker that
  cannot be read is no word about another folder: the work waits, the
  status is an error, and nobody is asked. A share that does not answer
  for a moment fails the one request and holds nothing. A root that was taken with no
  identity has nothing to compare, and every look passes.

  The engine puts the intent back with no attempt spent, after many waits
  for longer, and checks the root at once. The answer to a question, a
  walk, and the changes feed wait for that check too. Only an answer that
  leaves things as they are (`skip`, `keep`) does not wait for a cloud that
  is offline. One gap is left: a folder that takes the path, is listed, and
  leaves before the look that follows. Google Drive needs none
  of this: the provider holds the id of the root folder and starts every
  path from it, so a folder that takes the name is never asked.
- **Return.** The original root coming back (the marker matches again)
  lifts the hold on its own, withdraws the decision, and runs a
  whole-scope reconcile. That holds for a root that was missing and
  for one that another folder replaced for a while. The sync index
  stays, because the same root came back: the deletions that the
  outage queued are dropped (below), and the scan compares each file
  against its row. A local root missing at daemon start parks the
  profile as a placeholder that the multi-profile runtime composes
  again when the folder returns, with no restart. The question of a
  parked profile is the same one when the configuration names the
  folder another way (a link to it). A `recreate` answer for a parked
  profile is carried out by a worker, which makes the folder and its
  marker; the profile is then composed on it. A folder that came back
  before the worker ran is the adopted one, and it keeps its index.
- **Answers.** `reattach` adopts the folder that its question names (a
  fresh marker where there was none) and `recreate` creates the folder
  empty and adopts it. The worker that carries `reattach` out compares
  the folder at the root with that one, also for an answer that was
  given with no mark or that waited for a start. It adopts no other
  folder. The answer is then closed with no action, nothing syncs, the
  profile asks about the folder that is there, and the timeline says
  so. An answer closes the same way when a running profile finds the
  root missing by then, and when the adopted folder is back. With the
  local root missing at a start, the profile is parked and the answer
  waits for a folder. Both answers set
  `reconcile.merge_without_deletions` so the reconcile that follows
  merges the two sides and propagates no deletion in either direction,
  then lift the hold. In a one-way mode the profile then holds for the
  confirmation of the mode (below). For the local root a worker reads and writes the marker of the answer, and the tick
  applies what it found. A marker that the worker writes is published
  as at a first contact, so two profiles that answer for one folder at
  the same moment adopt one identity. A marker that is another one
  when the worker reads it back is adopted by no one: the next look
  says what the folder is. An answer waits until the root gave its
  first word in this run, and while the marker of the local root cannot
  be read: an answer given while the daemon was stopped is carried out
  only after that, and an answer whose root came back in the meantime
  is closed with no action and keeps the index. A `recreate` of a
  profile that a start parked checks the mode again when its worker
  returns: a profile that is now in a mode that offers no `recreate`
  for that side adopts nothing, and its first look asks. A parked
  profile names its folder by the path in the configuration, and the
  runtime by the path with its links resolved; an answer about either
  spelling is an answer about the folder.
- **The folder that a local `recreate` makes.** Before a worker makes
  the folder, the tick records the answer, the path, and the id of the
  marker that the worker will write (`root_identity.local_pending`).
  The write of the answer can fail after the worker made the folder (a
  full drive, a stop before the tick that takes the result). The next
  try then finds a folder with that marker and applies the answer to
  it, and a start that finds it holds for the answer that waits and
  applies it, with no `root-replaced` question. A full drive or a stop
  can also come after the folder and before its marker. The answer
  then takes the folder when it holds nothing, or only the marker that
  the worker staged, and a check that finds a folder with no marker
  while the record counts holds for the missing root. A folder that
  holds anything else is not the answer's: the answer closes, and the
  profile asks `root-replaced` about it. The record counts only
  while its answer waits to be applied and the profile is on the path
  that it names. It goes with the answer: in the write that applies
  it, when it is closed with no action or refused, and at the first
  read after the profile moved to another folder.
- **A one-way mode asks again.** The merge flag is a rule of
  `two-way`. A mirror ignores it: it makes the target an exact copy of
  the source, and with an empty sync index it overwrites each file
  that differs and removes each file that is only on the target. The
  confirmation of a one-way mode is for one pair of roots, and a
  folder with another identity is another root. So every answer that
  adopts a folder (`reattach` on either side, `recreate`, and the
  `recreate` of a parked profile) ends the confirmation
  (`one_way.acknowledged`) in the one write that records the new
  identity, and the profile holds behind a new `one-way-mode`
  question. So does the write that gives its marker to a root that
  nothing told from another folder. The question about the pair before goes in that write,
  and so does an answer to it that was given and not applied yet: it
  was for the folder before. A stop after the answer finds no
  confirmation, so the next start holds too. Nothing is removed or
  overwritten before the user confirms the mode again
  (`sync-modes.md`). A question that cannot be written still holds
  the profile, with the reason in the status, and each tick tries to
  write it again. The confirmation names the provider next to the two
  paths, so one for a folder on a disk is none for the folder of that
  path in an account.
- **No empty source of truth.** A folder that Vapor makes is
  empty. In a one-way mode the side that the mirror copies from is the
  source of truth, and an empty one would have the mirror remove every
  file on the other side. One table (`offers_recreate`) says by side
  and mode whether Vapor makes a folder. It holds for the first contact
  and for the `recreate` option of the `root-missing` question:

  | Mode | Local root | Cloud root |
  |---|---|---|
  | `two-way` | made | made |
  | `pull-only` | made (the cloud fills it) | never made, no option |
  | `push-only` | never made, no option | made (the device fills it) |

  A first contact that finds no folder where none is made opens the
  same question, and the one-way question stays closed while the folder
  is missing. The setup finds the missing folder first: `vapor profiles
  check`, `profiles add`, `profiles set`, `init`, and the app give the
  problem `folder-missing` (`sync-modes.md` §Safety).

  The first contact with the source of a mirror is also where the
  confirmation is compared with the folder. The worker that adopts the
  folder looks into it (`mirror_source::SourceLook`, in
  `LocalRootLook::Adopted` and in the probe of the cloud root), and the
  write of the adoption keeps or ends the confirmation
  (`one_way::settle_the_source`). A write that does not land leaves both
  to the next look. The hold comes directly after that write, before any
  other step of the tick (`sync-modes.md` §Safety).

  At its first contact a profile also makes no local folder that an
  enabled `push-only` profile on the same folder copies from
  (`MissingRoot::SourceOf`). It waits behind a `root-missing` question
  with no option that names the mirror, in the text and as `mirror` in
  the evidence. Each reshape of the profiles gives the mirror of now to
  the runtimes that stay, and composes again a parked profile whose
  mirror changed.

  The reason and the question depend on what the profile knows of the
  folder (`MissingRoot`). One that it adopted was synced before, and
  the profile goes on when it is back. One at a path that the user set
  since was not: Vapor asks before it syncs with a folder there.

  With no option the profile waits for the folder, and the question
  says what the user can do: put the folder there, or give the profile
  another folder or another mode. The question is in the words and
  with the options of the mode: a profile composed again after a
  change of mode or of path withdraws an open question of the mode or
  the path before, and asks again. A `recreate` that reaches the daemon
  for such a side (a question of another mode, an older build) is
  refused: the reason goes to the log and the timeline, the question
  opens again with no option, and nothing is made.
- **An answer about the cloud root runs on the worker.** The tick
  thread never calls the provider for an answer. The answered question
  in the state database is the record of the answer, written by
  `vapor decisions resolve` as for any question. While the profile
  holds for the cloud root, the next probe of the root carries the
  answer out on the worker: for `reattach` it reads the folder at the
  path, adopts it when it is the one that the question names, and has
  the provider take it; for `recreate` it makes the
  folder, adopts it, and has the provider take it. An adoption takes
  only the folder that the probe read: when another folder took its
  place before the adoption, the try fails and the next one looks
  again. Each adoption reads the identity again after the take. The tick that harvests the probe
  applies the answer in one write, with the record that it was
  applied, and lifts the hold after that write. No probe starts while
  that write waits (a full drive): a write that failed is tried again
  with the result of the same probe, and no provider call is made
  twice. A daemon that stops before the probe finds the answered
  question at its next start, holds for it without a second question,
  and carries it out. A cloud folder on a disk that had no marker asks
  a second time when it has one and the answer did not land: after a
  stop or a failed try between the two, or when another profile or
  another device gave it the marker. The folder then reads as another
  one. Before the probe of a `recreate` starts, the tick records that the profile makes the folder at that place
  (`root_identity.cloud_pending`), as for a new cloud folder path, and
  no probe starts before that record is written. The record is written
  once for each try, after a probe of this run saw no folder at the
  place. A try that fails waits (5 seconds, then a minute, then ten);
  a folder that the failed try made is found by a probe in that wait,
  and it keeps the hold for the missing root until the next try takes
  it as the answer's. A daemon that stops
  after the probe made the folder and before the write of the answer
  finds that record at its next start: the first probe takes the
  folder at the place as the answer's, and the answer is applied with
  no second question.
- **The record knows the folder by its identity.** Time is weak
  evidence: a device that sleeps between two tries wakes past the end
  of the record. So once a try learns the identity of the folder that
  it made (the identity that the adoption returned or that the take
  read, the identity that a probe read before a try that failed, a
  folder that a probe in the wait found while the record counted),
  the tick puts that identity into the record. From then on the record
  takes that folder only, with no time limit, for an answer and for a
  new cloud folder path alike. A record with no identity (a create
  whose answer did not come, on a backend that gives the identity only
  in the adoption) counts for the short time of a new path; a try or a
  stop that comes later finds a folder that it does not know, and asks
  `root-replaced` about it. A try that finds no folder at the place,
  whose create returns or gets no answer, and that learns no identity
  of the folder leaves such a record, which counts from that try: the
  folder that the record knew is gone. A create that the backend
  refused made no folder, and a try at a place that holds a folder made
  none: neither renews the record.
  A write of the record that fails (a full drive) loses what the try
  learned, and the outcome of the try stands. Nothing is deleted
  either way.
- **Another folder starts from an empty sync index.** The index
  describes the pair of folders that the profile had. An answer takes
  another folder as one of the two, and so does a first contact with a
  new cloud folder path. The index goes in the write that records the
  new identity: every row, the ids, the moves that the cloud was owed,
  and the names that stand in for another. The merge flag covers one
  scan, and the transfers that fill the new folder can outlast it (a
  cloud with no room, a slow link). Read by a later scan, a row for a
  file that is not in the new folder yet is a file that was deleted
  there, and the scan would carry that deletion to the other side.
  With no row nothing is deleted on either side, and the scan compares
  each file one time, by content. What that costs: a file that was
  deleted on one side while the profile held comes back. The questions
  about paths go in the same write, and so does an answer to one that
  was not applied yet: they name files of the folder before, and an
  answer would act on the new one. While a root holds, an answer about
  a path waits: for the root that comes back, or for the answer about
  the root. Everything
  that an answer writes to the state database is one write, so no
  start finds a new identity next to the index of the folder before.
- **A disk that takes names in another way starts from an empty sync
  index too.** The user can copy the sync folder, marker and all, to
  another disk at the same path. Where the new disk joins `A.txt` and
  `a.txt`, the copy holds one of the two, and the row of the other one
  would read as a removal. So the profile notes whether the disk joins
  capitals, and the type of its file system
  (`root_identity.local_names`). Two disks that both join capitals can
  differ in rarer names: `Straße.txt` and `Strasse.txt` are two files
  on exFAT and one on APFS. The profile compares the note at the
  start, at each check of the root, and in the guard that a scan and a
  deletion ask before they act: a copy can keep the time of the
  marker. The disk answers for the root marker: it finds `.vapor-root`
  under other capitals, or it finds nothing. When one of the two
  answers changed, the index goes in the write that records the new
  one, the queue stays, and a scan compares each file. The first note
  drops nothing. An answer that the disk does not give changes
  nothing, and a root that holds no marker gets no note. On a network
  share, "nothing there" is no answer against a note that says "joins":
  a Mac says it from its memory for a minute and more, of a name that it
  finds before and after. The step that can cost a file is the one to
  "joins", and it has a proof: the share finds the marker under both
  names. So a share that joined capitals still joins them when the Mac
  finds nothing, and a wrong first answer costs one index at most.
  Where a look by the name finds nothing on a share, the check of the
  root opens the name too, because the open was right when the look
  was not. An open that fails is no answer. When the open finds
  nothing either, the worker asks the server. "Nothing has that name"
  from a server that has the marker is an answer: the folder is on
  another share now, so the note says "keeps apart" and the index
  goes. That ends the state in which the worker asks, so the question
  does not come at each check. A FUSE disk that does not know the
  question answers with an open. With no answer, the user could make
  `A.txt` next to `a.txt` on that share and copy the folder back, and
  the content of one file would go over the other one. The guard
  before each step asks with a `stat`, and with an open where the note
  says that a share keeps capitals apart. The type of a network share
  or of a FUSE disk says nothing about the disk behind it. A mirror
  does not ask the index before it removes a file, so a `push-only`
  profile takes what the copy does not hold out of the
  cloud, as its mode says.
- **A cloud folder on a disk has the same note**
  (`root_identity.cloud_names`). A copy of it on another kind of disk
  would read as a removal of the one file and as an edit of the other,
  and this device would lose what is the last version by then. Only a
  worker asks that disk. The write that adopts the folder holds the
  note, because the first files sync at once. The check of the cloud
  root compares the note, and so does the provider wherever it looks
  whether the folder at the path is still the one that it took, which is
  after each read and before each step that takes something away. A disk
  that takes names in another way is not the root for the provider: it
  refuses the call, and the profile checks the root. The check then
  drops the index first, and the provider takes the folder at the check
  after that, so no work of the profile meets the new disk with the old
  rows. A disk that does not say how it takes names is taken as the
  noted one, and the provider asks again when it looks at the marker.
  When there is no note and the disk does not say it at the take either,
  only the check of the root asks, until the provider takes the root
  again.
  `.VAPOR-ROOT` is the marker when it has the number of `.vapor-root`,
  or its size and its time: `sshfs` and some shares give one file a
  number for each spelling. Any other file there says that the disk
  keeps capitals apart. A disk that does not answer fails the call for
  now: nothing is removed or written over, and the index stays. A
  `pull-only` profile removes here what the copy does not hold, as its
  mode says. On a disk of this device a look asks for the names only
  when the marker file has another state, as it has on each other disk.
  On a network share, which opens the marker for each look, one open
  answers for both where the share joins capitals, because the provider
  opens the marker by its name in capitals. Where the share keeps them
  apart, it is one open more, which finds nothing. When nothing has the name
  in capitals on a share that joined them, the marker is opened by its own
  name, and it is still the root until the check asked the server. A call
  that was refused waits for the check of the root, with no try spent. A folder
  that a cloud program keeps on this Mac (iCloud Drive, a folder in
  `~/Library/CloudStorage`) is asked in the same way: a `stat` of the
  marker, one of its name in capitals, and `statfs` for the type. On
  macOS 27 both are plain folders on the volume of the home folder, with
  no mount of their own, so that volume answers, whether the program
  runs or not. No test of Vapor restarts such a program. An error there
  is an answer that does not come. Google Drive as the provider has no
  such disk.
- **An answer acts only while the profile holds for its question.**
  An answer can wait for its turn: `recreate` for the cloud root needs
  the cloud, and the device may have no network. The root can settle
  another way in that time: the folder comes back, or the user sets
  another path. The answer is then closed with no action, and so is an
  answer about another path than the one that the profile has now.
  Applied to a
  profile that runs, it would drop the index and the queued deletions,
  and a file that the user just deleted would come back. `reattach`
  is for a folder that is there: when the folder of the question is
  gone by the time of the answer, none is made in its place, the
  answer is closed, and the profile asks about a root that is
  missing.
- **Nothing that started before an answer goes on after it.** A
  transfer that was in flight when the root changed belongs to the
  folders that the profile had: its end would write an index row for a
  file of the folder before. A scan in progress holds listings of that
  folder. The tick that applies an answer ends both. The intents of
  the transfers return to the queue and start again against the
  folders of the answer, and the scan of the answer starts from
  nothing. A provider call that is already on its way cannot be called
  back. No check of the cloud root is on its way when an answer about
  it is applied: the answer rode on the last probe, and a check that
  started before the user answered lands first, with the word of the
  root before the answer, which keeps the hold.
- **An answer about one path waits while the profile is on another
  local folder.** Such an answer acts on that path (a file that goes
  to the trash, a deletion in the cloud), and the path is no part of
  the profile then. It is applied when the first folder is set back,
  and closed unapplied when the user answers for the new folder.
- **A local folder at another path takes the queue with it.** The
  sync index and the queue hold full paths. When the local root of a
  profile is at another path than the adopted one, every row and
  every queued intent names a path of the folder before: such an
  intent can never run, because every path of a profile is inside its
  local root. So the queue goes with the index, and with it the
  failed intents, which would keep the profile in `error` for paths it
  no longer has, each open
  question about one path, and each answer about one path that was not
  applied yet: both are recorded as withdrawn, and a withdrawn
  question never holds back the same question about that path later.
  A file of the new folder that fails still is found again by the scan
  that follows, and fails again on its own path.
  That happens at the answer (`reattach`,
  `recreate`), in the same write. A path that is set back before the
  answer loses nothing: the profile is composed again on its adopted
  folder, the question is withdrawn, and the index and the queue are
  as they were. What the profile queued for the other folder while it
  held there (the scan of that folder, what its watcher saw) is
  removed then, because it names paths outside the folder that the
  profile has. When the user moved the adopted folder itself to the
  new path, marker and all, no question opens, and the index and the
  queue go when the profile finds its folder there. The text of the
  resolved path decides, because the rows are keyed by it: the same
  folder under another spelling (a root whose capitals changed on a
  volume that folds case) is another path for every row. An answer about
  another folder at the same path keeps the queue, minus the
  deletions: its paths are still paths of the profile.
- **The outage is forgotten.** A root going away looks like deletions
  to a watcher that reports files one by one (inotify reports every
  file under a removed directory before the directory), so every
  recovery, on its own or by an answer, drops the queued `Delete` and
  `ApplyRemoteDelete` intents and re-baselines the remote changes
  cursor before the reconcile runs. A remote deletion whose probe
  fails (the root missing is one such failure) is retried, never
  applied: only a stat that answers "no object" finishes a deletion,
  and an intent dropped while its probe ran is honoured when the
  probe returns.
- **Limits.** The marker is the identity, so a copy of the adopted
  folder with its marker (a backup put back, a copy that keeps the
  times) is the adopted folder for every check. So is a copy that the
  user moves a link to, where the path of the cloud folder on a disk is
  a link or goes through one. The daemon works in the folder before
  until it starts again, and a file that the copy does not have is then
  one that was deleted in the cloud. The check before
  destructive work compares the size and the time of the marker file,
  not its content. Another marker with the same size and the same time
  passes it: on a filesystem with times in whole seconds or two
  seconds, a marker that another profile wrote in the same second, or
  a filesystem that gives every file one time. The content read of the
  next check finds it, within 15 seconds. A look and the system call
  that follows it are two steps, and a root that is swapped in the
  time between them is not seen. No open folder can close that time
  for a removal: the trash of the user takes a path.

## Loop prevention (self-write cache)

Bidirectional sync must prevent the daemon from re-uploading changes it just applied from remote (and symmetrically re-downloading changes it just uploaded). The `self_write_cache` is an in-memory ring with durable-operation backing:

- **Record on every provider write.** On completion of any `upload`, `download`, `delete`, or `rename` issued by the daemon, record `(remote_path, op_id, content_hash, expiry_monotonic_ms)` into the cache.
- **Match on every inbound provider event.** Provider changes-feed events are matched against the cache before becoming intents. Primary correlator is the provider's `op_id` tag (xattr on filesystems that support it; a side-file fallback at `{path}.vapor-meta.json` when xattr is unavailable or write-failed). Content-hash is the fallback correlator when `op_id` is absent (e.g., third-party tool wrote the same bytes). A hit suppresses intent creation and records the suppression in diagnostics. An op-id match alone is not proof: the tag survives an in-place edit (an append, a same-size rewrite), so the change's size and mtime, which every feed reports when the backend has them, must still agree with what the transfer recorded; the durable sync index applies the same rule once the cache record has expired. The op-id of another write is no echo for the index, also when the size and the time agree: two devices that save one file at once can give both versions one size and one millisecond. An object whose op-id cannot be read is judged by its size and its time. Content-hash equality is positive proof on its own, and a change that carries another hash than the index is a change whatever else agrees. A change whose size and mtime are the ones the index recorded is no change, with or without an op-id: an object that no Vapor wrote has none, and a `chmod` of it changes no bytes.
- **A download asks whether there is anything to download.** A change that passes the echo check can still carry the bytes of the last sync (a `touch`, a rewrite with the same content). When the object has the size the index recorded and a local file is at the path, the planner compares the object's hash with the index before it transfers anything. Equal content means nothing is downloaded and the local file is not rewritten; the index takes the object's new time, and a local file that changed since the last sync gets its upload queued, because that edit is the one change there is. The apply step makes the same check on the payload it holds, so an edit that waits for its upload never becomes a conflict copy under the old bytes.
- **A rename of the daemon is recorded as a pair of paths.** A watcher reports a renamed folder as the folder that left and the folder that came, and some report each file in it. A record ends one debounce window (`MAX_DEBOUNCE_WINDOW_MILLIS`) after the watcher reported both paths, also when a report was the echo of a write at that path, and 5 minutes after the rename at the latest (`OWN_RENAME_MAX_MILLIS`): a watcher that folds a burst into a scan can report a rename minutes late. The daemon keeps the last 256 records, and memory pressure does not shorten them. An event for a path that is gone, at or under the old path, is about an entry that came there after the rename when the index holds that path or work is queued there, since a rename takes the rows along and waits while work is queued under the old path. That covers a new file whose upload or move has not recorded its row yet. Otherwise it is judged at the path that the rename gave it. It is the daemon's own when what is there is what the rename put there, or when nothing that synced was there. Otherwise the event goes on for the new path, which an ignore rule or a file on the way drops as it drops any event: a file that the user removed under the old path at the moment of the rename is a deletion, a folder that the user moved in gets the events of its files, and a file that the user changed syncs, or is restored in `pull-only`. An event at or under the new path is the daemon's own when it names the renamed folder, a synced folder in it, or a file that still has the size and the time of its index row. A file under the new path that differs from its row is a change of the user and syncs. So does a folder that is new to the index. A report that comes after its record ended (a report after the cap, a report of a file after the window, or a report of a rename that 256 later renames pushed out) costs one lookup and one hash for each file under the new name, and no transfer: the upload planner finds the content that the index holds.
- **What Vapor removed on this device stays known.** For the time of the record (`DEFAULT_TTL_MILLIS`) a report that nothing is at the path needs no other proof. A device that is busy or asleep reports later, and no clock says how late. So the record stays, also the one of the old path of a rename that Vapor made, and it stands for what was under the path too. After its time it counts only while the index knows no file and no folder at the path or under it, so it hides no removal of something that synced. A late report that counted as one of the user would take an empty folder of that name out of the cloud, which another device may have made since. The record ends when something is there again. A report does not end it: one of what was there before can come first. It has a place among the `MAX_ENTRIES` of the cache, and the oldest one goes first. After a restart there is no record, and nothing is reported again. The cache of the changes feed keeps no record past its time.
- **A record names its path by one spelling.** A write records its echo, and its index row, under the spelling that it was planned with. The check has no rule that folds names: a record for `docs/a.txt` says nothing about an event for `Docs/a.txt`, so a write of another device under another spelling is never taken for an echo. The order of the work keeps the two in step: a change of spelling waits for the work that runs under the old one (§Directory and symlink semantics), so no write ends under a spelling that the index left while it ran.
- **Local watcher echoes verify the current file, never the tag alone.** The local-side twin of the cache (suppressing watcher echoes of download-applies) requires the file's *current* size and modification time to match what the daemon wrote, with no hash on the tick thread: the op-id tag survives later writes, so a tag-only match would keep suppressing genuine user edits for the record's whole TTL after a download. The record of a deletion matches by the state of the path: it suppresses the echo while the path is gone. It is dropped when a report finds something at the path or below it, when a file there or below it goes to its upload, and when Vapor itself puts something there: a watcher can tell of a new folder and of its removal by the user in one report, and then nobody sees the folder in between.
- **An echo is about a file that is in sync.** Each write of the daemon gets its index row in the tick that records the write. When the index has no row for the path, the file left the sync since, and what comes there now is no echo, on either side. The row also says which content is in sync. A record counts only while the row has the hash that was recorded, and while no transfer to that side is queued or runs at the path: a download for a change in the cloud, an upload for a report on this device. Two files that swap their names and swap them back within seconds look in the end as the daemon left them, and so does a file that gets its old text and date back. The row, or the transfer in work, says that something else had the name in between. Where one of the two hashes is not known, the record does not count, and the change gets one look, which records the hash. In the cloud, a change with the size and the time of the row is still no change. A change that carries another hash than the record is another text, whatever else agrees. The record of a removal ends when a file or a folder is at the name again, or below it, by another device or by this one. On this device, a folder that Vapor renames also ends the records in the folder that had its new name before, at each path that the renamed folder has too. The other ones stay, because their report can still come. In the cloud, the records of the files that this device removed with a folder stay when another folder with such names takes its place: a removal of one of them by another device, in the same 30 seconds, waits for the next scan. In the cloud, a change is no echo either while a removal of the file here waits or runs: its look can be older than the return of the object. One case is left: a whole folder leaves the cloud, the feed names only the folder, and it comes back while the look before its removal here is on its way. Its files go to the trash here, and the next scan of everything brings them down again. On this device the record also holds the number of the file. So another file that a program put there with the same size and date is no echo, also on a volume that keeps its numbers only until the next mount. Windows gives no number (§Another file with the same size and time). The user puts a file back from the trash, or another device puts an object back in the cloud, and it has the size, the date, and the tag of the record. A report that finds the path on this device empty also ends what the daemon recorded there and under it, a write or a rename that put it there, because the row can still stand: the user gives a file or a folder another name, and takes the old one back while the cloud still makes the move. The other files of a folder that the daemon renamed keep their record. When no report said that the path was empty, as after a storm of changes that became one walk, the end of the move of a file or a folder looks at the old name and queues what is there. Where nothing tells a folder from another one (Windows, exFAT, a network share), only this look finds a folder that came back. An own write whose row is missing costs one comparison by content, which finds the same bytes and sends nothing.
- **Eviction and bounds.** TTL and max-entries are defined in `core/shared/src/constants.rs`, module `self_write_cache`, with `DEFAULT_TTL_MILLIS: u64 = 30_000`, `MIN_TTL_MILLIS: u64 = 5_000`, `MAX_ENTRIES: usize = 10_000`, `MIN_ENTRIES: usize = 1_000`. Eviction policy is LRU-on-insert; TTL expiry runs on the same 1s tick as throttle sampling. Memory-pressure floor: under memory pressure the cache may shorten TTL toward `MIN_TTL_MILLIS` and trim toward `MIN_ENTRIES`, but never below those floors (loop-prevention is a safety guarantee, not an opportunistic feature).
- **xattr vs side-file precedence.** Writes attempt xattr first; on `ENOTSUP`/`EACCES`/`EROFS` the fallback side-file is written atomically alongside the payload. The filesystem provider writes both before the payload is renamed into place: nothing that can fail (a full disk) runs after the commit, so an object never lands untagged. An upload whose commit fails puts back the side-file that it wrote over, and only while the side-file still holds its own op-id: another device can have tagged its object there in the meantime. Two short windows stay, between the read of the old side-file and the write over it, and between the check of the op-id and the undo: a write of another device inside one of them leaves its object with another tag or with none. That costs one read of the content hash at the next upload or deletion of the path, because no check trusts the tag alone. Reads check xattr first, then the side-file; if both are present the xattr wins. The filesystem provider is responsible for hiding side-files from enumeration so they do not surface as independent intents.
- **Crash safety.** The cache is purely in-memory. A daemon crash followed by restart forces a conservative whole-scope reconcile (already present in the runtime loop) which re-establishes baseline state without needing the cache to persist across restarts; cached entries for in-flight writes are re-derived from durable queue recovery.

## Multi-profile watch coordination

Two enabled profiles may have the same local root: each sends it to its own cloud folder. Local roots that lie one inside the other are refused, because the outer profile would sync the files of the inner one a second time. The later profile of such a pair in `vapor.json` does not run, `vapor status` lists it with the reason, and `vapor profiles add` refuses the folder. Two pairs on one shared root are refused the same way. A `pull-only` profile does not share its local root: it removes every file that its own cloud folder does not hold, the files of the other profile included. Two `filesystem` profiles do not share a local root when their cloud folders are one folder, or one inside the other: each file would be copied into the other folder without end. In Google Drive a path does not say whether two folders are one, so there the daemon compares the ids of the folders while the profiles run (below). For profiles that share a root, the watcher must dedupe while keeping per-profile state isolated:

- **One watcher per distinct canonical local root.** Profile startup computes the canonical realpath of each profile's local root. Profiles sharing a canonical root share one fs-watch watcher; non-overlapping roots each get their own watcher.
- **Per-profile event fan-out.** On each raw fs-watch callback, the normalized event is matched against every enabled profile's sync-root prefix + ignore rules. Profiles that match each receive an independent copy of the event in their own bounded ingest queue, tagged with `profile_id`. Profiles that do not match do not see the event.
- **Per-profile debounce, scheduler, durable queue.** Each profile has its own debounce/coalesce tick, keyed scheduler, and durable queue. Implementation note: isolation is per-profile SQLite *files* (`state/profiles/<id>/vapor.sqlite`), not profile-keyed tables in one file; a corrupt or quarantined profile DB then cannot take out its siblings. The implicit `main` profile uses `state/vapor.sqlite`. No in-memory structure is shared across profiles below the raw watcher level.
- **Shared workgate, throttle, resource ceilings.** The workgate, throttle controller, bandwidth shaper, and effective resource ceilings are daemon-level (single process serving all profiles). Profile-override MIN-lowering resolves to a single effective ceiling set that gates all profiles; per-profile work still queues behind the shared workgate under the shared caps.
- **Blast-radius containment.** A panic or error inside one profile's scheduler, reconcile, or provider execution must not kill the watcher or other profiles. Release builds unwind, each profile's tick and each provider job runs behind a panic catcher, and a caught panic suspends that profile with its reason and leaves the watcher and the other profiles running. The runtime composes a suspended profile again after 1, 5, and 30 minutes, then each 30 minutes. A profile that was never composed (an unknown provider, an unknown `syncMode`, a relative root, a local root inside the one of an earlier profile) is listed the same way. A profile composed while the daemon runs (the first profile of an install, one whose root came back, one composed again) starts from the settings and the pause state that hold then, not from the ones the daemon started with.
- **Same-path double-write safety.** If two profiles target the same provider account and the same remote subtree, they are allowed to coexist but a write from profile A and a write from profile B to the same file are treated as simultaneous writes and resolved by the conflict-handling rules above (keep both). An op-id carries the device and a tag of the profile, so one profile never takes the write of the other for its own echo, and the two never stage an upload under one temporary name.
- **A change of the profile set applies while the daemon runs.** Each tick looks at `vapor.json` (one `stat`) after it took the requests of the user and before a profile does any work, and reads the file again when it changed, also when the change came between the load at its start and the first look. An idle daemon ticks once a second, one with work each 250 ms, and an event or a request makes a tick at once. So a `vapor resume`, a `vapor reconcile`, or an edit that comes after a change of the settings is handled under the new ones: a `pull-only` mirror that the user set to `two-way` takes no later edit, and a file that a new rule hides is not sent. A change that comes inside a tick counts from the next tick, and an upload that runs goes to its end. A profile that was added or enabled is composed, with its own startup reconcile. One that was disabled or removed from the file stops: what its watcher reported goes to its durable queue first, as at a shutdown, and its runtime ends on a thread of its own, because the end waits for its provider calls in flight. No profile is composed on a place of a runtime that still ends: a call in flight can still write into its folders, and a new profile can name the same folders under another id. A place is the id (one state database), the local folder, or the cloud folder, also when one folder is inside the other. The profiles that wait are composed by the tick after the end, and a profile on other folders does not wait. A new `name` is taken with no other effect. The other profiles keep their runtimes and start no scan. A profile whose folders, provider, or mode changed in the file ends the same way and is composed again from the new values, on its own state database. Every runtime on a definition that the file no longer has ends in the step that composes the new ones, so the set that runs is the set whose neighbours the file was checked for. A profile that got another local folder, or a cloud folder that exists, adopted the first one: it holds behind the question of §Root identity, and creates and deletes nothing. A cloud folder path that names no folder is made and filled with no question about the folder, in every mode but `pull-only`; a `push-only` profile asks for the confirmation of its mode again first (§Root identity). Two profiles on one local folder whose cloud folders are one folder, or one inside the other, would copy each file one level deeper without end. For a cloud folder on a disk the paths say so, and the configuration refuses the pair. For a cloud API a path says nothing, so each provider reports the ids of the folders on the way to its root (`Provider::root_ancestry`, from memory). A profile records them in its state database (`root_identity.cloud_ancestry`), and the daemon judges it by that record until its provider found its root in this run. Before and after each tick the daemon holds the later profile of a pair whose roots hold each other, with the reason in its status, so a profile composed at a start or composed again is held before its first tick. A tick in which a provider finds another chain of folders leases no work: the judgement comes first. A profile with no record from the run before waits while a profile before it, on the same local folder and with the same kind of provider, looks for its cloud folder for the first time, and its status says for which profile. A profile that does no work and finds no chain ends the wait: one that is held, suspended, or failed, one that waits for a sign-in, and one whose first check of the root ended in an error or a question. A profile that the user paused still checks its root, so its chain ends the wait. The record of the chain goes while the profile waits and comes back when the wait ends, so a daemon that stops during a wait waits again at its next start. The runtime of a held profile ends as the runtime of a profile that leaves does, and a stand-in keeps its place; a profile that is held is no neighbour of a third one. A profile that is held this way is composed and judged again at the next change of the profile set. Every 15 seconds a worker also looks at its cloud folder with a provider of its own, kept from one look to the next, and at once when a profile before it is held in turn, once the runtime of that profile ended. When the folders were moved apart, the profile is composed again with the ids that the look found, with no change of the configuration. The order of the profiles in the file is the order that decides which one is the later, and a new order alone applies while the daemon runs. A file that is empty or gone ends every profile only when it is so for a second (`engine::CONFIG_GONE_WAIT_MILLIS`), because a writer that truncates the file shows the same for a moment. In that second a resume, a reconcile, and the news of a sign-in wait, and no profile is composed; a pause does not wait. It is the same for a save that comes while the daemon reads the file: what it read counts for nothing, and the next tick reads the file again. A file that does not parse changes nothing, and the log gets one warning for each version of it.
- **A removal of a profile runs next to the other profiles.** `vapor profiles remove` writes an order to `state/removals/<id>.json`, then takes the profile out of `vapor.json`. The second write is the commit, and the order then gets a mark that says so. One lock of the configuration covers all of it. The order keeps the name and the two folders of the profile, which `vapor.json` names no more, so each later answer about the removal names them too. An order that lacks one of them stands all the same: an answer leaves out a folder that the order does not name, and gives the id for the name. When `vapor.json` names the id again and a new removal cannot write the file, the earlier order comes back as it was. An order with no mark whose profile is still in the file orders nothing, and the daemon deletes it. One whose profile left the file was cut short between the two steps, so the daemon or the next command marks it and goes on. A `vapor.json` that is gone, empty, or cannot be read does not say who left, and an order with no mark then waits. After the commit the order stands until the sync state and the sign-in are gone, so a stop at any moment loses nothing and the next start goes on. The daemon looks at the orders each second. The runtime of the profile ends as the one of a disabled profile does, and the removal waits until nothing in the daemon holds the state database, the sign-in, or the cloud folder: no runtime that still ends, no call to the provider that outlives one, no purge that reads its trash. A worker does the rest, because a disk and the secret store can take long. In the cloud folder on a disk that the profile has, and in each one that it left, it puts back what a stopped deletion left in the comparing area (§The end of a compared deletion). It deletes the state database, then the rest of the state, then each sign-in of the profile, and the order goes last. Each step can run twice. No step touches a file of the user or a trash. A cloud folder on a disk that is away, or that does not answer within 5 seconds, holds no removal open: a file that a stopped deletion left in its comparing area then stays there, and no later run puts it back. While the order stands its id is taken: no profile with it is composed, and `vapor profiles add`, `vapor init`, and `vapor auth login` refuse it. An edit of `vapor.json` by hand can still give the id to another profile. The removal goes on, that profile waits for its end, also over a restart, and starts with nothing of the old one. When the try failed, the status is an error whose reason names that id. A sign-in that started before the removal and ends after it keeps no token and says so. With no daemon, the command does the same work under the lock that a daemon holds for its whole life. With one, it waits up to 20 seconds (`constants::profile::REMOVAL_WAIT_SECONDS`) and then answers that the removal is open; when the daemon dies meanwhile, the command takes the lock and ends the removal. In every case it answers within 25 seconds (`REMOVAL_ANSWER_SECONDS`), also when a disk or the secret store does not, because the Mac app ends a command after 30. When the state or the sign-in cannot be deleted (a locked keychain), the reason goes into the order and the log gets one WARNING for the try. `vapor profiles list` shows each open removal with what it waits for, and the next try comes at the next start of the daemon or at the next `vapor profiles remove` of that id.
- **Crash recovery.** Restart reloads the enabled profile set, reconstructs watchers per distinct canonical root, and issues per-profile whole-scope reconcile intents at startup (profile-keyed) so each profile's volatile pre-DB intent loss is reconstructed independently.

## Control and observability

- App queries daemon over IPC for status, queue depths, reasons (see `docs/architecture/ipc-contracts.md`).
- App issues controls: pause/resume and reconcile (the app's Sync Now) over IPC; settings go through `vapor.json`, which the daemon reloads.
- Diagnostics expose throttle cause, retry state, conflict outcomes, current effective resource ceilings, measured utilization, and the active idle-boost state with a human-readable reason.
- The timeline answers "what happened" (`core/daemon/src/timeline.rs`, `vapor timeline`). It is in memory only, so a restart empties it, and nothing of it goes to the log. It has one list of events for the daemon (a conflict, a failure, a decision, a change of state) and one list for each profile of the files that synced, each with `timelineLimit` entries. No event grows with the size of a sync: a scan of one folder gives none, and a tick with several conflicts or failures gives one that names the first and counts the rest. So a large sync pushes out neither a conflict nor the files of another profile. The answer counts, for each profile, the events and the files that the lists dropped or that did not fit, so a reader knows what it no longer sees.
- Each file that synced gives one row, from what the transfer, the move, or the removal already read: no row costs a look at the disk or a request to the provider. A row reaches the timeline when the tick that recorded the work is saved. A tick that is not saved runs its work again, and that run gives the row.
  - An upload and a download give `added` or `changed`. A conflict copy gives a row when it goes to the cloud, next to the `conflict` event.
  - A rename or a move gives one `moved` row with the old path. A folder that moves as a whole gives one row, and its files give none.
  - A removal gives `removed` with its cause. Each file of a removed folder gives a row, and the emptied folder gives none. Only a folder that a `pull-only` mirror takes from this device as a whole gives one row for all that it held.
  - A file that goes to the trash of Google Drive because another file has its name (§Two objects of one name in the cloud) gives a `removed` row with `twin`, one time, when the removal is certain, also when a later start finishes it. The provider reports it (`Provider::take_trashed_twins`). It counts in no statistics and ends no failure: the file at the path did not sync. A profile that stops between the end of the removal and its next tick, as for a change of its settings, gives no row. Neither does the later one of two equal files that two devices made at one moment: this device made it a moment before.
  - Two sides that hold the same bytes already, a change of only the mode or the time, a new folder, and an object of the operating system that Vapor clears out of a folder give no row: nothing that the user made was sent.
  - An upload that landed and whose answer was lost gives its row when the retry finds the object: the op-id on the object names the intent that wrote it, and when. A scan that meets an object of an older intent, as after a loss of the index, gives none.
  - A rename whose answer was lost gives its `moved` row when the retry finds the index row under the old name. When the changes feed named the move first, or the deletion of the old name ran first, nothing holds the old name any more: a file then shows as an upload of the new name, and a folder gives no row. A folder that another device gave the same new name gives none either.
  - A removal in the cloud whose answer was lost gives no row: the retry finds no object, and nothing is left that says who removed it.
- The throttle reason belongs to the state that the status shows. A relaxation inside the minimum time of a state keeps that state (§User resource budgets). While it holds, the reason is the one for which the state was entered or last kept, in the past tense, with a note that the state is held for a few more seconds. The reason of the state that comes next shows when that state does. A change of the cause, or of whether the state is held, publishes the status again at once.
- The status says what does not sync for now, and why, besides what the queue holds. It counts the folders on another volume than their sync folder (§Directory and symlink semantics), on this device and in a cloud folder on a disk, and names the first ten: a folder of this device by its path here, a folder of the cloud side by its path in the cloud folder, never by the path that it would have on this device. A whole-scope scan counts them again; a scan of one folder counts again what is at or under that folder, so a disk that left it leaves the count. No event says that a disk came or left, so a worker also checks at the pace of the root checks (15 seconds) that each folder is still on another volume, and finds a disk mounted inside the local root by the list of the mounts; a folder whose disk left is scanned, so what the disk hid syncs then, not at the next daily scan. The check judges a folder by its device, as the walk does: a mount of a folder of the same device (a bind mount) is no disk, a folder that cannot be read keeps its place, and while the local root is held for a decision the check changes nothing. It also counts the files that wait for their writer: a file whose writes never pause as long as its quiet window, on this device in the debounce, in the cloud folder in the changes feed of the provider. Such a file has no queue row. It counts once it has waited longer than the longest quiet window (`MAX_DEBOUNCE_WINDOW_MILLIS`, 8 seconds), so a file that is written for a moment never counts, and only while its writes go on: a file that waits in the debounce for another reason (the ignore rules being read again) does not count. Both counts are read from memory on the tick thread: the debounce map, and the list of paths that the feed stores at the end of each poll (`Provider::files_waiting_for_writer`). The engine leaves out of both counts the paths that it would not sync (an ignore rule, a disk on this device), and counts no cloud file while it does not poll the feed (a pause, `Suspended`, a root that is away), because the list is then as old as the last poll. `vapor ignored` lists every folder on another volume of this device with its own walk, and the folders of the cloud side that the daemon names.

## Statistics

`vapor stats` says how well Vapor works. The daemon counts
(`core/daemon/src/statistics.rs`), `core/shared/src/statistics.rs` says
what the counts mean, and the CLI puts the two together. Nothing leaves
the device by itself, and there is no setting.

**What is counted.** For each profile: the synced files by direction and
kind with their bytes, the time from a change to the end of its sync, the
tries that failed, conflicts, events that the watcher had no room for, the
requests by kind, and how long there was work that went slower on purpose,
by cause. For the daemon as a whole: how long it ran, its starts, the
starts after an end that nobody asked for, its processor time, its memory,
and what moved while the bandwidth limit held. What the count itself costs
is one of the numbers.

**The time of a file** begins when the file was written, by the clock of
the file system, or when the watcher reported it. It ends when the other
side has the change. Only a change that Vapor saw live has a time. A file
that a scan found, a first sync, and work that a restart took over count
as files with no time, because their begin is not known. For a change in
the cloud the begin is the time of the last write, which is known where
Vapor watches the cloud folder itself.
A feed that is polled gives no time. The time in which the device sleeps
is no part of it, and neither is a time in which the profile waits for the
user: a pause, a sign-in, an answer about a folder.

The time has seven parts:

| Part | What it is |
|---|---|
| `quiet` | the quiet window of a change on this device |
| `poll` | until the daemon took up a change of the cloud, with the quiet window of a cloud folder on a disk |
| `waiting` | in the queue, with no limit that explains it |
| `slowed` | in the queue or at a halt: a throttle state, the bandwidth limit, no room, a cloud that is away or that asked for fewer requests |
| `retrying` | the wait for the next try, after one that failed, without the time in which the cloud is known to be away |
| `checking` | the comparison of both sides, and the read of the content |
| `moving` | the transfer, the move, or the removal |

`waiting` has a share in which a place for new work was free. Nothing but
Vapor lets a file wait then, so this share is the number for its own
slowness.

**What it costs.** The tick thread adds numbers in memory. It follows a
change by a hash of its path, never by the path, and at most 10 000 at one
time. A wait costs no look at the queue: two clocks run in each tick, one
for a slow state and one for a free place, and a file reads both at the
begin and at the end of its wait. A few ways out of the queue tell nobody.
So the changes that are followed are dropped when the queue is empty, which
one small read in a quiet minute says, and an old one also when others need
its place. A worker thread writes, in a tick that
runs anyway: once for each minute in which something happened, and one time
in an hour in which nothing did. A crash loses the numbers of its last
minute, and of the quiet minutes of that hour.

**What is kept.** `state/statistics.sqlite` has one table of rows, by
profile, length, and begin. The counts of a row are a JSON text. Rows of 5
minutes stay 2 days, and rows of an hour stay 31 days. A minute in which
nothing happened counts in the row of its hour only. A row that exists is
added to, so a restart goes on in it. The file
holds numbers and the ids of profiles. A removed profile takes its rows
along, and `vapor uninstall` takes the file
(`state-schema-migrations.md` §The file of the statistics).

**An end that nobody asked for** is known by a mark that the daemon sets
at its start and clears at an end in order. A device that started again
after the last write took the daemon with it, and that is not counted. A
`vapor run` whose terminal window was closed is counted: nothing tells it
from a kill.

**What the numbers mean.** `Period` adds the rows of a range up, `today`
since midnight of the device, `week`, or `month`, and gives six answers
with a series each, and one verdict. The verdict is the first rule that
hits, in a fixed order, and its limits are in `constants::statistics`.
Vapor being slowed on purpose is healthy, and the verdict names the cause.
The rules that see a fault come first, and each asks for enough numbers
itself. Behind them come the ones that say why there is nothing to judge:
the user paused Vapor, it ran for less than 2% of the range, or it began a
moment ago. With no run in the range at all the verdict says so before
these rules. Only a crash and a profile that waits for the user come before
that: a Vapor that crashes in its first minute has no time in which it ran.
What is open now, such as a profile that waits for the user, comes from the
status of the daemon and not from the rows.
A rule whose limit no measurement set yet is in `--full`, `--text`, and the
export, marked as not proved, and never gives the verdict.

**What a user shares.** `vapor stats --export` writes one JSON file, and
`--text` prints a short form. Both have a number in place of the id of a
profile, and name the model of the device, its system, the version of
Vapor, and the limits. Their types have no field for a free text, and a
test syncs files with a marked word in every name and finds it nowhere.
