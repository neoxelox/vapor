# State Schema and Migration Policy

## Scope

Durable queue/state schema rules for daemon persistence.

## Invariants

- At-least-once intent durability is non-negotiable.
- The schema version is explicit and persisted (`schema_meta`).
- A database the build cannot use is set aside, never deleted and
  never half-read.
- Only SQLite opens the file of a database. A process that closes one
  descriptor of a file loses every POSIX lock that it holds on it, also
  the locks of its other connection. A `vapor` command then takes
  itself for the last user and removes the write-ahead log, and what
  the daemon writes after that is lost with a crash.

## The file of the pause

`state/pause.json` holds what the user paused: `all`, and the ids of single
`profiles`. It is there from the first pause until a resume
(`core/daemon/src/kept_pause.rs`).

- The daemon reads it before its first tick, so nothing syncs against a pause.
- A pause holds in memory at once. When the file cannot be written, the answer
  of `vapor pause`, `pauseProblem` in the status, and Home of the Mac app say
  that it does not last, and the daemon tries again every 30 seconds. The same
  holds for a resume whose write fails.
- A file that cannot be read counts as a pause of everything until the user
  resumes: a wait can be undone, and a sync against the word of the user
  cannot. The daemon does not write over it before that.
- A profile that is removed leaves the file, with a daemon and without one. A
  profile that is disabled can be in it.
- `1.0.0-alpha.2` kept a pause in memory only. An update from it while sync is
  paused starts to sync.

## The file of the statistics

`state/statistics.sqlite` is no part of the state of sync. It holds what
Vapor counted about its own work (`data-flow.md` §Statistics), for every
profile, and losing it loses numbers and nothing else.

- Its version is `PRAGMA user_version`. An update has to keep the numbers
  (`AGENTS.md` §1.1), so a new version comes with the way from each older
  one. A damaged file, and one of a version that the build does not know,
  is renamed to `statistics.sqlite.old`, over an earlier one, with one
  INFO line, and the count begins again.
- It uses a write-ahead log, so a write does not wait for the disk, also
  not the last one of a daemon that ends. Two writes do: the first one into
  a new log, and one that finds more than 1 MB in the log. That one first
  moves the log into the file, on the thread of the statistics, and empties
  it. Vapor does that itself: each write opens the file anew, and then
  SQLite never begins the log again. The last write of a daemon moves
  nothing. A loss of power can cost the last counts and never the file. The
  log stays next to the file after each write. `1.0.0-alpha.2` used a
  rollback journal. The first write of a run changes such a file, and that
  version opens it afterwards too. A file that goes aside takes its log
  along.
- A full disk, a lock, or a permission error leaves the numbers in
  memory, within bounds, and the next write takes them. The log has one
  INFO line when that begins and one when it ends. The run state does not
  change.

## An update carries the database over

People sync real files with Vapor since `1.0.0-alpha.2`, whose schema is
18. From there on a schema change ships with its migration (`AGENTS.md`
§5; `docs/specs/2026-12-29-updates-keep-state.md`):

- The daemon migrates a database of an older version at its first start,
  after SQLite's page check and before it leases any work. All steps and
  the new version number are one transaction. A stop in the middle
  leaves the old database as it was, and the next start begins again.
- There is one step for each schema version (`Schema::SHIPPED` in
  `core/daemon/src/state_migrations.rs`), and an older database takes
  each step from its version on. A step changes what is there: a column,
  a word, the shape of a table. The tables and the indexes that are new
  are made after the last step. A step that was released never changes.
- A step that fails sets nothing aside. The profile says that its state
  database cannot be opened, and it is tried again.
- At its start the daemon also carries over the database of a profile that
  is switched off, and of one whose removal is not over. No runtime opens
  these.
- No command migrates. A `vapor` command of the new version can run while
  the daemon of the old one still uses the database, so it leaves the
  database as it is and says that it cannot read it. So a profile that a
  command removes before the first start of the new daemon goes with an
  older database that nothing read: a file that a stopped deletion took out
  of a cloud folder to compare stays in the comparing area of its trash.
- It keeps every row that still has a meaning: the sync index with the ids
  and the marks, the queue, the open questions and their answers, the
  adopted roots, and the place in the changes feed. A value that the new
  version needs and the old one did not have is marked as unknown, never
  guessed, and an unknown value is no evidence for a deletion.
- A copy of the old database stays next to the new one for 30 days, as
  `vapor.sqlite.schema-v<n>-<ms>`. SQLite writes it (`VACUUM INTO`), with
  what the write-ahead log holds, and it takes as much room as the
  database, 120 MB with 120 000 index rows. With that many rows, two steps
  took 0.5 s on a Mac with Apple silicon, the copy and the page check
  included; an open with no migration took 0.07 s. The transaction protects
  the state and the copy does not, so no room for the copy stops nothing:
  the log says that there is none.
- The daemon opens its socket after the databases are open. The
  supervisor gives a daemon that has not answered since its start 5
  minutes, so it does not take a migration for a hang
  (`docs/operations/macos/launchagent-policy.md`).

`core/daemon/tests/published/` holds what each published version stored:
its databases with work in hand and questions that wait, its other files,
and what the synced folders held. Two tests hold it against this build:

- `core/daemon/tests/published.rs` opens each database as the daemon
  does. It is red when a row or a value goes, and when the tables are not
  those of a new database, which is what a change with no step gives. It
  reads the settings, the trash, the statistics, and a removal that was
  not over too. The files of the supervisor and of the app have a test in
  their own packages.
- Scenario S329 of Tier E2E starts the real daemon on that state and lets
  it finish the work.

To change the schema: change the tables in `create_missing_tables`, raise
the version, and add the step from the version before. The files under
`tests/published/` never change. A step that gives a value another form
also changes what `published.rs` compares the row with.

## A database that cannot be carried over

A damaged database, and one that a newer version wrote, is set aside:

1. At each start the daemon opens the profile's database and runs
   SQLite's page check (`PRAGMA quick_check`).
2. A database of a newer schema version, and one from before
   `1.0.0-alpha.2`, is renamed next to itself to
   `vapor.sqlite.schema-v<n>-<ms>`. A file that is not a readable
   SQLite database, or that fails the page check, is renamed to
   `vapor.sqlite.corrupt-<ms>`. Both are logged with the two paths.
3. A fresh database of the current version takes its place.
4. The startup whole-scope reconcile rebuilds the sync index from the
   two trees. With no index row for a path nothing is deleted on either
   side (`data-flow.md` §Local to remote), so the rebuild only transfers
   and verifies. The cost is that a device that lost its index can bring
   back a file that was deleted on the other side while the index was
   gone.
5. Files that were set aside are removed after 30 days.

A transient failure (a full disk, a busy lock, a permission error)
never sets a healthy database aside: it is an ordinary startup failure,
and the crash-loop guard retries. The CLI opens the same database to
read it and reports a version mismatch as an error; only the daemon
sets a file aside.

A command that only reads (`vapor blocked`, `vapor decisions list` and
`show`, `vapor trash`, the check of a mirror in `vapor init`) opens the
database so that it cannot write it. So do the purge of the cloud
trashes and a profile removal, which read the database of a profile
outside its runtime. Before its first read the connection sets
`query_only`, so SQLite refuses every statement that writes, and it
never moves a log with content into the database. It takes no lock that
a write waits for: it does not wait for the daemon and does not hold it
up. After a daemon that ended or was killed, it reads what the daemon
committed last, from the write-ahead log. When the log is empty, the connection
ends as any connection does, so a read leaves no file that a plain
connection would not leave: SQLite removes an empty log at the last
close, and the SQLite of macOS keeps it after every close. When the log
has content, the read leaves it as it is and can leave a
`-shm` next to it. The daemon takes them over at its next start, and a
profile removal and `vapor uninstall` remove them with the database. A
rollback journal next to the database means that a write is in progress,
as for the first write of a new database before the daemon sets the WAL
mode, or that a write stopped in the middle. The command does not read
that database, because its first read would replay the journal of a
stopped write. It says to try again: the daemon takes a stopped write
back at its next start. The open flags are read-write: the SQLite of
macOS refuses a read-only open of a database in WAL mode whose `-wal`
file is gone.

## Current schema

- Current durable DB schema version is `18`. It has no tombstone table: a deletion is decided from `sync_index` alone.
- `queue_intents` stores pending and leased work, a lease-priority rank, the count of failed tries (`attempt_count`) and the count of waits of the planner (`wait_count`), next-available time, last error text, an optional remote path for a download whose cloud object does not live at the local path's mirror (`remote_path_text`), and an `approved` flag set on a row that carries out an answer of the user.
- `pending_decisions` stores the questions the daemon parked (`data-flow.md` §Decisions): kind, scope, optional path, question, options, JSON evidence, and the created / resolved / applied timestamps with the chosen answer. A decision is open while `resolved_at_ms` is null and applied once `applied_at_ms` is set.
- `sync_index` records, per synced path, the content hash, size, the local mtime and the remote mtime observed when the transfer completed, and the op-id of the last writer; the reconcile walk's quick check on either side reads it. Each row also holds its path with every name folded (`fold_key`, indexed), so one seek finds the rows that a path has under another spelling of its name. A row whose path an ignore rule hides, or a mounted disk covers, is marked (`hidden_since_ms`, and `hidden_by_rule` when a rule did it). It still says what the last sync held, so an edit under the rule is this device's change when the rule goes. It is no evidence for a deletion on this device, so a file removed under the rule comes back. Under a rule it is no evidence for a deletion in the cloud either. A transfer that writes the row, or a walk that finds the file on both sides with no rule on it, takes the mark off. A walk that finds the file here only removes a row that a rule marked, and takes the mark of a disk off. A row of a name that the scan of one folder found on neither side has the mark too, with the value 2 in `hidden_by_rule`: it is no evidence for its own path, and it still tells the cloud object of its id (`data-flow.md` §A name or a place that the cloud changed). A row also holds the id that the provider has for the cloud object of the file (`remote_id`, indexed), when the provider has ids. The engine never reads an id: it compares two for equality, to know which synced file a cloud entry under another path is. The id is written when a transfer of the file ends and when a scan lists the file, it moves with the row, and an id names one row. `displaced_id` is the id of the object that the file synced with, from the moment when another object has the path until the two sides are compared; when it is the id of the row itself, that object is alive with no path (`data-flow.md` §Two objects of one name in the cloud).
- `index_folders` holds each folder that rows of `sync_index` are in, in the spelling of those rows, with every name folded (`fold_key`, indexed). A new row puts its folder and the folders above it in the table, and a folder that moves takes the folders under it along. The look for another spelling of a folder seeks the folded name here, then the first row under each other spelling: two seeks, where it read every row under the folder before. A folder whose rows all left stays until such a look finds it empty and removes it.
- `sync_index.local_number` is the number of the local file (on Linux with the time when the file was made), from the same look as the mtime. The number is empty where the volume keeps none (FAT32, exFAT, a network share, Windows), and an empty one says nothing (`data-flow.md` §Another file with the same size and time).
- `sync_index.local_changed_at_ns` is the time of the last change of the local file, in nanoseconds, from the same look. It shows a write that kept the size and the mtime, because no program can set it back. It is empty like the number, and also on HFS+, which counts whole seconds. 0 stands for a time that nobody knows, of a file whose content was not on this disk when it synced. A negative number is the time of a file that a scan took as it is after the restore of a disk: it shows a later write as any other one does, and it is no word that the file is as it synced, because nobody compared it. The scan of a restored disk takes it off with the numbers. Version 17 came with this column: a row of version 16 cannot say which time its file had when it synced, so the database of version 16 is set aside like any other one, and the first scan rebuilds the index.
- `sync_folders` holds one row for each synced folder: its local path, the id at the provider (empty where the cloud has no ids), and what tells the folder of this device from another one that takes its path (`folder_here`: its number on the volume, on Linux with the time when it was made; empty where the volume keeps no such number; `data-flow.md` §A name or a place that the cloud changed). `another_since_ms` is the time when another folder took the path, empty once no row under it is older. The sync index has no other row for a folder. A row is written when a scan compares a folder that is on both sides and when a transfer goes through it, moves with the folder, and goes with the rows under it. At a start the ids of both tables go back to the provider (`Provider::restore_remote_ids`).
- `name_carries` holds one row for each name of this device that still has to go to the cloud as one move of the cloud object: the path on this device, the path that the index rows are under, and the path that mirrors the place of the cloud object (`data-flow.md` §A name or a place that the cloud changed). The executor makes the move and removes the row.
- Two partial indexes, `idx_sync_index_conflict_copy` and `idx_queue_intents_conflict_copy`, hold only the rows whose path carries the conflict-copy marker (`~conflict-`). The unresolved-conflict count in `vapor status` reads them (the machine grammar of the name is checked in Rust on the handful of candidates), so the count costs the same on a hundred-thousand-row index as on an empty one. A third partial index, `idx_queue_intents_deletions`, holds the queued deletions only: the upload gate reads the newest of them for the old name of a folder that this device moved, and reads nothing when no deletion is queued. A fourth one, `idx_queue_intents_answer_deletions`, holds by path the queued deletions that an answer of the user ordered: the end of such a deletion asks it whether another one is left under the name, and passes over none of the uploads that wait there. Indexes are created with `IF NOT EXISTS` on every open, so they need no schema version of their own.
- `name_aliases` records which cloud object a local conflict copy stands in for when two cloud names fold to one local name (case, Unicode normalization); the executor, the reconcile walk, and the changes feed resolve through it, and a delete on either side releases the row.
- Lease order is `(priority_rank, available_at_ms, id)`: reconcile control intents first (leasing one is cheap and the startup barrier depends on it), fresh file intents next ranked by the path's debounce class (key config before code before lockfile noise), and reconcile-walk backlog last; a whole-scope reconcile of a large tree can never starve a file the user just edited. Coalescing a fresh enqueue onto an existing pending backlog row promotes the row's rank.
- `failed_intents` stores durable terminal failures so auth/permanent outcomes leave the active queue without losing diagnostics. A path has one row, its newest failure. The row ends when a file syncs at the path (a transfer, a removal, or a move carried to the other side, which also ends the row of the old name), in the write that records that sync. An intent that ends proves nothing, because it can end with no work. The row also ends at the end of a whole-scope scan that began after the failure, compared the path on both sides, and queued nothing for it or for a folder above it; no event of the path or of such a folder may wait in memory then, and a rename keeps its row while `name_carries` owes the move. A scan that stops before its end, or that cannot list a folder, ends no row in that folder. `idx_failed_intents_path` finds the rows of a path in one seek.
- `state_entries` stores small daemon state values: resume markers, recovery metadata, how far the first sync of the profile is (`first_sync`: `open`, then `scanned` at the end of its whole scan, then `ended` when nothing waits; a database of `1.0.0-alpha.2` has none, and with rows in its index it gets `not-known` until a look at the files that never synced says `open` or `ended`), a no to full speed for that first sync (`first_sync.usual_pace`, gone with it: `this`, or `next` when the index still has the files of other folders), the provider changes cursor, the adopted root identities (`root_identity.local`, `root_identity.cloud`) with the place of each adopted root (`root_identity.local_path`: the local root with its links resolved; `root_identity.cloud_path`: the provider on the first line, then the cloud folder path), how the disk of the local root takes names (`root_identity.local_names`: `joined` or `apart` for names that differ in capitals, then the type of the file system, and `-` for a word that the disk did not say; a change drops the sync index), the same of the disk of a cloud folder (`root_identity.cloud_names`), what gave the files the numbers that the index holds (`root_identity.local_numbers`: the number of the local root, on Linux with the time when it was made, and a digest of the mark of its volume; a change takes the numbers off all rows in one write), the cloud place where the profile is about to make a folder, with the identity of that folder once a try learned it (`root_identity.cloud_pending`), each cloud folder on a disk that the profile left and where a file of a stopped deletion can still wait (`root_identity.cloud_left.<hash of the identity>`: the identity on the first line, then the path; gone after a look that finds nothing left there, and 30 days after the change at the latest), and the local folder that a `recreate` answer makes, with the answer and the id of its marker (`root_identity.local_pending`, both in `data-flow.md` §Root identity), the acknowledged one-way mode (`one_way.acknowledged`), the folder that it copied from when the user confirmed it (`one_way.confirmed_source`: the mirror, then what tells the folder, or that no file in it synced, or what the question said about the folder and then what tells it; gone at the first contact), the mirror whose question gives a reason, with that reason (`one_way.asks_again`), and the `reconcile.merge_without_deletions` flag that a `reattach` or `recreate` answer, and a first contact with a new cloud folder, set for the next whole-scope reconcile. The three place keys came with no new schema version: a database that has an identity and no place reads as a root that is still where it was adopted, and the first check that finds the adopted identity writes the place. It holds the uploads into a cloud object whose answer never came in the same form, under `upload.unanswered.<hash of the id>`: the last 16 uploads, each with its op-id, the content hash, and the time when it was recorded (`data-flow.md` §Conflict handling, "A save of this device that the cloud makes late"). An upload whose answer said that the object had another name by then stays there too, with its content hash as `landed_elsewhere`, the path where the user saved the file as `saved_at`, and, once the object went and the file goes up again, the path that it has then as `back_from` (`data-flow.md` §Another file gets the name of a save that waits). An entry that would be too long with the two paths goes without them. It also holds the work a provider still owes after a write, one entry for each record under `provider.follow_up.<provider>.<hash of the record>` (`provider-onboarding.md`, the follow-up row of the contract): text that only the provider reads, written in the tick that writes the sync index row of the transfer, handed back to the provider when the profile starts, and removed when the provider reports the end of the work, or when the profile adopts a cloud folder of another provider. A profile stores at most 10 000 of them, each at most 4 096 bytes. A database that is set aside takes its records with it, so the work of those records is not done. The migration of an update keeps them. On Google Drive that work is the check for a version that an upload replaced unseen (`data-flow.md` §The check after a Google Drive overwrite). A version that a waiting check would have kept is then only in the version history of the file in Google Drive. It holds the moves of a file whose outcome is not known, one entry for each cloud object under `move.unrecorded.<hash of the id>`: a JSON object with the id and the last 4 moves, each with its op-id, the local path of the file that had the object, and the one of the file that asked. An entry is written in the tick that sends a `two-way` move, and a move leaves it when its outcome is known (`docs/architecture/data-flow.md`, §A name or a place that the cloud changed). The removals of files with no known outcome have such entries too, under `removal.unrecorded.<hash of the id>`: the id and the op-id of the last 4 requests, and for one that is out also what the look saw: the cloud path, the size, the hash, and whether it is a folder (same document and section). An entry of both kinds with no known outcome ends when a listing that is 24 hours younger shows the object where its row is, and no path of the request has queued work or a row that names no object. Each request has its own time and says whether it is still out. One that is out does not end this way. Its time is the end of its job, or the next start. The record of a folder ends with its job. An entry whose object no row names goes with the first new one of its kind after 30 days, when no path of it has such work or such a row. And it holds the uploads of a local path whose outcome no index row records yet, one entry for each path under `upload.unrecorded.<hash of the path>`: the path, then the op-id, the content hash, and the time when it was recorded of each of the last 4 uploads sent for it, written in the tick that sends a `two-way` upload and removed with the next outcome that the executor records for the path (a transfer, a deletion, a conflict), and with the sync index when the profile takes another folder. An upload whose file changed while it was read takes its own line out, since it landed nothing. The hash in the key is of the path as the sync index spells it, and the record lives next to the row of that path: each removal of index rows removes the records at the same paths in the same write (a removal of the rows older than a time, only the records older than it whose path has no queued work, because an upload that is out can land after that time), the mark of a path that an ignore rule hides removes the records at and under it, and a row that moves to another path takes its record along with its times. A folder that moves takes the records of the paths under it, those with no row too, and a row that a move replaces takes its record away. The record is what proves that a cloud object holds an upload of this install whose outcome a stop left unrecorded, for a save that follows and for a deletion of the file (`data-flow.md` §Conflict handling). An entry older than the index row of its path proves nothing, so one that outlived its upload is harmless, and the next outcome of the path removes it. An entry with no row of its path is the first upload of a new file: a row never leaves without its record, and the reconcile walk removes the record of a name that neither side holds, as it removes such a row. A database that is set aside takes the records with it, and a save that follows such an upload keeps both versions.
- `attempt_count` semantics: incremented only by `schedule_retry` when a retryable failure is recorded; `lease_ready_batch` does NOT increment it. The cap `MAX_ATTEMPT_COUNT` is enforced at write time so callers must finalize a terminal failure rather than letting the counter overflow.
- Startup recovery must move any leased rows back to pending so interrupted work replays with at-least-once semantics. Leases older than `LEASE_TIMEOUT_MILLIS` (15 minutes) are recovered with `attempt_count` reset to `0` and a recovery diagnostic recorded; younger leases keep their `attempt_count` so retry budgets remain meaningful across short crashes.
- Retry scheduling updates `available_at_ms`, `last_error`, increments `attempt_count`, and persists the longest observed retry slowdown marker so backoff survives restarts.
- Runtime restart recovery adds a conservative whole-scope `ReconcileSubtree` intent at startup so any volatile pre-DB loss is reconstructed before ordinary replay continues. A scan that the user asks for in a daemon that runs holds no other work, and neither does the scan of a start that finds the mark of a stop in order (`state_entries`, key `runtime.clean_stop`). The startup reconstruction barrier auto-clears after `STARTUP_RECONSTRUCTION_BARRIER_DEADLINE_MILLIS` (60 seconds) so non-reconcile work cannot starve if the startup reconcile keeps deferring.
- Persisted timestamps are bounded by `MAX_TIMESTAMP_MILLIS` and validated on both write and read; the `u128 → i64` conversion uses checked `try_from` so a far-future wall-clock value fails the write rather than silently truncating.
- Durable diagnostic/state reads reject oversized attempt counters, out-of-range timestamps, and oversized state values, while persisted error text is redacted (covering the expanded auth/secret marker set documented in `docs/operations/runtime-logging-and-localization.md`) and length-bounded before storage.

## What a person sees

- The daemon log names a database that was carried over, with the two
  versions, the time that it took, and the path of the copy (`vapor
  logs`).
- It names a database that was set aside, with both paths: an ERROR line
  for a damaged file, an INFO line for another schema version.
- `vapor status` shows the whole-scope reconcile that follows.
- To look inside a copy: `sqlite3 -readonly <path>`. The `vapor-debug`
  skill has the queries.
