---
name: vapor-provider
description: Guides adding or changing a cloud provider behind Vapor's Provider trait, covering capability honesty, RemotePath scope safety, op-id tags, the changes feed and cursor contract, retry classification, the contract-suite fixtures, offline HTTP tests, and the docs and README rows a provider must update. Use when touching core/providers or adding a provider kind.
license: GPL-3.0-only
---

# Add or change a provider

Full checklist with acceptance criteria:
`docs/architecture/provider-onboarding.md`. Auth and token policy:
`docs/operations/provider-auth-operations.md`. The engine only ever sees
`Provider` and `ProviderCapabilities` (`core/providers/src/lib.rs`).

## Contract

- **Capability honesty.** Advertise only what the backend implements;
  an unadvertised operation errors loudly, never no-ops. The contract
  suite checks this against the filesystem provider, the same provider
  without xattr support, and an object-store mock.
- **Scope safety.** Every remote path is a `RemotePath` relative to the
  cloud root; resolve it inside the root and refuse anything that
  escapes. Names that cannot be represented (a `/` inside a Drive
  name) are no entries: the listing reports them
  (`enumerate_with_unsyncable`), and the engine asks the user about
  each one.
- **A name that is taken.** A backend whose store folds case, or that
  reads two names as one in another way, refuses an upload whose name or
  folder it holds under another spelling, with
  `ProviderError::name_taken`: the first such name on the way, and the
  name that is stored. It never writes through the other spelling. The
  engine decides whether it waits, walks, or asks.
- **Op-id tags.** Writes carry the engine's op id; enumeration and
  changes echo it back so loop prevention can drop the daemon's own
  writes. Without native metadata, use the side-file fallback. A tag
  alone proves nothing about who wrote what the object holds now
  (`AGENTS.md` §4): compare the object with the record that the engine
  wrote before the upload.
- **Changes feed.** `poll_changes(cursor)` returns a page and the next
  cursor, or `CursorExpired`; the engine persists the cursor only after
  the page's intents are durable and re-baselines on expiry. Never
  return an empty cursor as "no change". A backend that knows where a
  changed file or folder was sends `Moved { from, entry_kind }`: the
  engine renames the same entry on the device, with everything in a
  folder. Send it only when both places are known and each path names
  that object. A feed that reports a folder which got another name or
  place with one entry, and nothing to count on for the files in it,
  and cannot send `Moved`, sends `FolderMoved` for the folder's paths;
  the engine walks the folder at each path, with what is under it. The
  path of a `FolderMoved` always names a folder: to have a file
  compared, name the folder that holds it. `FolderMoved` with the root
  as its path means "a change whose place could not be read": the
  engine walks everything. Never drop a change because a lookup failed.
- **Object ids.** A backend with ids reports the id of an object on a
  listed entry, on a change, and on the outcome of a transfer: an
  opaque text that stays with the object under a new name. The
  outcome of a transfer also names the folders above the object that
  it used, each with its id (`folder_ids`), from the top down and
  with no root. An id for every object or for none; a backend without
  ids reports none. The engine stores the ids and hands them back through
  `restore_remote_ids` before the first poll (tick thread, memory
  only), so the feed can name the old path of an object after a stop
  of the daemon. A path that comes back is a hint: confirm it with a
  request before a write goes through it. The ids are those of one
  cloud root: when the root turns out to be another folder, drop every
  id and path that the backend holds. A name that cannot be a segment
  of a sync path (a `/` in it) has no path in the feed: report the
  path it left, and never a move to it.
- **Left out is not gone.** A backend that leaves a path out of sync
  for a time (the filesystem provider: a disk mounted inside the cloud
  folder) says so in `leaves_out(path)`, on the tick thread and from
  memory, and names it in the same answer as the listing
  (`enumerate_with_left_out`). A listing of a directory that is left
  out itself is an answer that holds nothing, never an error and never
  `NotFound`. A call for such a path fails as `Transient`, and a call
  that found no object checks again before it says "no such object".
  `leaves_out_under(folder)` says whether anything at or under a
  folder is left out, for a mirror that removes the folder as a whole.
  The defaults leave nothing out.
- **Say what the feed holds back.** A feed that waits for a file to
  stay the same before it reports it lists the files it holds for
  longer than the longest quiet window in `files_waiting_for_writer`,
  from memory, for `vapor status`. The default lists none.
- **Count the requests.** A backend whose calls are requests to a
  cloud counts them in `request_counts`, by kind and by answer (a rate
  limit, another failure), with atomics where it sends, for `vapor
  status --json`. The default counts none.
- **Capabilities.** Seven flags, all honest: `supports_remote_changes_feed`,
  `supports_server_side_move`, `changes_feed_is_watched` (a poll costs
  no request), `small_transfers_share_a_commit` (one flush of a
  drive covers the transfers of a moment, so the engine runs small
  transfers in a wider lane), `paced_small_lanes` (each request counts
  against a rate limit of the account, so the width of that lane
  follows the rate-limit answers of the account, whose moments the
  backend counts in `rate_limit_moments`, from memory), and
  `changes_feed_reports_the_root` (the feed reports a change that can
  move the cloud root), and `cloud_on_device` (the cloud folder is a
  folder of this device, so a surface chooses it with the folder panel
  of the system). A new kind also gets its row in
  `ProviderCapabilities::of_kind`. Write preconditions are not a flag:
  every backend honours them.
- **Transfers.** `begin_upload` / `begin_download` return a
  `TransferSession`; each `step(max_bytes)` moves a bounded budget and
  reports `Progressed` or `Completed`. The session names its own step
  size (`step_bytes`) and what is left when it knows (`remaining_bytes`).
  A step that moves zero bytes on a non-empty range must fail as
  transient, not report progress. A download makes its file and never a
  folder on this device: a destination whose folder is absent fails
  through `ProviderError::download_write`. Uploads honour `RemotePrecondition`
  (keep-both safety). A backend whose `HashEquals` is a check followed
  by a write keeps any version the write replaced unseen as a
  `~conflict-replaced-<ms>` copy (`provider-onboarding.md`). An upload
  names the hash that the engine planned to send
  (`UploadRequest::planned_hash`), and a backend commits only bytes
  with that hash: it hashes each byte one time as it sends it,
  compares before the step that commits, and fails with
  `SourceChanged` on a difference, with nothing landed. A part that
  the store did not take goes again from memory, never from a second
  read of the file. A completed upload reports the hash of what the
  backend holds: the checksum of the store when it reports one, also
  when it is not the hash of what was sent. The backend does not
  compare the two. The engine does.
- **Deletes.** `delete(path, op_id, seen)` removes a file or a folder
  that holds nothing, into a trash where the backend has one. `seen`
  is the object as the engine last read it, and the backend removes
  that object and no other: a writer can replace it between the read
  and the call. Use a conditional delete when the backend has one.
  Otherwise take the object out of its name, compare what was taken,
  and put back what is another object or holds other content, then
  answer `DeleteOutcome::NotAsSeen`. A folder that was seen goes only
  while a listing of that moment shows nothing in it. A folder that
  holds only objects that no listing shows (a Google Docs file, a name
  that cannot be a sync path) stays with them, and the answer is
  `DeleteOutcome::KeptFor` with each object, its key, name,
  modification time, size where the backend has one, and whether it
  is a folder. `remove_unlisted(folder, objects, go_on)` removes them
  into the trash when the user said that they go, each one only while
  it is still in that folder with that key, name, size, and time, and
  with a follow-up record until its comparison ends; it reports the
  others as `changed`, `gone` (also one that a listing shows now), or
  `refused` (the backend will not remove it), and one refusal does not
  stop the others. It asks `go_on` before each object, never between
  a request and its record, and reports the objects it did not come to
  as `not_reached`. Know what the
  way back of a folder does before a backend uses it: Google Drive
  brings a folder back from its trash with every entry in it, also the
  ones that a deletion removed before, so the Drive provider moves a
  late entry out and leaves the folder in the trash. `None` is the
  removal of a mirror: the path goes whatever it holds, the objects
  that no listing shows included, and a backend
  that removes no folder with what is in it answers `NotAsSeen`. The
  contract suite has a case for each rule, for every backend.
- **Follow-ups.** Work that a backend still owes after a write (the
  check for a replaced version on Google Drive) must outlive the
  daemon. `take_follow_up_changes` gives the engine one record of text
  for each piece (`Started`, then `Finished`); the engine stores it
  with the outcome of the transfer and hands it back through
  `resume_follow_ups` at the next start. Both calls run on the tick
  thread and read memory only. The record of a transfer is in the list
  before the step that ends it returns. Work that comes back must be
  safe to do twice, and must end one day: it reports `Finished` when
  it is done, and also when it can never be done. A record holds no
  token. The defaults owe nothing and take no record.
- **Writes with no recorded outcome.** A daemon can stop after a write
  landed and before it stored the outcome, so no follow-up record is
  left. At the next start the engine finds a cloud object with an
  op-id of this device and this profile that its index row does not
  hold, and calls
  `note_unrecorded_write(path, base_hash, content_hash, op_id)`: the
  base is what the index row held, the content is what that upload
  sent, from the record of the engine (what the object holds, when
  the engine has no record). A backend with follow-ups starts the work of that write
  there, and reports it as `Started`. The call runs on the tick
  thread and uses memory only; an id that the backend does not know
  is read later, on a worker. The call can come more than once for
  one write, so one write must never get its work twice. No call
  comes for bytes that another device or another program put there.
  The default does nothing. A new file has no index row, so it has a
  call of its own: `note_unrecorded_create(path, content_hash, op_id)`,
  one for each upload that the engine recorded for the path and whose
  outcome it never stored. It comes whatever object the path names,
  and also for an upload that made no object. A backend that owes
  work after a create starts it there, one time for one upload, and
  not for an upload that it ran itself in this daemon.
- **Root identity and moves.** `root_identity` reports a stable
  identity for the cloud root (a marker file the provider writes at
  `adopt_root`, or the backend's folder id) and never creates the root;
  `move_object` moves a file in one call when
  `supports_server_side_move`, refusing an occupied destination with
  `PreconditionFailed`. The call names the object as the engine last
  read it (`seen`, as for a deletion), and the backend moves that
  object and no other: with another one at the name it answers
  `NotFound`. Both feed safety paths (`data-flow.md` §Root
  identity, item 14 of §Local to remote), so their answers must be
  exact, never a best guess. A backend with folder ids also reports
  the ids of the folders on the way to the root (`root_ancestry`,
  from memory): the daemon holds one of two profiles on one local
  folder whose cloud roots hold each other. A backend where two
  folders in one folder can have one name answers `root_merge`: the
  device of a cloud root that the backend made later than another one
  of its path moves what it holds into the first one. It moves nothing
  out of the adopted root, and puts neither it nor a folder that holds
  it in the trash, while the engine passes no `may_act`. `UnderWay` is
  for a bounded time, and a step that fails is an error. The
  default answers `None`. A backend that keeps a
  trash for Vapor takes its retention through `set_deleted_retention`. Every transfer outcome carries the remote
  mtime when the backend has one.
- **Errors.** Map every failure to `ProviderErrorKind` (`Transient`,
  `RateLimited { retry_after }`, `Authentication`, `PreconditionFailed`,
  `NotFound`, `CloudRootUnavailable`, `StorageFull`, `DeviceFull`,
  `SourceChanged`, `StoreUnavailable`, `FolderGone`, `Permanent`). The
  retry policy never parses messages. A message must hold no text of a
  library and no body of an answer (`AGENTS.md` §6). Authentication
  errors name the command the user must run. A change that adds a kind
  lists in the pull request each `match` on the type that it checked,
  the `_` arms first: the compiler names none of them. `StorageFull` is
  "the cloud has no room": uploads wait and downloads go on.
  `DeviceFull` is "this device has no room for a download": a write of
  the payload maps through `ProviderError::download_write`, the download
  waits, and uploads go on. `SourceChanged` is "the file changed while
  it was read, or it is not the file that the upload was planned for":
  the transfer waits with no attempt spent until the file stays the
  same. `FolderGone` is "the folder that the write names as
  `folder_known` is not there": the write makes nothing, and its work
  waits for news of the folder.
- **Secrets.** Tokens only through `vapor_platform::SecretStore`, opened
  with `open_store` so the runtime directory's scope applies, keyed
  `auth.<profile>.<provider>.token`; never in `vapor.json`, the state DB,
  logs, support reports, or a command line.
- **Threads.** Provider calls run on worker threads; a provider must be
  `Send + Sync` and must not hold locks across network calls.

## Tests

- Unit tests for error mapping and path resolution.
- Offline HTTP tests through the injectable `HttpTransport` with
  scripted responses (rate limits, 401 and refresh, resumable upload
  resumption, ranged downloads, cursor expiry). No test touches the
  network. A backend with follow-ups tests a stop of the daemon: a new
  provider that takes the records back ends the work with the result
  it has with no stop, and a new provider that is told of a write or
  of a create with no recorded outcome does the work of it one time.
  An upload whose file is not what the request planned sends nothing
  that commits, in each form that the backend sends a file in. A test
  of another crate runs a provider on the scripted transport through
  the `scripted-transport` feature, under `[dev-dependencies]` only. A
  backend with ids tests a start: a new provider
  that got its ids back reports a renamed folder and a renamed file
  with both paths, and a removal by its path.
- Add the provider to `core/providers/tests/provider_contract.rs` when
  it can run against an in-memory backend.
- e2e stays on the filesystem provider by default. `./scripts/e2e.sh
  --provider gdrive` is a leg of the release gate, with a dedicated
  test account.
- A change to the Google Drive provider is checked with that account
  before it is reported as done: `./scripts/e2e.sh --provider gdrive`
  on the host, and a Tier VM guest with the Internet (`vapor-vm`) for
  what needs the installed app or two devices. Run the check without
  asking the owner: the account
  is there for it (`AGENTS.md` §9.8, §10.1). Never use the owner's own
  account.

## Docs and surfaces

- `provider::ALL` in `core/shared/src/constants.rs` and the Swift
  `Provider` mirror, so `provider = "<kind>"` validates and displays.
- `select_provider_for_profile` and `keeps_removed_files` in
  `core/providers/src/lib.rs`.
- Root `README.md` **Providers** row; `core/providers/README.md`;
  the onboarding and auth-operations docs; `.changelogs/<branch>.md`.
