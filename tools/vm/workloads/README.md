# Workloads for a manual guest

Scripts that use an installed Vapor hard, from inside a Tier VM guest,
and judge it from the outside: the two folders on disk, `vapor
status`, the state database (read-only), and the daemon log. They are
the tools of the heavy-user session of 2026-11-22. They are not a
tier and no script of the repository runs them; making them a run
that anyone can repeat is open work (`docs/tasks/core.md`).

They never ship, and they run only inside a guest. They kill the
daemon, move the sync roots away, and write to `~/Vapor`,
`~/CloudDrive`, and `~/.vapor` of the user they run as: on a machine
with a real install that is damage. `vt.py`, which the others import,
refuses to start on a Mac that is not a virtual machine and where the
read-only share of a guest is missing. `wl_npm.sh` asks for the share.

## How to run them

```sh
./scripts/vm.sh --guest --second            # a guest, in the place of the fresh guests
mkdir -p .vapor/vm/manual-<id>/tools
cp tools/vm/workloads/* .vapor/vm/manual-<id>/tools/   # the guest sees this folder
tools/vm/workloads/in-guest.sh 'vapor init --provider filesystem --local ~/Vapor --cloud ~/CloudDrive/Vapor'
tools/vm/workloads/in-guest.sh 'python3 "$R/tools/vt.py" mon start'
tools/vm/workloads/in-guest.sh 'cd ~; python3 "$R/tools/edge.py" run names'
./scripts/vm.sh --guest-stop
```

`.vapor/vm/manual-<id>/` is the directory the guest mounts read-write
as `/Volumes/My Shared Files/results` (`$R` in a command of
`in-guest.sh`). Reports and the sampler's CSV land in its `out/`.

The guest image has Python 3, git, node, npm, and sqlite3.

## What each one does

| File | What it does |
|---|---|
| `vt.py` | The helpers the others import. `st`: one line of state. `wait`: until the queue is empty and nothing was queued for 10 s; a queue that holds only intents that failed three times counts as settled and is listed as `stuck`. `compare`: the tree oracle, local root against cloud root by size and SHA-256. `mon start` and `mon stop`: a sampler of the daemon's CPU, memory, and queue. `logscan`: warnings and errors of the daemon log. |
| `edge.py` | Edge cases in both directions, in groups: `names` (88 names), `types` (sizes around 8 MiB, modes, links, special files, attributes, sparse files, bundles), `ops` (modify, delete, rename, fast sequences, a file that becomes a folder, out of the root and back), `bulk`. |
| `conflicts.py` | Two-sided cases, one after the other: an event with no new bytes on one side while an edit waits on the other, real conflicts (paused, stopped, live), delete against edit, renames on both sides, a file against a folder, alternating writes, an edit during a download, answering a question. |
| `lifecycle.py` | Pause and stop with changes on both sides, `kill -9` during uploads, a cloud folder that goes away, another folder at the local path, ignore rules that change. `LC-crash-loop` was not run in the session. |
| `case_rename.py` | A folder renamed by capitals only, then an edit, a child rename, and a delete inside it, with and without a wait between. |
| `folder_rename.py` | A folder of ten files is renamed, removed, or emptied on one side, with and without an ignored file in the folder of the other side. Says when the other side has the files under the new name and when its old folder is gone. Between the two roots of the filesystem provider, or between two local folders that sync through one cloud. |
| `copy_twin.py` | A synced file is copied on one side, with `cp -p` and with a plain `cp`. Says which of the two names each side holds, at each moment that changed. Same two setups. |
| `extras.py` | 200 MiB and 1 GiB files timed in both directions, `git init` with no commit, and the same tree on both sides before the first sync. |
| `wl_coding.py` | A person or an agent that writes code: a real git repository, saves the way editors save (in place, a temporary file and a rename, the JetBrains and Vim sequences), bursts over many files, commits, branch switches. It keeps a model of what it wrote and checks each file before it touches it again, so a sync that puts an older version back is caught in the act. `check` compares the model, the tree, and git on both sides. |
| `wl_mover.py` | A person who reorganizes a library: moves, folder renames, bulk renames, duplicates, deletes, out of the root and back, renames by capitals. `check` compares names without case and counts payloads. |
| `wl_npm.sh` | Real `npm ci`, `npm install`, `npm uninstall`, and `rm -rf node_modules` from an offline cache, with the time Vapor needs after each. |
| `latency.py` | Times one change at a time in both directions: a new file, an edit, a media file, a 5 MB file, a deletion, a rename. Between the two roots of the filesystem provider, or between two local folders that sync through one cloud. |
| `probe.py` | Saves one file every few seconds in each folder it is given and times its arrival on the other side. Run it next to a workload to see what a single save costs meanwhile. |
| `resolve_all.py` | One pass that answers every open question. |
| `drive_tests.py`, `drive_conflict.py` | Two profiles on one Google Drive folder, as two devices: first files, the time of one save from device to device, names, operations both ways, a git repository, a burst and its removal, and a conflict in five variants. The burst says when the queue of each profile went empty and when the second one saw its first change; the burst, its removal, and the first files give the requests of each profile, for each file, from `vapor status --json`. They need a guest with the Internet and the dedicated test account. |
| `drive_race.py` | Both devices edit one file at the same moment through Google Drive, many times, and says for each file whether both edits are on both devices. With `--files 1` both uploads land inside one round trip, which is the case the `~conflict-replaced` copy is for; `--size` makes the versions large enough to go in chunks. |
| `drive_kills.py` | One device saves files in turn through Google Drive while its daemon is killed with SIGKILL at random saves, and the second profile only reads. After some of the kills the file just saved is deleted while no daemon runs. Says how many saves, kills, and deletions there were, whether a deleted file came back, how many copies are named after the device or `replaced`, and for each file whether the name holds its last save on the device and in the cloud. Both must be true for every file, with no copy. |
| `drive_saves.py` | One device saves a file again, in place and with the same size, while Vapor sends it to Google Drive, and the second profile only reads. Each block of a save starts with the number of the save. `run` says how many uploads waited for the file, which saves reached the second folder, and whether a version arrived there that is no whole save; both folders must end with the last save and no copy. `--keep-time` puts the modification time back after every second save, so only the bytes show that save. `versions` reads the list of versions that Drive keeps for the file and compares each one with the checksums of the saves: a version that is no save is a mix, and the tool says which saves it holds. `session` asks Drive whether a DELETE of the address of an upload session ends it. `versions` and `session` read the sign-in on stdin. |
| `drive_kill_create.py` | The daemon of one device is killed after its upload of a new file is in Google Drive and before it stored anything about that upload. The script takes the write lock of the state database at the moment the upload leaves, so no tick can save, kills the daemon when Drive shows the object, and gives the lock back; it writes nothing to the database. It then makes an equal object under that name, dated a second earlier, as a second device would. The new daemon must put the object of the device in the trash. Says from the state database which kills came in time; a run with none fails. It reads the sign-in on stdin. |
| `drive_versions.py` | The check after an overwrite in Google Drive knows the two versions of its upload by their ids. `ids` asks Drive, with the requests of the provider, whether the last look at a file and the answer of an overwrite name their versions: for one writer, for the last chunk of an upload in chunks, for two writers at one moment, and for a content that is written again. `run` makes the four cases that only an id can tell apart, with the installed daemon: it stops the daemon and its supervisor the moment the record of the check holds the id of the upload, compares the ids of the record with the versions that Drive lists, writes to the file as other writers do, and kills the daemon, so the next one runs the check from the record. Two more cases, `lost` and `lost-back`, test a write that left no record of its outcome: the script stops and kills the daemon in a large upload the moment its record is in the state database, writes in its place a write of another device and then the upload with the op-id of the record, and writes over it later, with the tag of another device or with the base and the tag kept. The four cases must end with the `~conflict-replaced` copy of the right version in the cloud folder and in both local folders. The two others must end with two such copies: the write of the other device, which the lost upload replaced unseen, and the lost upload, which the later write replaced. A round whose check ended before the daemon stopped, whose daemon was gone before the kill or stored a check of the upload, or whose upload landed before the kill, is not counted. It reads the sign-in on stdin. |
| `drive_deletions.py` | A deletion that compares what it takes out of Google Drive, and that left the end of its comparison to the next daemon: a lost answer, a way back that failed, or a stop. For each case the script syncs a file to both profiles, stops the daemon, deletes the file in the folder of `main`, puts the object in the trash of Drive as the request of the deletion does, and stores the record that the deletion leaves in the state database. Before the request another device saved the file (`back`), saved it and made a new file under the name after it (`copy`), did nothing (`seen`), or the object left the trash for good (`gone`). In `folder` the file is in a folder that the user deleted on the device, another device saved the file, and the deletion of the folder sent it to the trash too. After the start the version must be back under its name, back as a `~conflict-replaced-<ms>` copy next to the new file, still in the trash, gone with one WARNING, or back in a new folder of its path, in the cloud and in both folders, and the record must have ended. It reads the sign-in on stdin. |
| `drive_probe.py` | Asks the Drive API of the test account the questions the provider answers from the API documents, with the requests the provider sends: one line for each fact, `HOLDS` or `BREAKS`. `race` and `extra` print what Drive does that no code depends on; `extra` also asks whether a resumable upload through API version 2 checks its `If-Match` condition at the last chunk. `measure` prints the figures that the check for a replaced version goes by, one line of JSON for each: the order of the list of a file's versions (`order`), how soon a version is in that list (`lag`), how long a commit takes (`commit`, and `slow` for a body that is sent slowly), the second property of a move (`marker`), and what a read says of a file that moved or is in the trash (`place`). `cloud` changes a file of the synced folder as another program does (a new time with no new bytes, a new name, new bytes with an old time), and makes a file with a name as it is given (`create`, for a name with a `/` in it) or renames a child by its exact name (`rename-child`). It reads the sign-in on stdin and works in a folder of its own, which it puts in the trash of the account. |
| `drive_twins.py` | Two devices that make the same new file or folder in Google Drive at the same moment. `seed` writes a tree on one device and waits for it on the other; `recreate` answers the question about a cloud root in the trash for both profiles in the same moment, so both fill the new folder at once; `same` pauses Vapor, writes one new tree into both local folders, and resumes, so both devices upload it at the same moment; `watch` reads the cloud folder until no name holds two objects, and prints what both devices say at the end. `twin` makes the later one of two on purpose: the moment an upload of one device is in Drive, the script pauses Vapor, makes an equal object with the tag of an upload under its name, dated a second earlier, and resumes, and checks that the device puts its own object in the trash. It makes that object only while the device still owes the check of its create, which it reads in the state database. `before` makes two objects of one name with other content, the second one older by its time and with the higher id, and says whether both devices took the content of the older one while both objects stay in Drive. `measure` prints what the check after a create goes by, one line of JSON for each: which time Drive gives a new object (for one request, for a session whose bytes go later, for a slow body), whether a read of a name shows an object the moment its create is answered, and whether the device of the later one of two objects sees the first one at its first read. `watch`, `before`, `twin`, and `measure` read the sign-in on stdin. |
| `inspect_tls.sh` | A network that inspects TLS, for the real check of the HTTP transport (`docs/development/vm-verification.md`, "A network that inspects TLS"): an authority of its own, a proxy auto-configuration script on a local server, and `vapor-inspecting-proxy`, which records the host, the time, and the byte counts of each tunnel. `route` sets the script in the network settings of the guest, and `trust` makes the system trust the authority. It ends at its first line outside a guest. |
| `presence.swift` | Posts a small pointer move every few seconds, so macOS counts a user at the device and the daemon runs `Throttled`. |
| `disk_leaves.py` | A disk image over the folder `docs` of `~/Vapor` (`local`) or of the cloud folder (`cloud`), with the installed daemon. The other side edits a file while the disk hides it, and the disk leaves. Says whether the edit reached the side of the disk with no `vapor reconcile` and how fast, and whether a file that the user removes there afterwards leaves the other side and stays gone. |
| `disks.sh` | Host side: builds the test binaries of `vapor-platform` and `vapor-daemon`, copies them next to the tools, and runs their `in_a_guest` tests in the guest. These attach real disk images: a disk mounted in a folder as the trash takes it, on the volume of the folder and before a copy to another volume, a purge of an item that holds a disk, a removal that meets a disk, and the folders and the staged file of an upload under a disk. They refuse to run on a Mac that is not a virtual machine. |
| `in-guest.sh`, `monstat.py` | Host side: run a command in the manual guest (with `STDIN=1`, on the host's stdin), and summarize the sampler's CSV. |
| `sign_in.py` | Host side: prints the sign-in of the Drive test account from the gitignored `.env`, for a pipe into the guest. It refuses a terminal. |

## What they need that the repository does not hold

- **The npm cache.** `wl_npm.sh setup` unpacks
  `$R/fixtures/npm-cache.tar` and copies `$R/fixtures/webapp/`
  (`package.json`, `package-lock.json`). Make them on the host, with a
  network, in a scratch directory: `npm install --cache <dir>
  --ignore-scripts <packages>`, then `tar -cf npm-cache.tar -C
  <parent> npm-cache`. The session used react, vite, vitest,
  typescript, eslint, and a few more: 10 493 files, 126 MB installed.
- **`presence`.** Build it on the host and copy it next to the tools:
  `swiftc -O -o presence presence.swift`.
- **Google Drive.** A guest with `--internet` and a build that carries
  the OAuth client (`.env`). The sign-in of the test account is in the
  same `.env` as `VAPOR_E2E_GDRIVE_TOKEN`, and it reaches a command of
  the guest on stdin only:

  ```sh
  D=/VaporE2E-<run>/sync       # a folder of its own for each session
  tools/vm/workloads/sign_in.py | STDIN=1 tools/vm/workloads/in-guest.sh "vapor init --provider gdrive --local ~/VaporDrive --cloud $D --token - --auto-launch on --json"
  tools/vm/workloads/in-guest.sh "vapor profiles add --id second --provider gdrive --local ~/VaporDrive2 --cloud $D --json"
  tools/vm/workloads/sign_in.py | STDIN=1 tools/vm/workloads/in-guest.sh 'vapor auth login --profile second --token -'
  tools/vm/workloads/in-guest.sh 'vapor service restart'
  tools/vm/workloads/sign_in.py probe | STDIN=1 tools/vm/workloads/in-guest.sh 'python3 "$R/tools/drive_probe.py"'
  ```

  The Drive workloads expect these two profiles, one on `~/VaporDrive`
  and one on `~/VaporDrive2`, on one Drive folder: two devices, as far
  as Drive can tell. The daemon's binary writes the sign-in to the
  keychain, so the daemon reads it with no further step. Never the
  owner's own account, and never the token in an argument or a file of
  the shared folder. At the end of a session, `drive_probe.py cloud
  trash /VaporE2E-<run>` puts its folder in the trash of the account.

## Limits

- A case states what it expects in words; read a `FAIL` before you
  believe it. Two "failures" of the session were the tools: a rerun in
  the same folder made a second conflict copy, and a blind write into
  the cloud folder 0.25 s after an upload is last writer wins, not a
  lost edit.
- `vt.py wait` reads one profile: the implicit one, or the one named
  by `VT_PROFILE`.
- A change from the cloud side takes seconds to arrive, and a minute
  with `presence` running. A check that runs right after `wait` can
  come before it.
- `wl_coding.py` takes the tree as its model after each branch switch.
  A version that sync put back just before a switch is committed with
  the rest and is not reported.
- The daemon does not show a folder that waits for its deferred scan
  as queued work, so `wait` can return before a burst has started to
  move. Compare the trees, do not trust the quiet.
