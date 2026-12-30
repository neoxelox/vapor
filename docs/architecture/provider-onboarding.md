# Provider Onboarding

How to add a new cloud backend to Vapor. The provider system is
a trait boundary in `core/providers`; the engine never sees a concrete
provider type, so onboarding is additive, no engine changes, no
per-provider `#[cfg]`s, no schema changes.

Reference implementations:

- `core/providers/src/filesystem/`: the canonical local reference
  provider (also the E2E harness backend).
- `core/providers/src/gdrive/`: the first real cloud provider
  (HTTP-based, OAuth, resumable uploads, changes feed).

## The contract you are implementing

`core/providers/src/lib.rs::Provider`:

| Method | Contract |
| ------ | -------- |
| `name()` | Stable identifier; also the `provider` config value. |
| `capabilities()` | Honest `ProviderCapabilities` flags (see below). |
| `content_hash_algorithm()` | The hash the backend can serve cheaply (`Sha256` default, `Md5` for Drive-style metadata hashes). The engine hashes local files with the same algorithm so comparisons are meaningful. |
| `ensure_cloud_root()` | Resolve-or-create the configured cloud root, and work in it. The engine calls it for a first contact, a place that the user set, and the answer `recreate`, and never for a `pull-only` profile: that one adopts a folder that `root_identity()` found, or waits. Required, no silent-Ok default: a failure blocks sync with an actionable error. |
| `take_cloud_root()` | Work in the folder that is at the cloud root path, and never make one: `NotFound` when no folder is there. The engine calls it for a root that the profile adopted, which the user may have removed since the last read; a folder made then would stand, empty, where the user removed the root. Required, with no default. The engine gives the adopted identity, and the provider takes the folder only when it carries that identity; with none (a root known by its place alone) it takes the folder at the path. A folder with another identity is not taken, and the provider keeps the root that it works in, so a call in flight writes nothing in that folder. Returns the identity of the folder at the path, as `root_identity()` gives it, from the same read: the engine compares that one, because a second read of the path could find another folder. The filesystem provider resolves the path, makes nothing, and reads the marker of the folder there; Google Drive walks the path as `ensure_cloud_root` does, ends with `NotFound` at the first folder that is missing, and returns the id of the folder. |
| `take_cloud_root_on()` | `take_cloud_root()` with how the disk of the root takes names (`DiskNames`: whether it joins capitals, and the type of its file system). A copy of a cloud folder carries its identity to another disk, where one file of two can be missing. A backend whose cloud is a folder on a disk refuses a take on a disk that differs, and from then on each call that finds such a disk, with `CloudRootUnavailable`. A disk that does not answer fails the call for now. The engine reads the names through `root_on_this_device()`, on a worker. The default calls `take_cloud_root()`, which is right for each other backend. |
| `same_cloud_place()` | Whether two cloud root paths name one folder, also when it is missing. The engine asks on a worker whenever the configured path differs as text from the one of the adopted root: another spelling of the adopted root is that root, so a missing one is waited for and never made at a "new" place. Never makes a folder. The filesystem provider follows each link of each path, a link whose target is missing too, applies `..` as making the folders would, and compares the deepest folder that exists and the names below it by the case rule of its volume. The default compares the paths, which is right for a backend whose folder has one spelling. Google Drive keeps the default: the engine gives each Drive path a slash in front before it compares, and a slash at the end or a doubled one does not count, so a Drive folder has one spelling. |
| `root_merge()` | Whether the adopted cloud root goes into the other folder that the root path names now (`RootMerge::None`, `UnderWay`, `Done`). The probe of the cloud root asks it on a worker before it asks the user `root-replaced`. A backend where two folders can have one name in one folder can see two devices make the same new cloud root at the same moment: the device of the folder made later moves what it put there into the folder made first, and puts its own folder in the trash. With no `may_act` it moves nothing out of the adopted root, and puts neither it nor a folder that holds it in the trash. The engine passes `may_act` when the profile holds for the merge and no work of the profile runs. `UnderWay` holds the profile with no question, and the backend bounds it: while the cloud answers, it turns into `Done` or `None` within a time that the backend states (Google Drive: 20 minutes from the walk that made the folders). A step that fails is an error, as for any other call. `Done` has the engine take the folder at the path; `None` asks the user. The state in the cloud is the record, so the answer holds after a restart. The default answers `None`, which is right for a backend whose folder holds one object under a name. |
| `root_identity()` / `adopt_root()` | The cloud root's stable identity, so a re-created or swapped folder at the same path is told apart from the adopted one (`data-flow.md` §Root identity). `root_identity` never creates the root: `NotFound` when missing, `Ok(None)` for a backend without an identity. A cloud folder on a disk can be a link: every call follows it, and one whose target is gone is missing. `adopt_root` writes whatever marker the backend needs (the filesystem provider's `.vapor-root`) and returns the identity; Drive-style backends answer with the folder id for both. |
| `enumerate()` / `stat()` / `content_hash()` | Read-side used by reconcile walks; `enumerate` is non-recursive so walks stay slice-interruptible. A walk asks for the listings of several folders at one time, each on a thread of its own, so a listing must be safe next to other listings and next to transfers. An entry carries the id that the backend has for the object (`RemoteEntry::id`), when it has ids: see "Object ids" below. The class of a listing error decides what the walk does (`data-flow.md` §A cloud folder that cannot be listed): `NotFound` reads as a folder that the cloud removed; a fault of the folder, or one network fault, sets the folder aside and the walk goes on; a second network fault in a row, a rate limit, and `StoreUnavailable` stop the walk until its retry. Never answer a listing that failed with an empty one. An entry that is no object of the cloud folder is none for every call: at a link, a pipe, a socket, or a device, the filesystem provider lists nothing, `stat` answers `None`, and `content_hash` and `begin_download` answer `NotFound`, with nothing opened. |
| `enumerate_pages()` | The entries of `enumerate` page by page, for a caller that looks for one entry and can stop: the look for one file that syncs in the folder that a mirror copies from. Every entry is in some page. No order is promised, of the pages or in one. A page can be empty and not be the last, an empty directory can give no page, and a name that the store holds two times can come two times. The caller stops with `false`, and the backend then sends no more requests; the call returns whether nothing was left to read. An error can come after a page. The default gives one page, which is right for a backend that reads a directory at once; Google Drive gives each page of 1 000 entries. |
| `look_for_removal()` / `restore_hidden()` | The `stat` of a caller that acts on "no object": the removal of a file on this device that the cloud no longer shows, and an upload that would make a new object where the sync index has one. A backend can hide an object that no one removed, under folders that are all there; it answers `RemovalLook::Hidden` with the object, and acting on its absence would delete what no one deleted. The look asks for the live object as `stat` does. The caller gives the id of the object that the index has at the path. A backend that can hold two objects of one name asks where that one is before it answers `Absent`: alive with a path that stands for another object is `RemovalLook::Shadowed`, and no file here goes for it (`data-flow.md` §Two objects of one name in the cloud). `is_shadowed` asks the same for one id, when another file is at the path. An answer that fails is an error and never `Absent`. `restore_hidden` brings back the object and gives it as `stat` gives it now. It fails as `Transient` when the object is gone for good since the look, or when its way back would bring back what a person removed; the next look decides. The engine calls it in `two-way` and `push-only`; a `pull-only` profile never writes the cloud, so it counts the object as there and leaves it hidden. The defaults hide nothing: the look answers as `stat`, and `restore_hidden` is refused. Drive answers `Hidden` for an entry in its trash with no request of its own (`explicitlyTrashed: false`) under live folders: its look walks the path from the top, and at the first name with no live entry it asks for an entry of that name in the trash (every page) and goes on through one that no one put there. The query takes only an entry that a live lookup would take: the exact name, no Google-native file, a folder for a name above the last one, and the entry that Drive made first. An entry that went by a request of its own, or no entry, ends the look as `Absent`. While a folder of this device joins the folder of its name (§Conflict handling in `data-flow.md`, "Two folders"), the look fails as `Transient`. Drive's restore takes a file out of the trash, and never a marked folder: Drive brings a folder back with every entry in it, also with the entries that a person put in the trash (§What Drive says of a folder in the trash, first row). The look costs one query more for a path that the cloud shows no more. A note spares that query: the provider notes that each entry of a name in a folder went by a request of its own. A look writes one that stands for 60 seconds, and the changes feed writes one, which one look uses, for each object of a path that a person put in the trash. A change of the name in the folder ends a note, and every note ends at a new start of the feed, at a cursor that Drive refuses, at a change of the cloud root, and at 20 000 notes. A note saves only the query for the trash: each look asks for the live entry first. `core/providers/README.md` gives the one sequence in which a note of the feed answers `Absent` for a name whose other entry is hidden. |
| `enumerate_with_unsyncable()` | The listing the walk asks for: the entries of `enumerate`, the names in the directory that cannot be a sync path (a `/` in a Drive name, a backslash), and the names that more than one object has. Each comes with the key of the object, as in `remove_unlisted()`. Such a name is no entry and never syncs; the engine asks the user about it for as long as a listing reports it, and `rename_objects()` gives it another one. A backend that leaves a name out of `enumerate` reports it here at every listing. The default reports none. |
| `enumerate_with_left_out()` | The listing a walk of the engine asks for: the listing of `enumerate_with_unsyncable`, and with it what the backend left out of that same listing (`LeftOut`). A name that the backend leaves out of sync for now (`leaves_out`, the row below) is no entry, and it is not a name that is gone. So the listing names it apart, in `LeftOut::names`: the engine compares nothing at or under it, on either side, and its index rows stay. A directory that holds two names that differ in case only as one name says so in `LeftOut::folds_names`: the engine then takes the other spelling of a left-out name on a device for the same name. A listing of a directory that the backend leaves out itself holds no entry and says so in `LeftOut::directory`. It is not an error, which would fail the scan, and not `NotFound`, which the walk reads as an empty folder. The two parts are one answer from one look at the directory: a second call could miss a name that left the first one. The default leaves nothing out. |
| `leaves_out()` | Whether the backend leaves a path out of sync at this moment, with everything under it. The engine asks before it plans an intent for the path, on its tick thread, and ends the intent with no action: the call makes no request and reads no file and no folder. The two answers do not weigh the same. A "no" that is a moment old is safe, when the call that then reaches the backend refuses the path as `Transient`. A "yes" has to be true now, or an intent ends for a path that syncs. A call that finds no object at a path looks again whether the path is left out before it answers "no such object", which is what the engine applies a deletion on. The filesystem provider leaves out a path at or under a folder of the cloud folder that a disk is mounted at, from the mounts of the host (`MountTable` in `platform-abstractions.md`): what the disk holds is no object, and what it hides is there again when the disk leaves. The default leaves nothing out. |
| `leaves_out_under()` | What the backend leaves out at a folder or under it, at any depth: `LeftOutUnder::Nothing`, `Something`, or `NotKnown`. The engine asks before a `pull-only` mirror removes the folder of this device as a whole, and waits while the answer is not `Nothing`: the files of this device under a name that the backend leaves out are out of sync, not extra. The walk asks too before it queues the removal of a cloud folder as a folder: a folder that holds what the backend leaves out cannot leave the cloud, so each file in it is judged alone, and the listing for a folder removal does not name it. Same thread and same limits as `leaves_out`, and the answer is of that moment, never an older one. A backend that cannot read what it answers from answers `NotKnown`: a removal waits as for `Something`, and the walk asks the user no question about the name and walks its folder again later. The default leaves nothing out. |
| `knows_the_folder_of()` | Whether a new file at a path goes into a folder that the backend knows. `true` by default. On Google Drive an upload into any other folder looks for the folder first, and makes it when there is none, and the next uploads into it would wait for that. The engine asks before it sends an upload, and lets the files of other folders go first (`data-flow.md`, "Small transfers"). It runs on the tick thread, so it sends no request. |
| `begin_upload()` / `begin_download()` | Return a `TransferSession` that moves a bounded byte budget per `step()`. The session names its own step size (`step_bytes`, the chunk the backend wants) and, when it knows, what is left to move (`remaining_bytes`); the engine grants each step from the bandwidth bucket and never asks for more than is left. A job that moves more than the session said was left when the job began fails as transient, so a session whose size went stale cannot run on. A backend whose objects a program can write while they are read (a folder on a disk) moves the version it began with, and lands nothing when the object is another version at its end: the filesystem provider compares the size and the modification time. A download makes the file at `DownloadRequest::destination` only, and never a folder on this device: the engine made the folder when its check let it, and the user can have renamed it since (`data-flow.md` §A name or a place that this device changed, "A download into the folder"). A destination whose folder is absent fails through `ProviderError::download_write`, which the engine reads as a plan to make again. An upload makes the folders that its path lacks, with one exception: `UploadRequest::folder_known` names a folder above the file that the engine knows to have been in the cloud. When nothing is at that path, another device can have given the folder another name, so the backend makes nothing and fails with `FolderGone` (`data-flow.md` §A name or a place that the cloud changed, "Work under the folder"). It finds that out on the way that it looks for the folders anyway, with no request of its own. A backend that stages the upload in the folder by its path looks at that folder at each step too, and ends with the same error when the folder left; one that names the parent by an id lands the object in the renamed folder. A backend that takes a write for an object in its trash, or in a folder there, asks after the commit whether the object is live: a success that nobody sees would let the removal take the file on this device too. Such a write did not land. It fails with `FolderGone` when a folder above the object left and the engine named one as known, with `PreconditionFailed` when an object under `HashEquals` or `SameObject` left, and else with a transient error. With no answer to that question the outcome of the write is unknown, and the upload fails as transient. Uploads take a `RemotePrecondition` guard (keep-both safety), and every backend must honour it: `HashEquals` and `Absent` are part of the contract, not a capability. A backend that cannot make the check of `HashEquals` and the write one step must find a version that the write replaced without having compared it, and keep it next to the file as a copy named with `vapor_shared::conflict::copy_name` and `constants::conflict::REPLACED_VERSION` (`data-flow.md` §Conflict handling): the filesystem provider exchanges the two files, Google Drive reads the stored versions after the upload. A check that runs after the upload is a follow-up (the row below), so a stop of the daemon does not lose it. An upload names the hash that the engine planned to send (`UploadRequest::planned_hash`, in the algorithm of the backend), and a backend commits only bytes with that hash. It hashes what it sends, each byte one time, and compares before the step that commits. Bytes with another hash land nothing, leave the object and its tag as they were, and fail with `SourceChanged`. A backend that sends a file in parts keeps a part that the store did not take in memory, and does not read it from the file again: what the store holds must be what was hashed. The completed `TransferOutcome` carries the hash and the size of what the backend holds, which are the checksum and the size that the store reports when it reports them, and the remote object's mtime as the backend reports it after the transfer (`remote_modified_at`); the sync index records that mtime so the reconcile walk can tell a same-size remote edit from an untouched object, so report it whenever the backend has one. The guard of an upload is a `RemotePrecondition`: no guard, nothing at the name, a content hash, or `SameObject`, which is an id and a content hash. The engine asks for `SameObject` in `two-way` when its last look at the name gave an id for the file. A backend with ids for files compares both at the begin, and goes by that id from there on: right before the commit it reads the content of that object again, whatever its name is by then. Another object with the same content fails with `PreconditionFailed`, because it can be a file that another device put there. A backend that gives a file no id, such as a cloud folder on a disk, never gets that guard. |
| `delete()` | Removes the object at a path: a file, or a folder that holds nothing. Recoverable where the backend can: Drive moves the object to its trash, and the filesystem provider moves it to the trash of the cloud root. An absent path is `NotFound`, which the engine reads as done. The call takes the object as the caller last read it (`seen`, the entry of a `stat`), and the backend removes that object and no other. A writer can replace the object between the read and the call, so a look before the removal proves nothing. The backend takes the object out of its name first, compares what it took with `seen`, and puts back an object that is another one or holds other content. It then answers `DeleteOutcome::NotAsSeen`, with the object at its path and nothing removed, and the engine reads the path again before it decides. The filesystem provider renames the file into an entry of its own in the comparing area of the trash of the cloud root (`.vapor/cloud-trash/comparing/<install>/<profile>/`), which no reader of the trash sees, and compares the size and the modification time, which is the comparison the engine makes everywhere else. The file that was seen then moves into a day of the trash by a second rename. A symbolic link or a special file at the name is not the file or the folder that the caller saw: it stays, and the answer is `NotAsSeen`. When another object has the name at the way back, the object that was taken out comes back as a `~conflict-replaced-<ms>` copy next to the name: nothing is replaced. The filesystem provider makes the copy with a rename that replaces no file. Drive sends the new name in the request that takes the object out of its trash, so its folder never holds two live objects under one name. Drive moves the object to its trash, reads the id, the size, and the hash from the answer of that request, and takes the object back out when they differ. A folder that was seen goes only while a listing of that moment shows no entry in it. A folder that holds only objects that no listing shows (a Google Docs file, a shortcut, a name that cannot be a sync path) stays with them, because no deletion compared them. The answer is `DeleteOutcome::KeptFor` with each object: its key, its name, and its modification time. The key is the id where the backend has ids, and the bytes of the name as hex on the filesystem provider. The filesystem provider removes an empty directory in one call that fails on a directory with an entry. Drive takes a folder with all that it holds, and it brings a folder back from its trash with every entry in it, also with the entries that a deletion removed before ("What Drive says of a folder in the trash", below). So the Drive provider never takes a folder out and puts it back. It first lists what the folder holds outside the trash, and sends nothing when the listing shows an entry. After the request it lists the folder again: an entry that the engine removed before carries `explicitlyTrashed`, and any other entry came in between the first listing and the request. Such an entry moves into a folder of the same name that is not in the trash, made when the path has none. The answer is then `NotAsSeen` when a listing shows one of the entries that moved, and `KeptFor` when none does. The request that moves it sends `trashed: false`, so the entry is out of the trash with that request. The folder that went stays in the trash. The provider lists the folder one time after the request: an entry that another writer adds after that listing stays in the trash of Drive with the folder. When the entry cannot move, the folder comes back with all its entries, because keeping data wins over the deletions that come back with it. When the second listing fails, the folder stays in the trash on the first one. That costs two requests more for a folder, and one for each 1 000 entries of it. With `seen: None` the path goes whatever it holds, the objects that no listing shows included: that is the removal of a mirror, whose source of truth does not hold the path. Drive takes the folder into its trash with all that it holds. A backend that removes no folder with what is in it answers `NotAsSeen` for a folder with an entry that a listing shows, and the caller removes the entries first. The filesystem provider moves each object that no listing shows into the trash of the cloud root, with the bytes of its name as they are, and then removes the folder. A new backend with a conditional delete (an `If-Match` on a version) uses it; one without takes the object out and compares, as these two do. The object is in a trash while it is compared. So a call with `seen` reports a follow-up record before it takes anything out (`take_follow_up_changes`), and ends the record when the comparison ends. A lost answer, a way back that fails, or a stop between the two steps leaves the record open, and a changes poll ends the comparison: of the same daemon, or of the next start, which gets the record back (`data-flow.md` §The end of a compared deletion). The filesystem provider also puts back, at the first changes poll of a run, each entry of its comparing area that an earlier run of the same install and profile left and that no record names. A call with `seen: None` leaves no record. The filesystem provider keeps a file that nobody compared in the trash of the cloud root also when the trash is off. |
| `root_ancestry()` | The identities of the folders on the way to the cloud root, the root last, as the last `root_identity`, `ensure_cloud_root`, or `take_cloud_root` found them. The call reads memory only. The daemon compares them between two profiles that share a local folder: when the root of one is in the list of the other, the two cloud folders are one folder or one is inside the other, and the later profile is held. A backend whose root is a path on a disk returns none: its paths say where it is. |
| `files_waiting_for_writer()` | The files of the cloud root that the feed holds back at this moment because they still change, each for longer than the longest quiet window of the engine (`MAX_DEBOUNCE_WINDOW_MILLIS`). `vapor status` counts them next to the files of this device: such a file has no queue row, and one whose writer never pauses never comes down. The engine leaves out the paths that it would not sync, and asks only while it polls the feed. It calls this on its tick thread, so it reads memory only and takes no lock that a read of a file is made under; a list that the feed stores at the end of each poll is as old as that poll, which is fine. The filesystem provider lists the files that its feed lets settle. The default lists none, which is right for a backend whose feed reports only a version that its writer finished. |
| `request_counts()` | The requests that the provider sent to its cloud since it was made, by kind (`constants::request_kind`), with how many of them the cloud refused for its rate limit or its quota and how many failed otherwise. `vapor status --json` shows them in the row of the profile. It is read on the tick thread, so it reads memory only: count with atomics where the request is sent. The Google Drive provider counts in the one path that sends its authenticated requests; a refresh of the sign-in goes to Google's sign-in and is no request to Drive. The default counts none, which is right for a backend whose calls are no requests to a cloud. |
| `rate_limit_moments()` | The moments in which the account refused a request for its rate limit or its quota, since the daemon started, from every provider of the process that signs in to that account. The refusals of all jobs that were under way at the first one are one moment. The engine calls `a_job_begins()` on the thread of a job before its first request: take the count along there, and count a moment only for a job that began after the last one did. A request on a thread with no job is its own job. The engine reads it on the tick thread for the lanes of `paced_small_lanes`, so it reads memory only. The count never goes down. Two profiles on one account share one count, because the cloud counts the requests of the account and not of the profile. The Google Drive provider reads the account of the sign-in (`about.permissionId`) one time, at a check of the cloud root on a worker, and keeps it in memory only: never in a log, a status, or a report. Until it knows the account, and when that read fails, the provider counts its own moments, and it reads the account again at the next check of the root. A new sign-in and a sign-out can change the account, so the provider then counts alone again, from the count that it reported, until the next check of the root. The default counts none. |
| `set_deleted_retention()` | For a backend with no trash of its own that keeps one for Vapor. The engine passes the `trash` settings of the user at the start of a profile and when they change: how long a deleted file stays, or `None` for a deletion that is for good. The filesystem provider keeps a deleted file under `.vapor/cloud-trash/<UTC day>/<path>` in the cloud root and never replaces a file there: a file whose place under the day is taken keeps its path under a folder of its own in that day (`~<time>-<n>`). A trash that cannot be made fails the deletion, and the file stays. `.vapor` is an internal name, so no listing and no feed shows the trash. The default does nothing: it is for a backend with a trash of its own. |
| `purge_trash()` | For a backend that keeps a trash for Vapor. The engine calls it on a worker for each profile with a runtime, at the start and each `trash::PURGE_INTERVAL_SECONDS`, also for a paused profile, and the backend removes what is past the retention that `set_deleted_retention` gave. It answers how many days went. The filesystem provider removes each day folder that is past the retention, except a day that holds a disk mounted in it, one day at a time under the lock that a take of room holds, and only while the marker of the folder at the path of the root holds the identity that it took the root with. A file whose deletion is still compared is in the comparing area, in no day, so the purge never reaches it. The engine asks only while the cloud root is taken. For a disk profile with no runtime the daemon calls `vapor_providers::filesystem::purge_trash_of_stored` with the identity of the adopted cloud root. The provider crate purges only in a folder whose marker holds that identity. The default purges nothing. |
| `take_trash_gifts()` | For a backend whose trash gives room to an upload. An upload that does not fit takes room from that trash before it writes (`data-flow.md` §Room in a cloud folder on a disk), and the backend notes each take: how many days and bytes went, and whether the room came. The engine reads the notes on the tick thread, so the call reads memory only, and the engine logs each one and puts it in the timeline. The default notes nothing. |
| `rename_objects()` | Gives objects of one folder other names in it, after the user answered `rename` to the `folder-names` question (`data-flow.md` §Decisions). The engine calls it on a worker. Each object is named by its key and by the name that it had: one that has another name or place by now is not touched (`Renamed::Elsewhere`). It never replaces anything: a new name that another object has gets the next number, also when that object came between the look and the request. The names count as a device counts them, so other capitals and the other form of an accent are the same name. An object that the backend refuses for good is `Refused` with the reason, and the others go on. A call that failed can be made again. The default refuses the whole call. |
| `take_equal_twins_out()` / `keep_one_twin()` / `leave_twins_alone()` | For a backend where more than one object can have one name in a directory. A listing gives such names in `RemoteListing::twins`, each with all of its objects, the one that has the path first. `take_equal_twins_out()` gets names whose objects are equal files. It looks at them once more, says when one belongs to somebody else or is shared while the first one is not (`EqualTwins`), and takes the later ones of the others out. That removal survives a stop of the daemon, looks at owner and sharing again right before, and takes the object back when the first one left in that moment. When it is called off, the feed asks for one listing of the directory. `keep_one_twin()` keeps the object that the user chose and takes the others out, only while all of them are as the caller names them. It says `KeptOne::Refused` for an object that the backend keeps, such as one of somebody else, and a call that failed can be made again. In both the object goes to the trash of the backend, and the feed reports it as no removal of the path. The first call says `KeptOne::Owed`: the caller stores what `take_follow_up_changes()` gives and calls again. `leave_twins_alone()` ends the removals that did not start, for a mirror: those that the user chose, or all of them for a profile that only pulls. The defaults refuse the first two. |
| `take_trashed_twins()` | For a backend where more than one object can have one name. The engine asks after each saved tick which files went to the trash of the backend through `take_equal_twins_out()` and `keep_one_twin()`, and gives each a row in the timeline. Report a file one time, when nothing can bring it back any more, with the path and whether the user chose the one that stays. It runs on the tick thread, so it reads memory only. The default reports none. |
| `remove_unlisted()` | For a backend that answers `DeleteOutcome::KeptFor`. The engine calls it on a worker after the user answered `remove` to the `cloud-only-files` question (`data-flow.md` §Decisions), with the folder and the objects that the answer names. Each object goes into the trash of the backend only while it has the key, the kind, the name, the folder, the size (`UnlistedObject::size`, where the backend gives one), and the modification time that the question recorded. An object that is a folder (`UnlistedObject::folder`) goes with all that it holds: the question named it as a folder, and only the folder itself is compared. The backend reads the object first, and reads the answer of the trash request again: an object that changed in between comes back out of the trash. Before an object leaves its name, the backend reports a follow-up record of the removal, and ends it when the comparison ends, as `delete` does: a lost answer is ended by a later poll. The answer sorts each object as `removed`, `changed` (another name, size, or modification time, given as it is now), `gone` (not in the folder any more and not by this call, or shown by a listing now, so normal sync owns it), `refused` (the backend will not remove it, with the reason), or `not_reached`. A refusal does not stop the others; an error that can pass fails the call, and the engine tries the answer again. The call asks `go_on` before each object, and never between the request for an object and its record. When `go_on` says no, the call returns at once, and the objects that it did not come to are `not_reached` and untouched: the engine stops the call when it withdraws the answer, and a stop of the daemon waits for the object in work. A lost answer ends at a poll that puts another version back as a compared deletion does: into the folder of its path under the cloud root, under the name of a copy when another object has the name. The call removes no folder: the engine removes it after, with a deletion that compares. The default is a permanent error, for a backend that never answers `KeptFor`. |
| `move_object()` | One-call move of a file to another path, keeping its content and tagging it with the op-id, when `supports_server_side_move`. A missing source is `NotFound`, an occupied destination `PreconditionFailed`; the engine falls back to a plain upload on either. A move of a folder into itself is refused for good (`Permanent`): no later try can make it, and the engine tries again after a transient error for as long as it comes. The last argument names the folder above the destination that the engine knows, as `folder_known` of an upload does: when it is gone, the call makes nothing and fails with `FolderGone`. The one after it, `seen`, is the object at the old name as the engine last read it, as for `delete()`. The backend moves that object and no other: another device can put a new object at the old name after the engine looked, and its content would then go to the name that the user gave another file. With another object there nothing moves, and the answer is `NotFound`. Drive compares the id that it finds under the name, and its request goes to that id. The filesystem provider compares only on a volume that keeps the numbers of its files, as a disk of a Mac does: a folder by its id, and a file by its size, its time, and its number. It does so before the rename and again after it, because a rename goes by the name. An object that came in between goes back, or next to its name when that is taken once more, with a line in the log. With no answer about the object, the move fails with a transient error, and the engine looks again. When the disk refuses the way back, the object stays at the new name and the move fails in the same way; the engine then goes file by file, and both contents stay. On a network share, exFAT, FAT32, and Windows the provider moves what has the name: an object that takes it between the look of the engine and the rename moves in place of the old one. On a disk that compares, a file that has the size and the time of the old one and came before the last look is not told apart either. A folder that goes to the trash during the move ends it in the same way, as it does for an upload. The filesystem provider renames; while the known folder, or one above it, has other capitals in the cloud, its move fails with a transient error, as an upload does. It gives no folder on the way another name: where the cloud folder holds one under another spelling, it fails with `NameTaken` and makes nothing. Only a move of that folder changes its spelling. Drive patches name and parents. A move tags the object and writes no content, and the engine can take a tag that it did not record for a write (`note_unrecorded_write` below). A backend with follow-ups therefore marks the tag of a move: Drive writes a second property, `vaporMoved`, with a digest of the op-id, next to the tag. The engine also calls it for a folder, to carry a name of this device to the cloud as one move (`data-flow.md` §A name or a place that the cloud changed), so a backend that can move a folder moves it with everything in it. Drive's move also sends `trashed: false`: another device can put the old folder in the trash between the look that found the object and the move (§What Drive says of a folder in the trash). |
| `take_follow_up_changes()` / `resume_follow_ups()` | For a backend that owes work after a write, and must not lose it when the daemon stops (`data-flow.md` §Conflict handling). Google Drive owes four kinds: the check after an overwrite, the check after a create, the end of a compared deletion, and the end of a move with no answer. The filesystem provider owes the third one. The provider holds the work in memory and gives the engine one record of text for each piece: `Started` when the work begins, `Finished` when it is done or can never be done. The engine never reads a record. It stores each one in the state database of the profile, under the name of the provider, hands a provider its own ones back when the profile starts, and removes one when the provider reports its end. When the profile gets a new runtime with the same provider while a poll of the old one is still out, the new runtime polls only after that poll ended, because a backend may do its follow-up work inside `poll_changes`. Both calls run on the tick thread, so they read memory only: no request, no file, no lock that a request is made under. The record of a transfer is in the list before the step that ends the transfer returns, on success and on failure; the engine then saves it in the write that saves the outcome. A backend can report a record earlier, before the request that commits the write goes out, and end it or replace it when the commit has an outcome: the engine saves what is in the list at the end of each tick, so such a record is stored while a slow commit is on its way. Google Drive does that, and the request does not wait for the engine. A backend that replaces a record reports the new one before the end of the old one: the engine applies the changes in their order, and at a clean stop each one is a write of its own. `resume_follow_ups` answers with the records the provider does not take (text it cannot read, work that can no longer be done), and the engine forgets those. Work that is handed back can have run in part, so it must be safe to do twice. A record holds no token, no auth header, and no address of an upload session. It is at most 4 096 bytes, and a profile stores at most 10 000; a record over either limit is not stored, and its work still runs in that daemon. The defaults report nothing and take nothing, which is right for a backend whose guarded write is one step. |
| `note_unrecorded_write()` | An upload of this device can have landed in a daemon that stopped before it stored the outcome, so the follow-up of that write was never stored. The engine finds such a write two ways. At the first tick of a start with a ready cloud root, it reads its own records of uploads whose outcome no run stored, and takes the newest upload of each record whose index row is not newer than the record and holds another op-id. And when it looks at a cloud object that carries an op-id of this device and this profile, while the index row of the path records another op-id and another hash. The engine tells the provider the path, the id of the object that the upload went into (`None` for a call from a look, and with no record of the id: the object at the path), the hash that the upload went over (the base: from the record of the upload, or from the index row with no such record and for a call from a look), the hash that the upload sent, the op-id, and `sent_after`: the time when the engine recorded that upload, after which it left, or `None` with no record of it. A backend that owes work after a write bounds the time of the commit by `sent_after`, and takes a version with the sent content for the write only when the store dated it after that time. A call from a record comes whatever tag the object carries: another device can have written over it since. The engine reads that hash from its own record of the upload, written before the upload went out; with no record, it is the hash that the object holds. The two differ when a program that keeps the tag wrote the object again, and the work is owed for the write of this device. A backend that owes work after a write takes the call as that write: an overwrite of the base with the content, with an outcome that nobody recorded. The call comes whatever the local file holds, and it can come again until the index row records the object, so a second call for one write starts no second piece of work. A look makes no call for content that another device or another program put there with no record of this device, and no call comes for a path whose index row is missing or holds no hash: with no base, nothing can have been replaced. The call runs on the tick thread, so it reads and writes memory only; what needs a request waits for a worker. A follow-up that the call starts is in the answer of the next `take_follow_up_changes`, so the engine stores it in that tick. The tag can also be the one of a move, which wrote no content: a backend that marks the tag of a move (the `move_object` row) starts no copy for it. The default does nothing, which is right for a backend whose guarded write is one step. |
| `take_owed_transfer()` | For a backend whose follow-up work moves bytes: Google Drive copies a version that an overwrite replaced unseen. The engine asks on each tick on which no such transfer runs, and runs the `TransferSession` that it gets on a worker, one at a time, in an upload slot, while the throttle lets uploads and downloads run, with each step granted by both bandwidth buckets. The call runs on the tick thread, so it reads memory only. Each step moves no more than its grant. The session keeps the books of its work with the provider: when it is aborted or dropped before its end, the work is owed again from where it was, and when a step fails, the work is owed again from its first byte. The next call hands it out; after a failure, the engine first waits as its retry policy says for a transfer that failed. The provider keeps its follow-up record until the transfer ended, so a stop of the daemon loses nothing. The method takes `Arc<Self>`, so the session can hold the provider. The default owes nothing, which is right for a backend whose follow-up work moves no bytes. |
| `note_unrecorded_move()` | The daemon stopped while a move was out, so its follow-up can be missing. At the first tick with a ready cloud root, the engine tells the provider of each such move of a `two-way` profile: the id of the object, its paths before and after the move, and the op-id. Google Drive then looks if the move took the object into a folder in the trash (`data-flow.md`, "A move of this device into a folder in the trash"). As for `note_unrecorded_deletion()`, a second call for one op-id starts no second piece of work, the call costs no request, and the default does nothing. |
| `note_unrecorded_deletion()` | The daemon stopped while a compared deletion was out, so its follow-up can be missing. At the first tick with a ready cloud root, the engine tells the provider of each such deletion that it has on record: what `delete()` got as `seen`, with no modification time and no tag, and the op-id. A backend that compares after the request what it took out takes the call as that deletion (Google Drive). A second call for one op-id starts no second piece of work. The call reads and writes memory only. The default does nothing: it is for a backend whose requests do not land after a stop, and that finds by itself what a stopped deletion took out, as the filesystem provider does in its comparing area. |
| `note_unrecorded_create()` | The engine looked at a path that has no index row, and its own record holds uploads of that path whose outcome was never stored: a daemon stopped in the tick of the first upload of a new file. The engine tells the provider the path and, for each upload of the record, the hash that it sent and its op-id. It makes the call whatever object the path names, because on a backend where two objects can have one name the path can name the object of another device, with the object of this device next to it. A backend that owes work after a create (Google Drive, the check of the new name) takes each call as that create, with an outcome that nobody recorded. The upload can have made no object: the work then ends at its first look. The call can come again for one upload until the index records the path, and it comes for uploads that the provider itself ran in this daemon, so a backend starts no second piece of work for an upload that it knows. The call runs on the tick thread, so it reads and writes memory only. A follow-up that the call starts is in the answer of the next `take_follow_up_changes`. The default does nothing, which is right for a backend where a name has one object. |
| `poll_changes()` | Incremental changes feed with an opaque cursor. A change of a file is reported when the file is complete: Google Drive shows a file when its upload is complete, and the filesystem provider reports a file when it stayed the same for the quiet window of a file on the device. Return `CursorExpired` when the cursor lapses: the engine reconciles and re-baselines. A change is `CreatedOrModified` or `Removed` for a file. A backend that knows where a changed object was sends `Moved { from, entry_kind }` for a file or a folder that got another name or another place: the path of the change is where the object is now, `from` is where it was, and for a file the change carries what a `CreatedOrModified` carries. The engine then renames the same entry on the device. Send it only when both places are known and each path names that object; for anything less, send `Removed` and `CreatedOrModified` for a file. A feed that has one entry for a folder which got another name or another place, and none to count on for the files in it, sends `FolderMoved` with a path of the folder (the one it had, the one it has, or one change for each) when it cannot send `Moved`; the engine walks the folder at that path, with what is under it. When the name can pair with another entry (the sync index knows the id of the change at another path, the device has the name in another spelling, or the change has no id), the walk first compares that name in the folder that holds it, and no other name there. The path always names a folder: to have a file compared, name the folder that holds it. With the root as its path it says that the place of a change could not be read, and the engine walks everything. A backend that left out a folder and has it in sight again, with no event for each file in it, sends `FolderMoved` with the path of that folder too: the filesystem provider does so for a folder that a disk was mounted at, at the first poll after the disk left, and for a folder at a path that another one left as a whole. A backend with `changes_feed_reports_the_root` sets `root_changed` on a page with an entry that can move the root, and an entry about the root or a folder above it is no change under the root. It knows the folders of the path from the walk of it that started last: Google Drive keeps the id, the name, and the folder above of each, so a page costs no request for it. A page sets `has_more` when the backend holds more changes after its cursor now, and the engine reads the next page at once. The length of a page cannot say so, because the backend leaves out what is outside the root. |
| `restore_remote_ids()` | The engine hands back the ids that it stored for the synced files and folders, one time, before the first poll and the first transfer, on the tick thread: the call reads memory only. The ids are those of one cloud root: the engine hands them over when the root is ready and is the folder it adopted, and forgets them when another folder becomes the root. A backend that finds its root to be another folder drops what it knows of the folder before. A backend whose feed names a changed object by its id needs it to say which path an entry is about after a stop of the daemon. A path that comes back is what the engine believed at its last write, so the backend confirms it with a request before it writes through it. The default keeps nothing, which is right for a backend without ids. |

Error taxonomy: every failure maps into `vapor_shared::ProviderErrorKind`
(`Transient`, `RateLimited`, `Authentication`, `PreconditionFailed`,
`NotFound`, `CloudRootUnavailable`, `StorageFull`, `DeviceFull`,
`SourceChanged`, `StoreUnavailable`, `FolderGone`, `NameTaken`,
`Permanent`).
Classification drives retry/backoff, so err on `Transient` only for
genuinely retryable failures and use `Authentication` for anything a
user must fix (include the fixing command in the message).
`CloudRootUnavailable` means the cloud root itself is gone, or another
folder is at its place: the engine holds the profile and checks the root
again, and no intent fails for it. A provider that knows its root by a
place, and not by an id, must say so for each request. The disk provider
looks at the identity after each read, and before each step that takes
something away or makes a folder (`filesystem/taken_root.rs`). `StorageFull` means the cloud has no room for an upload: the upload
waits and is tried again each 15 minutes without spending an attempt
(at once when the user asks for a sync), and downloads and deletions
continue. `DeviceFull` means this device has no room for a download: a
write of the payload found no room, or the engine found too little
room before the download started. Map a write of the payload that
fails with `StorageFull` or `QuotaExceeded` through
`ProviderError::download_write`, which gives `DeviceFull`. The download
waits with no attempt spent and comes down when the volume has room
(`data-flow.md` §Room on this device); uploads continue. `SourceChanged` means the file of a transfer changed while it
was read, a program still writes it, or an upload read other bytes
than the engine planned to send: the transfer waits with no attempt
spent, and the next event of the file starts it again. An upload whose
local file is not there says it too, through
`ProviderError::upload_source`, and never `NotFound`: that one is about
the cloud. The engine looks at the path then. With a file there again
the upload waits as above, and with none it ends with nothing to do.
`StoreUnavailable` means the secret store cannot be asked for the
sign-in now (a locked keychain): the sign-in may be there, so the
engine asks for no new one and tries again. A backend keeps the tokens
that it holds in memory, also when the cloud refuses the access token.
`FolderGone` means that nothing is at the path of the folder that the
request named as known (`UploadRequest::folder_known`, and the last
argument of `move_object`): the work waits with no attempt spent for
what the changes feed says of the folder. Send it for no other missing
folder, and only when the answer of the backend says that nothing is
there. `NameTaken` means that the cloud holds another entry whose name
it cannot tell from the one of the upload, or of a folder on the way to
it (`Photos` for `photos`, on a disk that folds case). Make it with
`ProviderError::name_taken`, which takes the first such name on the way
and the name that is stored. Nothing is written. The engine waits while
it is about to free the name itself, and else asks the user
(`data-flow.md` §Directory and symlink semantics). A backend that keeps every two
names apart never sends it.

## Object ids

A backend that has an id for each object reports it: on a listed entry
(`RemoteEntry::id`), on a change (`RemoteChange::id`), and on the
outcome of a transfer (`TransferOutcome::remote_id`). The id is an
opaque text. It stays with the object when the object gets another
name or another place, and no other object under the root has it. The
engine stores it in the sync index and compares two ids for equality;
it never reads one. An alias in a request is no id: Google Drive takes
`root` for the top of My Drive and answers with the real id, so never
compare the two as text.

- An id for every object, or for none. The engine pairs a renamed
  entry by its id, so ids on some entries only would pair some renames
  and not others. The contract suite checks it.
- There is no capability flag: an entry with an id is the signal.
- A backend that gives ids to files answers `has_object(id)`: whether that object is still
  under the root, whatever name it has. The engine asks before a save when another object has
  the name of the file (`data-flow.md`, "Another file gets the name of a save that waits").
  An object in the trash, alone or with its folder, is gone, and no answer from the cloud is
  an error and never "gone". The default says that it is there, so a backend that forgets the
  call costs a conflict copy and no text. The contract suite checks it.
- A backend that writes into an object by its id says after an upload whether the object
  had another name or folder by then than at the begin (`TransferOutcome::left_its_name`).
  The engine keeps the save when that object goes (`data-flow.md`, "Another file gets the
  name of a save that waits"). An answer that does not name the place is `false`, and so is
  a backend that writes by path.
- The outcome of a transfer also names the folders above the object
  that the transfer used, from the top down, each with its id
  (`TransferOutcome::folder_ids`): the folders that it found or made
  on its way, and the folder that holds the object last. The root is
  never one of them. A walk that starts below the root, at a folder
  that a request confirmed a moment ago, names the folders from that
  one down: a folder that is not named can still be there. The engine
  records the id of a folder that the index knows nothing of yet, so
  a folder that a transfer made or brought pairs at its first rename
  in the cloud. The contract suite checks the list.
- A backend can have ids for its folders and none for its files. The
  `filesystem` provider does, on a volume that tells its folders apart. The
  id of a change comes from the look that named the change, never from a
  later one: another folder can have the path by then.
- A backend without ids reports none. A folder that is
  renamed in such a cloud is one folder that is gone and one that is
  new, and the device works file by file, unless the feed can tell
  that the two are one folder. A `Moved` change needs no id: the
  filesystem provider sends one for a folder that has the inode and
  the first entries of a folder whose removal waits in its feed
  (`core/providers/README.md`).

## Capability flags

Declare only what the backend truly does: the engine plans around
these flags (`ProviderCapabilities`):

- `supports_remote_changes_feed`: incremental polling; without it the
  engine falls back to periodic reconcile enumeration.
- `supports_server_side_move`: `move_object` moves a file with no
  re-upload; without it a rename is a delete and an upload.
- `changes_feed_is_watched`: the feed is fed by a watcher on this
  device and a poll costs no request, so the engine reads it each
  second.
- `small_transfers_share_a_commit`: the commit of a transfer is one
  flush of a drive that the transfers of the same moment share. The
  engine then runs small transfers (256 KiB at most, and deletions) in
  a lane of their own: five for each transfer slot of the throttle
  state, in each direction. A backend that pays for each transfer on
  its own, with a request that counts against a rate limit, leaves it
  off; its small transfers take the slots like any other, unless it
  sets the next flag.
- `paced_small_lanes`: each request counts against a rate limit of the
  account that the provider signs in to, and the backend counts the
  moments with a rate-limit answer of that account
  (`rate_limit_moments`). The engine
  then runs small transfers, and the probes that plan them, in lanes
  whose width follows those answers: the slots of the throttle state
  at the start, one place wider for each job that sends requests and
  ends while the account has no rate-limit answer, half as wide after
  each moment with one. The lane of a provider that shares a commit bounds it. Google
  Drive sets it (`data-flow.md` §User resource budgets, Small
  transfers).
- `changes_feed_reports_the_root`: the feed reports each change that
  can move the cloud root. That is the root or a folder above it gone,
  in the trash, renamed, or moved, and an object that takes the name
  and the place of one of them. The page says so in `root_changed`.
  While the feed polls with no gap, the engine checks the root when a
  page says so and every 10 minutes for a report that never came, in
  place of every 15 seconds (`data-flow.md` §Root identity). Google
  Drive sets it: a check of its root is a request for each folder of
  the path. The filesystem provider leaves it off: its watcher sees
  what is in the root and not a rename above it, and a check of its
  root is a look at a folder on the device.
- `cloud_on_device`: the cloud folder is a folder of this device, which
  a path on one of its disks names. The surfaces read it, not the
  engine: `vapor providers --json` gives it as `cloudOnDevice`, and an
  onboarding then lets the user choose the cloud folder with the
  folder panel of the system, as it does the local folder. The
  filesystem provider sets it. A surface that has no profile yet reads
  the flags of a kind with `ProviderCapabilities::of_kind`.

Nothing else is a flag, because the engine does not plan around
anything else. An entry or a change carries the engine's op-id tag when
the backend has one for that object (xattr, side-file,
`appProperties`), and none when it has not: loop prevention uses the
tag when it is there and the content hash when it is not. A change
also carries the object's size and mtime when the backend reports them
(`RemoteChange::size_bytes`, `modified_at`); the engine needs both to
tell an in-place edit of a tagged object from an echo. An entry carries
a content hash when the listing has one. The time at which the object got
its state (`RemoteChange::changed_at`) is for the statistics alone: a
backend sets it when it knows it, and no decision about a file reads it.

A provider writes the tag of an upload with its content: the
filesystem provider sets the xattr on the staging file, or writes the
side-file, before the rename that commits the file, and Google Drive
sends `appProperties` in the request that commits the content. Before
an upload goes out, the engine records its op-id and the content hash
of what it sends, and it takes a cloud object for exactly what that
upload sent only when the object carries that op-id and holds that hash
(`data-flow.md` §Conflict handling). So a tag without its content is
harmless: a tag that lands in a step of its own, before or after the
content, and a tag that a program kept while it wrote other bytes,
come with another hash, and prove nothing. The contract suite checks
that a reader sees the old tag with the old content between the steps
of an upload and after an aborted one, and the new tag with the new
content after a completed one. The provider treats the op-id as opaque
text and stores it whole.

## Onboarding checklist

1. **Module.** `core/providers/src/<name>/mod.rs`; constructor takes
   its dependencies injectable (HTTP transport, secret store, clock)
   so every flow tests offline.
2. **Networking.** The production transport trusts the certificate
   authorities that ship with Vapor and the ones the system trusts, so
   a network that inspects TLS with an authority of its own works.
   After a certificate of an unknown issuer it reads the ones of the
   system again, at most once each 10 minutes. It sends a request
   through the proxy that `HTTPS_PROXY` or `ALL_PROXY` names (with
   `NO_PROXY` for the hosts that go around it), and with neither set
   through the proxy of the system's network settings, also one that
   an auto-configuration script names (`ProxySettings` in
   `platform-abstractions.md`). A provider gets both with no code of
   its own.
   All HTTP goes through the `HttpTransport` seam
   (`core/providers/src/http.rs`). Production uses
   `NativeHttpTransport`; tests script `ScriptedHttpTransport`. Never
   contact the network in Tier 1 tests (AGENTS.md §9.1). The scripted
   transport is compiled for the tests of the providers crate, and for
   the tests of a crate that turns on the `scripted-transport` feature
   under its `[dev-dependencies]`, as the daemon does. No build that
   ships has the feature: `scripts/rust/build.sh` reads the features
   of the build that ships and fails when it is there.
3. **Auth.** Tokens live only in `core/platform/secrets::SecretStore`
   under `auth.{profile_id}.{provider}.token`, opened through
   `open_store` so the runtime directory's scope applies
   (`platform-abstractions.md` §`SecretStore`). Document the operational
   flow in `docs/operations/provider-auth-operations.md`.
4. **Constants.** Add the provider name to
   `core/shared/src/constants.rs::provider` (and `ALL`), mirror in the
   Swift `VaporConstants.Providers`, and document the config value in
   the root `README.md` **Configuration** table.
5. **Selection.** Wire the name into `select_provider_for_profile` in
   `core/providers/src/lib.rs`, and say in `keeps_removed_files` next to
   it whether a removed file stays in a trash of the provider. A question
   reads that to say what an answer loses (`data-flow.md` §Decisions),
   and a provider with no line there counts as one with no trash.
6. **Folder browser.** Implement `FolderBrowser`
   (`core/providers/src/folders.rs`): the folders in one folder of
   the whole account, what is at a path, and the stored letters of a
   typed path. An onboarding chooses the cloud folder with it before
   the profile exists, so it looks outside every cloud root, and the
   engine never calls it. It only reads. Wire it into
   `core/daemon/src/cloud_look.rs`, which `vapord cloud` serves, and
   run its contract (`folders::tests::contract`) against the provider
   over its offline backend: one level sorted by name, files left
   out, what is at a path, a folder that is gone, a file in the way,
   and the letters of a typed path. Where the backend allows them,
   test the rest offline too: one row for two folders of one name, a
   name that no `cloudRoot` can name, and the limit of one level
   (`LEVEL_MAX`).
7. **Contract suite.** Run the parameterized provider contract tests
   (`core/providers/tests/provider_contract.rs`) against the new
   provider (with a scripted/in-memory backend). This is the gate for
   making the provider selectable: the Google Drive provider was kept
   inert until it passed.
8. **Offline behavior tests.** Scripted-transport tests for: root
   ensure/create, upload (small + chunked/resumable if applicable),
   download, delete, changes mapping, cursor expiry, rate-limit
   classification, auth-failure classification. An upload whose file
   is not what the request planned sends nothing that commits, in
   each form that the backend sends a file in. A backend with
   follow-ups also tests a stop of the daemon: a new provider that
   takes the records back ends the work, with the result it has with
   no stop and no step done twice. It tests a stop that left no
   record too: a new provider that is told of a write or of a create
   with no recorded outcome does the work of it one time. A backend
   with ids tests a start:
   a new provider that got its ids back reports a renamed folder and a
   renamed file with both paths, and a removal by its path.
9. **Docs + tasks.** Update `docs/architecture/README.md` if you add
   docs, the per-surface task file, and a file under `.changelogs/` in the same
   change set (AGENTS.md §10).

## Engine invariants the provider must respect

- **Never lose intent state**: fail with a classified error; do not
  swallow failures or partially apply without reporting.
- **Chunked interruptibility**: `TransferSession::step` must do a
  bounded amount of work per call and tolerate arbitrarily long gaps
  between calls (throttle `Suspended` holds sessions at checkpoints).
- **An upload lands the planned bytes, and its outcome says what the
  cloud holds**: a backend commits only bytes with the hash that the
  request names. The outcome carries the hash of what the backend
  holds. A backend whose store reports a checksum puts that checksum
  in the outcome and completes the upload, also when it is not the
  hash of what was sent. The engine compares it with the planned
  hash: it holds the record of the upload, and it must know what the
  object holds to repair it. A backend that fails such an upload
  hides an object that is there.
- **Fail closed**: a provider name the build does not know, or a
  profile with no provider, gets `SuspendedProvider`, which refuses
  every call. `FilesystemStubProvider` is for tests only.
- **Scope discipline**: all remote operations stay under the configured
  cloud sync root (`RemotePath` is validated-relative by construction;
  do not bypass it).
- **Redaction**: never log tokens, auth headers, or raw error bodies
  that may embed them. The same holds for a follow-up record, which
  the engine writes to its state database.

## What the Drive version list says

The check for a version that an upload replaced (`data-flow.md` §The
check after a Google Drive overwrite) reads `revisions.list`. What that
list can and cannot say was measured with the dedicated test account on
2026-11-29, with `tools/vm/workloads/drive_probe.py measure`:

| Question | What Drive did | Samples |
|---|---|---|
| Which order does the list have? | The order of `modifiedTime`, oldest first, and no other. Of ten versions written one after the other, the one dated 2001 by its writer came first, the one dated an hour back second, the one dated five minutes ahead ninth, and the one dated 2031 last. | 1 file, 10 versions |
| Does a version say when Drive committed it? | No. A version has `id`, `kind`, `mimeType`, `modifiedTime`, `md5Checksum`, `size`, `originalFilename`, `keepForever`, `published`, and `lastModifyingUser`. The ids (51 characters) neither grow nor fall with the order of the commits. | 10 versions |
| Is a version in the list when the answer of its commit is back? | Yes, every time. A read sent at that moment held the version. A read takes 0.28 to 1.7 seconds, 0.35 in the middle. | 166 reads |
| How long does a commit take over a fast link, from the last look at the file to the answer? | 1.4 to 3.0 seconds, 1.5 to 1.8 in the middle, for one request of 100 bytes, 1 MiB, and 5 MiB and for a last chunk of 256 KiB and 8 MiB. | 99 commits |
| And when the body is sent slowly? | As long as the body, plus 0.8 to 1.0 seconds from the last byte to the answer: 32 and 92 seconds for 30 and 90 seconds of body. | 4 commits |
| Which time does a version carry? | The time at which its last byte was in, for one request and for the last chunk of a resumable session. The answer of the commit comes within a second of it. | 103 commits |
| Where is a write listed that lands while a slow body is on its way? | Before the slow write, by half the time of the body: 15 and 45 seconds. The slow write holds the name. | 2 commits |
| Does an answer name a version by its id (`headRevisionId`)? | Yes. A read of a file names the version under the name, and the answer of a commit names the version that it wrote, for one request and for the last chunk of a session. Of two writers at one moment, each answer named the version of its own writer, with its content. A content that is written again is another version with another id. Measured on 2026-12-05 with `tools/vm/workloads/drive_versions.py ids`. | 24 reads, 13 commits, 24 answers of two writers |
| Does a move make a version? | No. It adds 1 or 2 to `files.version`, and a second property that it writes stays through a later upload. | 2 files |
| What does a read say of a file in a folder that is in the trash? | `trashed: false` for the file, and `true` for the folder. Drive creates a new file in such a folder with status 200. A folder that is deleted for good answers 404. | 1 file |

Two limits follow, and no code can lift them with this API:

- A version carries the time of its writer when the writer sets one,
  and the list has no other order. A write that lands inside the commit
  of an upload with a time of another day reads as history, and so does
  one from a clock that is minutes ahead.
- Of two writes of one moment, the list does not say which committed
  last. The check reads which version holds the name to know, by its id
  (`headRevisionId`). When a third write holds the name by then, both
  are kept.

## What Drive says of a new object

The check after a create (`data-flow.md` §The check after a Google
Drive create) goes by the time that Drive gives an object, and by
reads that follow a create. Measured with the dedicated test account
on 2026-11-29, with `tools/vm/workloads/drive_twins.py measure`:

| Question | What Drive did | Samples |
|---|---|---|
| Which time does a new object carry (`createdTime`)? | The end of the request that makes it, never its start. For one request: within the second of the answer. For a body sent over 20 seconds: 0.8 seconds after the last byte, and 0.2 seconds before the answer. For a session that opened 30 seconds before its bytes: the commit, 0.3 seconds before the answer. | 10 creates, 1 slow body, 1 session |
| Is an object in a read when the answer of its create is back? | Yes, in the read of its name and in the listing of its folder. A read takes 0.28 to 0.35 seconds. | 10 creates |
| Two creates of one name in the same moment: does the device of the later object see the first one at its first read? | Yes, every time. The two times were 2 to 132 milliseconds apart, and never equal. | 10 pairs |
| Can one request put an object in the trash and write a property on it? | Yes. Its answer holds the content hash, and the creation time stays. One request takes the object back out and removes the property (the value `null`). | 1 object |
| What does a listing say of what a folder in the trash holds? | A listing with `trashed = false` shows the children, also one that was made in the folder after it went. A listing with no filter reads each of them as `trashed: true` and `explicitlyTrashed: false`. | 1 folder, 2 children |

A program that makes an object can set `createdTime` itself. No
request of Vapor does.

### What Drive says of a folder in the trash

`delete()` of a folder that the engine compared goes by these answers,
and so does the merge of two folders that two devices made under one
name (`data-flow.md` §Conflict handling, "Two folders"): the merge
moves a child that came into its folder as the folder went, and leaves
the folder in the trash. The request that moves a child out of a
folder in the trash sends `trashed: false` too, because of the second
row, and so does every `move_object`, because of the fifth row. The
sixth row shows that this does not bring back what a folder that is not
in the trash holds there. When the folder that stays left its path, the
merge is off and the own folder comes back from the trash; the files
that the merge put in the trash come back with it, which keeps data,
and what the merge moved into a folder that somebody removed moves back
with the request of the second row.
Measured with the same account on 2026-12-05, with requests of the e2e
harness. Each `./scripts/e2e.sh --drive-check` reads the second row,
the third row, and the fifth to the seventh row again:

| Question | What Drive did | Samples |
|---|---|---|
| A file goes to the trash by a request of its own. Then its folder goes to the trash and comes back. Is the file still in the trash? | No. One to two seconds after the folder is back, the file reads `trashed: false` and `explicitlyTrashed: false`, and a lookup of its name finds it. A request that puts the file in the trash again, sent right after the folder came back, is undone the same way. | 2 folders, 1 file each |
| A file moves out of a folder in the trash, into a folder that is not. Is it out of the trash? | Only when the request says so. Drive marks a file of the folder as in the trash (`trashed: true`, `explicitlyTrashed: false`) 2 to 3 seconds after the file came in. A file that moves out before the mark is out of the trash with the answer of that request, and no mark comes later (read for 20 seconds). A file that moves out after the mark keeps it: it reads `trashed: true` and `explicitlyTrashed: true` in its new folder (read for 140 seconds), and a lookup of its new path does not find it. A request that moves the file and sends `trashed: false` takes it out in both orders, with the modification time as it was, and a read by its new path finds it. A file of the old folder that went by a request of its own stays in the trash. | 1 folder, 5 files; the mark was there before the move in 3 of 19 runs that did not wait for it |
| Does a listing of a folder show a file that was made in it a moment ago, and a file that went to the trash a moment ago? | Yes, both in the first listing after the answer of the request. | 6 files |
| What does a read of a file say right after its folder went to the trash? | `trashed: false`, 0.2 to 0.6 seconds after the request, where the row of 2026-11-29 above reads `trashed: true` later. So `trashed` of a child proves nothing at that moment, and only `explicitlyTrashed` says which entry went by a request of its own. | 2 folders |
| A file and a folder of a folder that went to the trash move out with the request of `move_object` (a new name, new parents, and `trashed: false`), after Drive marked them. What is live after the move? (2026-12-06) | The moved file and the moved folder, in the new folder. The old folder stays in the trash, and so does a file of it that went to the trash by a request of its own. A file that the moved folder held in the trash by a request of its own comes back with the folder. The file that the moved folder held is live at the first look in 13 of the 14 runs that waited for its mark before the move. In 1 run it still read `trashed: true` and `explicitlyTrashed: false` 10 seconds after the move, so no listing of live entries showed it. Such an entry is what `look_for_removal` finds `Hidden`, and the check brings it back with `restore_hidden`. | 1 folder with 1 file and 1 folder of 2 files, 17 runs |
| A folder that is not in the trash gets another name with the request of `move_object`. Does a file that it holds in the trash by a request of its own come back? (2026-12-06) | No. The file reads `explicitlyTrashed: true`, and a lookup of its path in the renamed folder does not find it, for the ten seconds of the read. | 1 folder, 1 file, 13 runs |
| A folder goes to the trash. Right after that, a new file is made in a folder in it, a file there gets new content, and a file moves in with the request of `move_object`. What do the three answers say, and what does a list of the folders say? (2026-12-24) | Each request succeeds, and each answer says `trashed: false`. Each of the three files reads `trashed: true` some seconds later. One list with `trashed = false` that names both folders by their name and their parent no longer shows the one that went. So the answer of a write does not say that its folder is in the trash, and the list does. New content for a file that went to the trash by a request of its own is taken too, and that answer says `trashed: true`. | 1 folder with 1 folder in it, 3 files, 3 runs; the last sentence: 1 file, 1 run |
| Does Drive list and serve the versions of a file in the trash? (2026-12-24) | Yes. For a file whose folder went to the trash and for a file that went by a request of its own, the list shows both versions, and `alt=media` gives the content of the old one. So it was right after the removal, some seconds later, when the file read `trashed: true`, and four minutes later. The check of a replaced version rests on this row. `--drive-check` does not ask it. | 2 files with 2 versions each, 3 looks, 1 run |
| A file moves into a folder in the trash, with a private property in the same request. Then one request takes it back: new parents, `trashed: false`, and the property `null`. What is it then? (2026-12-26) | Live, in the other folder only, with no property. It is the same right after the first move and 5 seconds after it. | 4 files, and 12 with waits of 0 to 4 seconds |
| Does a listing of a folder in the trash, with no word about the trash, show a file that moved into it a moment ago? (2026-12-26) | Yes, at once, with `explicitlyTrashed: false`. The file reads `trashed: false` for some seconds, so a listing with `trashed = true` does not show it yet, and one with `trashed = false` does. | 4 files |
| What does a listing of a folder say that is gone for good? (2026-12-26) | An empty list with 200, 0 to 30 seconds after the removal. A read of the folder by its id answers 404 at once. A listing answers 404 only for an id that never was. | 6 listings |
| Does a copy (`files.copy`) carry a private property? (2026-12-26) | No. The copy of the web page was not tried. | 3 files |

## What Drive does with an upload session that is given up

An upload whose file is not the planned one gives its session up
(`data-flow.md` §Local to remote, item 12), and so does a session in
which Drive holds fewer bytes than it acknowledged. The provider then
sends one DELETE to the address of the session, and goes on whatever
the answer is. Measured with the dedicated test account on 2026-12-05,
with `tools/vm/workloads/drive_saves.py session`:

| Question | What Drive did | Samples |
|---|---|---|
| Does a DELETE of the address of an upload session end the session? | Yes. The DELETE answers 499 (`clientClosedRequest`). A question to the session after it answers 499, the rest of the bytes answers 499, and no object is made. Before the DELETE the session answered 308 with the range that it held. | 1 session |

A session that is not ended this way stays open at Drive for a week,
with the bytes that it holds. Every other way out of a session (a
request that fails, a condition that no longer holds before the last
chunk) leaves it to that week.

## What Google Drive cannot carry

The Drive provider maps a Drive folder onto a file tree, and four
things do not map. Each one is skipped and reported, never forced:

- Google Docs, Sheets, Slides, and other files with no bytes of their
  own, and shortcuts: skipped. A folder removed on this device that
  holds such a file stays in Drive with it, and the user gets a
  `cloud-only-files` question (`data-flow.md` §Decisions).
- Two files with one name in one folder: one of them syncs, and a
  warning names the other. The one that syncs is the one that Drive
  made first (`createdTime`), and the one with the lower id when both
  carry one time, so the choice is the same on every device and after
  every restart. A change of the other file is not a change of the
  path, and its removal or its rename is not the removal of the file
  that syncs: the changes feed asks Drive which file a path names
  before it reports a change of a file that the path is not bound to.
  When that request fails, the path keeps its file and the folder is
  walked. The same holds for a file in the second of two folders with
  one name: it is not the file at the path that its names spell.
  The second file gets no local name of its own: such a name would
  exist on one device only.
- The same new file, or the same new folder, from two devices at the
  same moment: each create leaves a follow-up record, and the device
  whose object Drive made later takes it out again when the first one
  holds the same content, or merges its folder into the first one
  (`data-flow.md` §The check after a Google Drive create). Two objects
  with other content stay, as above.
- A name in another spelling (`README.md` for `readme.md`), which a
  Drive query can answer for: a lookup binds a path only to a file
  whose name is exactly the name asked for.
- Two uploads into one new folder at the same time: one of them looks for
  the folder and makes it while the others wait, so the folder is made one
  time. Folders of other names are looked up and made next to it, and a
  folder inside another one when that one is there. A folder that a walk made
  the moment before is empty, so the walk makes the next one in it with no
  look, but not when a create of this device under that name is on record.
- A look for a path starts at the deepest folder on the way that
  a request confirmed within 60 seconds, and for a write within 5 seconds: a
  folder that was moved in this time takes the file along. After each upload
  one list asks whether every folder above it is still there, because Drive
  takes an upload into a folder in the trash. The answer confirms these folders
  for the next upload, so while files go into a folder one after the other, its
  path is not walked again as a rule. It is when the next file comes more than 5
  seconds after the last answer, when that list does not show a folder at its
  place, when a folder
  in the cache lost its trust meanwhile, when another object has the name of a
  folder on the way, and for a folder that this device just made. A small file then costs
  two lists, one for its plan and one for its upload, and a share of that
  list, however deep its folder is. When the looks of many files start
  together in a folder that nobody confirmed for a while, one of them reads
  each folder on the way and the others wait for that answer.
  The window of a path counts from the oldest request on its way: a
  folder that a walk finds takes the time of the folder where the walk
  started, and a folder read by its id takes the time of the folder
  above it when that is older. A walk from the root, or a read of each
  folder by its id up to the root, confirms a path at the time of its
  first request. An entry of the feed for a folder (another name,
  another place, the trash) ends the trust of that folder and of each
  folder under it at once. A walk or a listing keeps nothing that it
  found when, while one of its requests ran, a trust was dropped, the
  feed placed or ended an object that the provider did not know, or a
  look found a folder at another place: the next look walks again.
  The check holds for the whole cache, so the deletion of any file
  also costs the walks in flight what they would have kept. While
  this device owes the check of a new folder, its name can stand for a
  folder that another device made first. That folder and what is under it
  are trusted for 5 seconds at most, and not at all when the name stands for
  that other folder already. When a look finds that folder while the
  request for the own one is out, the name stays with it. The answer
  after an upload makes that time no longer. A file that goes into the
  later one of two folders in these seconds moves with the merge, as one
  that went up before the check does.
  Within the 5 seconds of a write, a `push-only` upload, which sends no
  precondition, can write over a file in a folder that moved away.
  The mirror then brings the cloud to the state of this device all the
  same. A deletion in the cloud, the removal of what no listing shows,
  and the look before a removal on this device take no folder that a
  request confirmed before them, because it can have moved since. They
  read each folder of a known path by its id, up to the root, and
  walk from the root where the path is not known.
- A name with `/`: the file stays in the cloud only.
- A deletion made in the cloud while the daemon was not running is
  found by the startup reconcile, not by the feed. Keeping the Drive
  file id in the sync index, so the feed alone is enough, is open work
  (`docs/tasks/core.md`).
