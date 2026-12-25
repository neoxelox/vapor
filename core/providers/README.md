# providers

Cloud integrations behind the `Provider` trait in `src/lib.rs`. The
engine talks to the trait and to `ProviderCapabilities`; nothing in
`core/daemon` knows which backend it is driving. Onboarding checklist:
`docs/architecture/provider-onboarding.md`.

`FolderBrowser` (`src/folders.rs`) is the other trait: the folders of
a whole account, one level at a time, for a person who chooses the
folders of a profile before it exists. It only reads, and the engine
never calls it. `DiskFolders` serves the disks of this device, and
Google Drive serves My Drive (`src/gdrive/folders.rs`).

## Providers

- `FilesystemProvider` (`src/filesystem/`) is the default. It treats a
  local directory as the cloud side, with a real changes feed, write
  preconditions, op-id tags (xattr, side-file on filesystems without
  them), atomic downloads, and a trash for deleted files inside the
  cloud folder (`.vapor/cloud-trash`), which `vapor trash` lists,
  restores from, and empties. It validated every provider-neutral
  mechanic before an external provider shipped and is the reference
  implementation for the contract suite.
- `GoogleDriveProvider` (`src/gdrive/`) is selected by
  `provider = "gdrive"`. OAuth 2.0 with PKCE (`src/gdrive/oauth.rs`),
  tokens in the platform `SecretStore`, resumable uploads, ranged
  downloads verified by MD5, and the Drive changes feed with cursor
  re-baselining. After a guarded overwrite it reads the versions of
  the file and keeps one that the overwrite replaced unseen; the
  engine stores a record of that check, so a stop of the daemon does
  not lose it (`take_follow_up_changes`, `resume_follow_ups`). A
  daemon that stopped before it stored the outcome of the overwrite
  left no record of the check: at the next start the engine knows that
  write by its own record of the upload, or by the op-id on the file,
  and says so (`note_unrecorded_write`), and the provider owes the
  check from there. The same holds for a deletion that was out at a
  stop (`note_unrecorded_deletion`), and for a move (`note_unrecorded_move`), which can
  have taken its object into a folder in the trash. The copy of a replaced version is a transfer that
  the engine runs under its slots and its bandwidth ceilings
  (`take_owed_transfer`). It
  reports the Drive id of each object, also of the folders that a
  transfer found or made on its way, and a file or a folder that got
  another name or place as one move with both paths; the engine stores
  the ids and hands them back at a start (`restore_remote_ids`), so
  the feed names the old path of an object after a restart too.
  Operations: `docs/operations/provider-auth-operations.md`.
- Both remove only the object that a deletion compared. `delete`
  takes the object as the engine last read it, takes the object out of
  its name into the trash, compares what it took, and puts back an
  object that another device wrote in the meantime
  (`DeleteOutcome::NotAsSeen`). Google Drive never puts a folder back:
  it lists the folder before the request, and moves an entry that came
  in after that listing into a new folder of the same name, out of the
  trash with the same request. A folder that holds only objects that
  no listing shows (a Google Docs file, a name with a backslash) stays
  with them (`DeleteOutcome::KeptFor`). They go only when the user
  names them in an answer (`remove_unlisted`), each one while it is
  still what the answer named, with a follow-up record until the
  comparison ends. An object that the backend refuses stays: Drive
  denies the account, a disk is mounted inside it, or the volume does
  not allow the move. The call asks
  the engine before each object whether to go on, and the objects that
  it did not come to stay untouched.
- A removal on one side never follows from an object that the cloud
  only hides. Before the engine removes a file on this device because
  its cloud object is gone, it asks `look_for_removal`. Google Drive
  marks what a trashed folder holds as trashed some seconds later, and
  the mark can stay on a file that a move took out of that folder. The
  look walks the path from the root through each entry that no request
  put in the trash (`explicitlyTrashed` false) and answers `Hidden`.
  Where the profile writes the cloud, `restore_hidden` then takes the
  file out of the trash. It leaves a marked folder there: Drive brings
  a folder back with what a person put in the trash in it. The removal
  waits and looks again. A backend that hides nothing answers as
  `stat` does. One case is open (`docs/tasks/core.md`): a new
  file under a marked folder `S` makes a new live folder `S`, and a
  later look for a file next to it walks the new folder and answers
  `Absent`. That file is then in the trash of Drive under the marked
  `S`, and its copy on this device is in the trash of Vapor.
- An upload and a move of the Google Drive provider ask one time, after
  the answer of their last request, whether the folders above the
  object are still under the cloud root (`gdrive/landing.rs`). Drive
  takes a write for an object in the trash and answers with success.
  One list names all of these folders, and those of each write that
  waits for its turn to ask, up to 20. A folder that has another name
  or place under the cloud root is there too: its id says so. When
  another device moved the file during its upload, the answer names the
  folder that it is in, and the question is about that one. A write
  whose folder left fails, and the next lookup asks Drive for those
  folders again. An object that moved into such a folder goes back to
  where the move found it: a folder can hold what this device does not.
  The check of a replaced version is owed before the question, wherever
  the file is then, and the copy that it makes asks for its own folder.
- A note can spare a look its query for the trash. It says that each
  entry of a name in a folder went to the trash by a request of its
  own. A look writes one when the trash holds no other entry of the
  name, and it stands for 60 seconds. The feed writes one when it
  reports that a person put the object of a path in the trash, and one
  look uses it. Any change of the name in that folder ends a note, and
  every note ends when the feed starts at a new cursor, when Drive
  refuses a cursor, when the cloud root changes, and at 20 000 notes.
  Each look asks for the live entry first, so a note never hides a
  file that is there. A note of the feed gives a wrong `Absent` only
  when all of this comes before the one look that uses it:
  1. Two live files have the name `x` in the folder `F`.
  2. `F`, or a folder above it, goes to the trash and comes out by a
     move, and Drive leaves its mark on the `x` that the path does not
     stand for. A check saw such a mark in 1 of 14 runs.
  3. A person puts the `x` of the path in the trash.

  The look then answers `Absent`, and the other `x` stays in the trash
  of Drive. The file that goes on this device holds the content that
  the person removed.
- Google Drive finds the object of a path one name at a time, with a
  list in each folder. A folder that a request confirmed stands for
  60 seconds for a read and 5 seconds for a write, from the oldest
  request on its way, until the feed reports that it or a folder above
  it changed. A walk or a listing keeps nothing that it found when a
  change of the cache came while one of its requests ran (a dropped
  trust, an object that the feed placed or ended and the provider did
  not know, a folder that a look found elsewhere), whatever the path
  of that change. A look starts at the deepest such folder on its way:
  a new file next to one that an upload sent a moment ago costs one
  list. While this device owes the check of a new folder of a name on
  the way, the look lists that name in the folder above it, because
  the name can stand for a folder that another device made first: it
  starts no deeper than that folder, and confirms no folder at or
  under the name. A path whose id the provider knows costs one read of
  that id, and one read by id of each known folder above it up to the
  first one that still stands. A folder above that it does not know,
  or that left its place, costs a walk. The entry of the feed for
  a file that this device made costs no list while the check of its
  create is owed: that check reads the name and binds the path. A
  deletion in the cloud, the removal of what no listing shows, and the
  look before a removal on this device take no confirmed folder: they
  read each folder of a known path by its id, up to the root, and walk
  from the root where the path is not known.
- Both take an adopted cloud root without making it
  (`take_cloud_root`), so a root that the user removed is never made
  again by a check that read it a moment before. A take holds only a
  folder with the adopted identity: for another folder at the path,
  the provider keeps the root that it works in. `ensure_cloud_root`
  makes a missing root, for a first contact and the answer
  `recreate`. The filesystem provider also says whether two paths
  name one folder (`same_cloud_place`: a link, other capitals on a
  volume that folds case), and follows a cloud root whose name gets
  other capitals while it runs, to a folder with the identity of the
  root that it took and to no other.
- The Google Drive provider merges a cloud root that two devices made
  at the same moment (`root_merge`). The walk to the root leaves a
  record of the folders that it made, and the device of the later
  folder moves what it put there into the folder made first and puts
  its own folder in the trash. Only a folder that Vapor made in the
  same 10 minutes is the first one of two. While the profile works in
  its own folder, it moves nothing until the engine holds the profile
  and no work of it runs. The other providers answer that no merge
  runs.
- `SuspendedProvider` refuses every call. It is not selectable from
  configuration; the daemon gives it to a profile that cannot run, so
  nothing that profile queued can read as done.
- `FilesystemStubProvider` is inert: every write succeeds as a no-op and
  every read is empty. Tests use it to compose a pipeline without a
  backend (`inert_stub_provider()`); it is never the provider of a
  profile of the daemon.
- `select_provider_for_profile` maps the configured kind to a provider
  and returns an error for unknown kinds, which suspends that profile.

## A renamed folder on the filesystem provider

The `filesystem` provider gives a folder an id on a volume that tells
its folders apart, and a file none (`src/filesystem/folder_ids.rs`). Its
changes feed names a change by its path. It reports a folder that gets
another name or place as one move, with both paths, when it can tell
that the folder is the same one: the new folder has the device and the
inode of a folder whose removal still waits in the feed (a few seconds
at most), and the same first 16 entries by name. A file among them
counts with its size and modification time, a folder with its inode, and
the files that an OS writes into a folder by itself do not count.

The feed keeps one digest of these for each folder that a listing or
the feed read, with the inode of the folder and a placement number:
a folder that takes a path gets a new number, and keeps it while it
stays there and the folder that holds it keeps its own. The digest of
a folder also keeps the number of the folder that held it, and the
feed notes a folder before the folders in it, so a tree that comes
into the cloud folder pairs at its next rename. A removed folder pairs only when each folder
above it, up to the cloud root, still has a digest with the number
that the folder under it took for its parent. The chain ends at the
cloud root, which has no digest: a folder right under the root needs
the inode that the root had when the folder was read. A folder that
moved, left, or was replaced breaks the chain of each digest under
it, so a digest that is still true of its folder, and no longer of
its path, pairs nothing. A folder that comes back to its path later
gets a new number, so the digests that stayed under the path from
before stay out of its chain. Another folder at the path of a digest,
also under another spelling of the name or with entries that cannot
be read, takes the place of that digest. A folder that was read while
the folder above it had no digest pairs again after the next listing
of that folder; until then its rename goes file by file.

The map holds about 43 bytes for each folder, and 200 000 digests at
most (about 8.7 MB). Past that, a new folder gets no digest. After a
move the feed reads the folders of the moved tree under their new
paths. A poll with no cursor drops every digest, because the scan
that follows it lists every folder again.

The moves of one poll reach the engine in an order in which it can
make them, one after the other: a move into a folder that another move
makes comes after that move, a move to a path that a folder still
holds comes after the move of that folder, and a folder that an
earlier move carried has the path that the move gave it. Folders that
took each other's places, as two folders that swap names, are walked
file by file. A path that waits under an old path waits under the new
path of the deepest folder that moved from above it, and a path of
the new names stays where it is. A folder that got another name inside
a folder just before that folder moved is walked under its new name.

One poll reads 32 folders and 4 096 names at most for the digests:
first a look at each folder that appeared, then the folders of a
moved tree, then the folders whose entries changed. A look reads
65 536 names at most, apart from the 4 096: with no look the folder is
walked, which reads the same names and more. A batch with no removed
folder that can pair makes no look. What the bounds leave out is
safe:

- a folder that appeared is walked file by file;
- a folder whose entries changed loses the evidence of its entries,
  and keeps its inode and its place in the chain, so the folders
  under it still pair;
- a folder of a moved tree that the poll did not read has no digest
  under its new path, and neither do the folders under it.

Where it cannot tell, the device moves the files one by one with no
transfer, and a folder that still holds a file of this device alone
(an ignored file) stays under the old name. That happens for:

- a file that gets another name: an upload replaces the file, so its
  inode does not stay. The engine pairs a renamed file by its content;
- a rename made while the daemon is stopped: the digests are in
  memory only;
- a folder moved to another disk, which has another device number;
- Windows, where the provider reads no inode yet;
- a folder that has no digest, or a folder under one, until a
  listing or the feed reads it, at the next scan of everything at the
  latest.

Open work for these is in `docs/tasks/core.md`.

A folder with no entries pairs on its inode alone. A volume can give
the inode number of a removed folder to a new one. When a user removes
an empty folder and makes another empty folder in the same few
seconds, on a volume that uses the number again at once, the feed
reports a move. The user sees the empty folder of this device take the
new name, with what this device alone holds in it, in place of one
folder that goes and one that comes. Nothing is lost or replaced.

Every provider maps its failures onto the shared taxonomy in
`core/shared` (`Transient`, `RateLimited`, `Authentication`,
`PreconditionFailed`, `NotFound`, `CloudRootUnavailable`, `StorageFull`,
`Permanent`), so retry policy never parses error strings.

## Testing

- Unit tests per module, including error mapping and the OAuth flow.
- `tests/provider_contract.rs` runs one contract suite against four
  fixtures: the filesystem provider, the same provider on a filesystem
  without xattr support (the side-file mode of FAT and network mounts),
  an in-memory object-store mock (no op-id tags, no changes feed), and
  an in-memory mock with object ids in the shape of Google Drive.
  A provider must implement what it advertises and error loudly on what
  it does not.
- Google Drive is tested offline through the injectable `HttpTransport`
  seam with scripted HTTP responses; no test touches the network.

Policy: `docs/architecture/testing-strategy.md`.

## Logging

Provider modules use the structured logger from `vapor-shared`; lines
land in `<vapor_dir>/logs/vapord.log` and never contain tokens or auth
headers. Google Drive writes one INFO line for each request that
failed or got no answer, with the kind of the request, its method, and
its status, or the class of the failure when no answer came (the kind
of the `ureq` error). The line holds no part of the address, which
names the files of a user, and no text of the error. A rate limit is
counted and gets no line.
