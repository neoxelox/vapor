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

## From the first real sync

The first sync of a large real folder with Google Drive, on `1.0.0-alpha.2` and
2026-12-28. The cloud held an older copy of it. Nothing was lost. It was slow,
it stood still two times, and it asked too much.
The order is in `README.md` ("What the first real sync found"). A task that
says "design first" has more than one good answer: it goes through the
`vapor-design` skill with the owner.

- [ ] TR-39 (test) Prove that very active git repositories survive the sync (owner, 2026-12-29).
      In a Tier VM guest with the installed product, against a cloud folder on a disk and against
      Google Drive with the test account, with a user at the device and idle, with one device and
      with two. Several repositories work at the same time: commits, branches, merges, rebases,
      stashes, worktrees, `gc`, `repack`, tags, refs that agent tools write, files that live some
      milliseconds, a rename over a file, locks, a large checkout, and a clone. Also with a
      daemon that is killed, a lost connection, and an update of Vapor in the middle. Each
      repository has a control: the same work with the same dates outside the synced folder. What
      must hold: the commit ids, the index, and the work tree are those of the control; `git fsck
      --full` is clean on this device, in the cloud copy, and on the second device; both sides
      are equal file by file; no conflict copy, no question, and no download into the device that
      works; git never fails because of Vapor; the queue ends; and other files still sync
      meanwhile, within a limit that the test sets. A short form is a scenario of Tier E2E, and a
      long form is a cell of the soak with random git work. An older check in a sandbox was green
      for three rounds of such work with a cloud folder on a disk. Done when both forms run in
      the gate, and the long one ran a night with no fault. 2026-12-29.
- [ ] TR-38 (improvement) Review the whole way of a change with the owner, and make it much
      faster: which tests there are, where each one runs, how long it takes, and what repeats,
      while somebody develops, for a pull request, and for a release (owner, 2026-12-27 and
      2026-12-29, as soon as possible). Measured on 2026-12-27: a release took about 6 hours, and
      the same code was tested up to four times. A pull request is green after about 36 minutes,
      and 20 of them are the end-to-end tests on macOS, which wait for the unit tests. The app
      tests in a guest take 75 minutes, and one of the two guest places is empty for 50 of them.
      Decided: each version is tested one time, the tag comes last, a small repair repeats only
      what it can touch, and no run changes, loads, or litters the Mac of a contributor. Decided
      on 2026-12-29: a trial of the app tests on throwaway Macs of GitHub (it is over, and the
      owner decides if the suite moves there), a commit runs no test on the Mac, the daemon
      tells the app what changed, each release gets a random search of 300,000 programs on
      GitHub, and the large search is a fixed step between releases. The Google Drive tests
      stay off GitHub, because its logs are public, and a check looks for private words before
      each upload. The decisions and what is built are in
      `docs/specs/2026-12-27-fast-tests.md`: a commit runs no test, and no full local run
      comes before a pull request. A pull request needed 29.7 minutes of work before
      2026-12-29, and about 14 after it, without the wait for a free Mac. The app tests use
      both guest places to the end, and take 41 minutes and not 72. Left for a pull request:
      the wait for a Mac, and the compile. Left for the app tests: the owner's word on the
      throwaway Macs. Done when a pull request is green in about 12 minutes, a release takes
      about 95 minutes, and the list of all tests is the same before and after. 2026-12-29.
- [ ] P-345 (improvement) Design with the owner, and build, updates from inside Vapor (owner,
      2026-12-26). It comes in `1.0.0-alpha.4`, after the repairs and the faster releases of
      `1.0.0-alpha.3` (owner, 2026-12-29). A button in the app finds the newest version,
      downloads it, installs it, and restarts Vapor, and `vapor update` does the same. Decided:
      the way by hand stays, Vapor looks one time an hour, only a release with a file for this
      platform and processor counts, and a setting offers experimental versions. Open: who signs
      an update and where the key lives, whether that setting starts on for a prerelease, how the
      app says that a version is there, the password of macOS at each update, and a switch for
      the look. It changes "no automatic update and no update check" in `AGENTS.md` §7.5. An
      update by hand keeps everything but the sign-in of Google Drive, which a version with no
      signature asks for again, and the scenarios V169 to V172 prove it. Done when a Tier VM guest updates from the prerelease before with one button, keeps its folders,
      settings, and sync index, and installs nothing when the signature is wrong. 2026-12-29.
- [ ] P-435 (speed) Let a scan go as fast as the measured limits permit, also while somebody
      uses the device. A scan asks the cloud for one folder after the other. How many it asks
      for at one time is a fixed number for each state: 8 in `Idle`, 4 in `Light`, and 1 in
      `Throttled` (`listings_in_flight` in `core/daemon/src/runtime.rs`). A person at the
      device gives `Throttled`.
      Measured on 2026-12-31 on a real install of `1.0.0-alpha.3` with a large folder in
      Google Drive: about 14 folders a second on an idle Mac, and about 1 a second while
      somebody used it. The processor was at 1 % then, with a limit of 15 %, and the link
      carried almost nothing. So a scan of everything takes hours in the time in which a
      person works. The last third of that scan ran on an idle Mac and still took about 28
      minutes, so the rate in `Idle` is worth a look too.
      The ceilings are measured limits, and more room means a higher rate (owner,
      2026-11-14). A state still makes a scan slower, and never stops it. What to look at:
      take the number of listings from what the daemon uses of its processor time and of the
      link, and not from the state alone. The cost of one listing is mostly the wait for the
      answer. A limit of the provider stays above it: a cloud that asks for fewer requests
      gets one at a time, as today.
      From reading the code, and not measured:
      - The number alone does not help in full. A scan needs a planner place and a read token,
        and `Throttled` has one of each. After each 500 ms the scan gives them back for a tick
        at least, and other work can hold them for a whole request. So look at the turns of
        the scan too.
      - Only transfers count in the measure of the link (`core/daemon/src/provider_jobs.rs`).
        Let the listings count first.
      - `Throttled` also comes from heat, Low Power Mode, a busy processor, a slow link, and
        errors of the network. More listings are for a user at the device. Decide each other
        cause alone.
      Done when a scan in `Throttled` goes several times as fast on a cloud whose answers
      take a second, with other work in the queue, when the daemon stays under each of its
      ceilings in that test, and when the rate falls as soon as the processor or the link has
      less room. 2026-12-31.
- [ ] P-436 (speed) End a waiting scan of a folder when the scan of everything has compared that
      folder. What names a commit (a branch, the index, a reflog, `HEAD`) waits until no object
      of its repository is on its way, and a folder of the repository that a scan has still to
      list counts as "on its way" (`docs/architecture/data-flow.md`, "The order in a git
      repository").
      Seen on the same install as P-435, and read in its log. About 1,900 small files of one
      repository stood still for about 40 minutes:
      1. While a scan of everything ran, a burst of changes came in its `.git`. For each
         folder of `objects` with more events than one folder takes, a scan of that folder went
         into the queue.
      2. The transfers of that repository ended. All other files of it waited then "for the
         other files of its git repository".
      3. About 5 minutes later the scan of everything passed `objects` there. The files still
         waited, because the scans of the folders were still in the queue. All were due, and
         none could start: the queue runs one scan at a time.
      4. After about 34 minutes more the scan of everything ended. The waiting scans ran in
         about a minute, and then the files went, about 1,000 in the first minute.
      So each waiting scan was for a folder that the scan of everything had compared already.
      **What the order protects comes first.** A branch in the cloud before its commit makes a
      copy that git refuses to work with. A branch before its index lets the next commit of
      another device take that commit back.
      The idea, not tried: when the scan of everything has compared a folder, a scan of that
      folder that was queued before is done with it. It has to prove:
      - **A change after that moment keeps its scan.** The time that counts is the one of the
        last report in the waiting row, and not the one at which the row was made. It must be
        before the scan asked for the list of the folder, on both sides.
      - A waiting scan covers a folder with all that is in it. So it ends only when each folder
        below was compared too, each with no error. A folder that was left out keeps its scan.
      - The row goes in the same write as the work that the comparison found. Else a stop of
        Vapor in between forgets both.
      Two gaps are there today, and this idea does not cause them. The order looks at one
      `.git`, so it does not know a repository that borrows the objects of another one
      (`objects/info/alternates`), and a submodule with a `.git` folder of its own counts as
      another repository.
      Done when a test queues scans of folders in `objects` during a scan of everything, and
      the branch goes as soon as that scan passed the repository, and not at its end. The test
      is red on `main`. A second one writes an object after the scan passed its folder, stops
      Vapor at each step, and never finds a branch in the cloud without its commit. 2026-12-31.

## Sync engine

No open task.

## Providers

No open task.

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
- [ ] P-350 The Windows form of `AppMessages`
      (`core/platform/src/app_messages`), with the Windows app: a message with
      no content that tells the app to read again. Today it sends nothing.
      Done when the contract body passes on Windows and the app shows a
      change with no timer. 2026-12-29.
- [ ] P-360 The Windows form of `KeepAwake` (`core/platform/src/keep_awake`):
      the device does not go to sleep while files move and it is plugged in,
      and the screen can go off (`SetThreadExecutionState` or a power
      request). Today it says that it cannot. Done when the contract body
      passes on Windows and the hold ends with the process, also after a
      kill. 2026-12-29.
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
      `fs_ops::OpenFolder` goes by the path on Windows: a cloud folder
      that another one replaces between the look and a move or a
      deletion is not noticed. It needs `NtSetInformationFile` with the
      handle of the root (`FILE_RENAME_INFORMATION.RootDirectory`), and
      `fs_ops::FileStamp` needs the file id. `fs_ops::is_on_a_shared_volume`
      says "shared" for each volume until it asks `GetDriveTypeW`.
      `fs_ops::what_tells_a_folder` says nothing on Windows yet, so a new
      folder at the place of a moved one goes by its files there, and the
      tests for a volume that tells folders apart check nothing.
- [ ] C6-7 `core/platform/process/windows.rs`: `SetConsoleCtrlHandler` for
      interactive; `SERVICE_STOP` via `windows-service` for service runs;
      `WM_ENDSESSION` for logout.
- [ ] P-100 Let the user rename or move a folder while Vapor reads a file
      in it. Windows renames no folder that holds an open file, so the
      Explorer refuses with "Access is denied" while Vapor hashes or sends
      a file of the folder. macOS and Linux have no such rule.
      - Seen: in a test that renames a folder during a download. The look
        at a file next to the new one was still open on the Windows runner
        (`step_waiting_for_hash` in `executor.rs` opens the file and gives
        it to a worker).
      - Done when: Vapor opens the files that it reads so that a rename of
        their folder goes through, or gives the file up when somebody asks
        for the rename, and a test on Windows renames a folder while a
        file in it is hashed and while one is sent.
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
      settings of the user, into `ProxySettings::https_proxy`, with
      the auto-configuration script that they name, run by
      `ProxySettings::run_script` (`WinHttpGetProxyForUrl`), and with
      WPAD when the settings ask the device to find the script. It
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
- [ ] C6-17 `core/platform/open_files` on Windows: the Restart Manager
      (`RmRegisterResources`, `RmGetList`) says which program has a file
      open. Until then nobody can be asked there, so an old version that a
      new one from the cloud replaced goes to the trash each time, and with
      the trash off a look at its size and its times is all there is. What
      a program writes into it after that look is lost.
      - Done when: the contract test of the trait runs against the native
        implementation, and a file that is mapped to write counts.
- [ ] PL-14 The NTFS file id of a folder on Windows, into
      `fs_ops::node_of_metadata`. It reports none today, so the
      `filesystem` provider pairs no folder that gets another name in
      a cloud folder on a disk there: the device moves the files one by
      one, with no transfer, and a folder with a file that only this
      device holds stays under the old name. A local root with no
      marker is known by its creation time alone there, so two folders
      that one clock step or a copy tool gives one time read as one
      root. NTFS tunneling does the same: a folder made at a path
      within 15 seconds of the removal of another one there gets its
      creation time. macOS and Linux read the device and the inode.
- [ ] P-84 The volume serial of a local root on Windows
      (`GetVolumeInformationByHandleW`), into `fs_ops::volume_mark`,
      which gives none there, as the identity of a top folder
      with no creation time: the root of a FAT or exFAT drive. Such a
      folder that takes no marker (a read-only drive, or a full one at
      the first contact) has nothing else that tells it from another
      drive at its letter, so its profile holds until the drive takes
      the marker. Found by the review of the pull request,
      2026-12-13.
- [ ] P-87 The mark and the creation time of a card on a Linux host.
      Check that `fs_ops::volume_mark` finds the mark of a FAT and of
      an exFAT volume in `/dev/disk/by-uuid`, and which creation time
      Linux gives the top folder of an exFAT volume. If that is the
      time of the mount, the folder reads as another one at each mount,
      and such a folder is known by its mark first. No card is
      connected on the CI runner: its test reads only `/`, so the Linux
      read of the mark is checked by unit tests only. Before a Linux
      surface ships, check it on a Linux host with a real card, and
      with a bind mount of a folder inside a volume, which has no mark.
      Measure the time of one read there too. Found by the plan of the
      volume mark and its review, 2026-12-14.
- [ ] C6-11 The Windows installers, `Vapor-windows-x64` and
      `Vapor-windows-arm64`, as a `package (windows)` entry of
      `release.yml`. One installer holds the app, `vapord.exe`, and
      `vapor.exe`; the CLI gets a directory of its own, because
      `Vapor.exe` cannot share one with it on a filesystem that ignores
      case, and the installer puts that directory on the `PATH`. It
      carries the two notice files of the Mac app: the notices of the
      Rust crates of its target, from `tools/notices`, and the notices
      of the Rust standard library, `COPYRIGHT-library.html` of the
      toolchain (`docs/plans/core.md` §6). Open with it: `.msi` or
      `.msix`, which follows the UI toolkit of the app, and how the
      supervisor hands over to a new build after an update
      (`docs/specs/2026-11-21-platform-release-assets.md`).

### Linux (native traits in; not a shipping surface yet)

Every `core/platform` trait has a Linux implementation that the daemon
and the CLI consume, verified by Tier 1 and the e2e harness on Linux
runners. What remains before Linux ships a surface:

- [ ] P-349 The Linux form of `AppMessages`
      (`core/platform/src/app_messages`), with the Linux app: a message with no
      content that tells the app to read again. The session bus has signals,
      and a host with no session has no app that would listen. Today it sends
      nothing. Done when the contract body passes on Linux and the app shows
      a change with no timer. 2026-12-29.
- [ ] P-359 The Linux form of `KeepAwake` (`core/platform/src/keep_awake`):
      the device does not go to sleep while files move and it is plugged in,
      and the screen can go off. An inhibitor lock of `logind` on idle ends
      with the process that holds its file. A host with no `logind` gets no
      hold. Today it says that it cannot. Done when the contract body passes
      on Linux and the hold ends after a kill. 2026-12-29.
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
      `PATH`, as the macOS one does. A package carries the two notice
      files of the Mac app: the notices of the Rust crates of its
      target, from `tools/notices`, and the notices of the Rust standard
      library, `COPYRIGHT-library.html` of the toolchain
      (`docs/plans/core.md` §6). Open with it: where `vapord` goes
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
- [ ] P-109 A rename that refuses a taken name and removes nothing of a
      program, where the system or the volume has no such call. The way
      out of `fs_ops::atomic_noclobber_rename` on Windows, and on a Linux
      volume with no `RENAME_NOREPLACE`, makes a hard link under the new
      name and then removes the old name. A program that saves a file
      under the old name between the two loses that file: it is not on
      this device, not in the cloud, and not in the trash.
      - Where: `link_based_noclobber`. Each removal of a synced file, with
        the trash on or off, and the answer `keep-both`.
      - Done when: the old name goes only while it is still the file of
        the link, in one call, or the system has a call for the whole
        rename (`MoveFileExW` on Windows, C6-13). A test saves a file
        between the two steps and finds it. Before the first package for
        Windows or Linux.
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
- [ ] PL-16 Read the proxy of a Linux desktop. GNOME keeps it in the
      `org.gnome.system.proxy` settings, and KDE in `kioslaverc`: no
      proxy, a proxy with a fixed address, or the address of an
      auto-configuration script. `ProxySettings` reports none on Linux
      today, so only the environment of the service is followed. A
      script needs a JavaScript engine to run it, which Linux does not
      ship: which one, and its size, is a question for the owner when
      the task starts.
- The e2e scenario of the `vapor service` round-trip against a real
  `systemctl --user` session (`cli.md` L2-6) and the rest of the Linux
  soak (TR-10).

## Tests and tools

- [ ] TR-10 The rest of the Linux soak: a `tmpfs`-backed cloud volume
      for the disk-full fault (the only cell still macOS-only in
      `soak.yml`), cgroup CPU and memory limits, Linux budgets for
      `perf.yml`, and a run of the Google Drive soak mode on Linux,
      which has run on macOS only.

## After the first release

Tasks that will be done, and that do not hold the first release. The word
after each id is the kind of the task (`README.md`). What a user can
notice comes first, then speed, then the rest.

### A file goes to a trash, or a version can be lost

Google Drive keeps a file in its trash for 30 days. Vapor's trash, on this
device and in a cloud folder on a disk, keeps one for 7 days by default
(`trash.retentionDays`), and for less time when the disk is full. With
Vapor's trash off, such a file is gone at once.

- [ ] P-280 (fault) Delete an upload of this device that was never recorded only
      when the user really removed its file. Vapor finds an object in the cloud
      at a path where this device has no file, and the object is exactly what an
      upload of this device sent. It takes that for a removal by the user and
      deletes the object ("Deleting a cloud file that an upload of this device
      sent and never recorded", in the plan of a deletion in
      `core/daemon/src/executor.rs`). But the file of the user stands at another
      path, and only its name or its folder changed. A moment later the feed
      reports the deletion, and Vapor removes the file of the user as well
      ("Moved a file Vapor removed on this device to the trash", reason
      `cloud-delete`).
      What a user sees: a new file is gone on both sides, with no word about it.
      It is in the trash of the device and in the trash of Google Drive.
      Three orders:
      1. 165031803. The user makes a folder with two files. The request of the
         second upload is on its way when Vapor restarts, and the user renames
         the folder. After the start Vapor deletes that object under the old name
         of the folder, and the answer comes late. In between it moves the folder
         in the cloud, with the object in it, and drops the upload under the new
         name because the cloud holds the file. Then the deletion takes effect.
      2. 168012067 and 2201042584. The user renames `lib/b` and makes a new `lib/b`
         with a new file. The rename in the cloud gets no answer and takes effect some
         seconds later, so the upload of the new file lands in the old folder. The feed
         tells of the new name before the upload has its last answer. Vapor moves the
         index rows of the folder to the new name then, and with them the record of the
         upload (`move_rows` in `core/daemon/src/remote_move.rs`). The file itself is
         still at the old name. Vapor finds a record and no file at the new name, takes
         the file for removed, and deletes its object. The last answer gives the file a
         row at the old name. Its object is gone, so the file goes on the device too.
         Forced on 2026-12-30: red in each of 3 runs on `main`, and in each of 3 on
         alpha.2. The test gives the rename to the cloud 6 seconds late and holds three
         requests: the upload until the rename is there, and then for 15 seconds its last
         question (about the folders `b` and `lib`) and each look for the name `b-h0`.
         The smallest repair is not enough, and it is not built. It was tried on that
         day: the record of an upload stays at the old name when its file is there and
         not at the new one (11 lines at that place). Three orders, each forced with the
         rename 6 seconds late:
         - The new file has a new name, and the renamed folder stays. Without the repair
           the file is lost. With it the file is in the renamed folder (P-292).
         - The same, and the user removes the renamed folder 2 or 20 seconds later, as a
           package tool does. The file is lost without the repair and with it.
         - The new file has the name of an old one (P-330). It is lost without the repair
           and with it.
         In the last two the end is another one: the cloud object of the new file is in
         the renamed folder, and Vapor takes that for a removal ("Cloud copy is gone and
         the local copy is unchanged since the last sync"). The file is in the trash of
         the device.
         An idea for one rule for this order, P-292, and P-330, not tried: when a late
         rename of this device moves a folder, a file that the user has in the new
         folder does not follow it, and goes up again under its own name.
      3. 18081144, order 20567710. Only this device works. The user moves the folder
         `lib/b` to `src/h0`. The request goes out, its answer never comes, and the
         device sleeps. The user gives `src` the name `src-h1`. Vapor forgets the
         open move ("the folder under the new name is no longer what the index
         describes") and works file by file. The folder had moved in the cloud after
         all, so the object that Vapor deletes under the old name ("Removed from the
         cloud", "it was deleted on this device") is `src-h1/h0/index.js`, which the
         user still has. The words: `18081144:20567710:8000:true4:all:3-72-Asleep-kept`.
      `main` of 2026-12-25 (`9adf73678`) still has the first order. This one is red
      each time, so it is the program to try a repair with:
      `165031803:165031803:0:true4:all`. The second order did not come again in
      5 000 orders of its program, and one time in the list of old red programs
      (`10040682:24286963:0:true4:all`). The third one is 1 of 1 177 orders there.
      Seen in 2 of 2 553 621 new random programs, both in the 679 621 where one of
      four writes gets no answer. No program of the usual share has it.
      Again on 2026-12-30 (`8e55156bf`): the second order one time in 691 309 programs where
      one of four writes gets no answer (program 2201042584), and never in 1 033 047 programs
      of the usual share.
      An idea for the other two orders, from the logs only: before such a
      deletion, look for the file of that upload at another path on this device,
      by its number on the volume or by the record of the upload, and move the
      record there instead.
      Done when a forced test for each order keeps the file on both sides, and
      another test removes the file for real and the object still goes. 2026-12-25.
- [ ] P-405 (fault) Give no name to a commit that the user took back. The order:
      1. This device sent a branch, and a `git reset` moves it back here.
      2. The worker for an old copy starts before the branch went up. The cloud still has it as
         it synced last, so this device wins, which is right (`side_of` with `last.had`).
      3. The old commit gets the ref `refs/remotes/cloud/<name>`, although the reflog here names
         it. `side_in_doubt` looks into the reflog for that, and this way does not.
      A branch that the user deleted in step 1 leaves such a name too, and then only the reflog
      of `HEAD` still has its commit (found in the code, not seen in a run).
      What a user sees: one branch `cloud/<name>` too many, which they can remove. Nothing is
      lost. Seen in 2 of 9 rounds of an update while git worked (V216), with 5 or 6 repositories
      each. In doubt a commit keeps its name, so the repair needs the reflog as evidence. Done
      when a forced test has a commit in the reflog and one that is nowhere, and only the second
      one gets a ref. 2026-12-30.
- [ ] P-322 (fault) Let no transfer of a one-way mirror land after the user paused it.
      A pause stops new work only. A transfer that runs goes to its end, and in a
      mirror it replaces what is at its path. The order:
      1. A profile is a confirmed `pull-only` mirror. Another device changed
         `a.txt`, and this device downloads it.
      2. `vapor pause`, or Pause in the app. The command says yes, and the status
         says "Paused".
      3. The user edits `a.txt` on this device and saves it.
      4. The download ends. It lands over the edit.
      What a user sees: the profile is paused, and the text that they just saved is
      gone. It is on no side, in no trash, and in no conflict copy, because an
      overwrite of a mirror has no undo. The time for it is the rest of the
      transfer: a moment for a small file, minutes for a large one or a slow link.
      The user has to save the same file that comes down. The mirror would replace
      that text at the `resume` too, so it is a loss for a user who pauses to
      change the mode to `two-way` first. That is the way to keep an edit.
      In a `push-only` mirror the same happens on the cloud side: an upload that
      runs at the pause replaces a text that another device saved after it.
      `two-way` keeps both texts, and changes nothing here.
      Found by reading the code, not run yet: `executor.rs`, the end of
      `DownloadRunning`, renames the payload over the file when the mode is not
      `two-way`, and does not ask about the pause. `runtime.rs` says at the pause
      that work in flight runs to completion.
      A way to do it, for a profile that is not `two-way` and that the user paused:
      - A download that ends does not land. Its payload goes, and its intent goes
        back to the queue. That costs no try, and the pause itself keeps the
        intent there. The bytes come down again after the `resume`.
      - An upload that runs stops at its next step and goes back to the queue too.
        The plan after the `resume` looks at the cloud again. One that is in its
        last step still lands. That is a limit to write down.
      Do not keep the download in its place as `DownloadHeld` does for a read of
      the ignore files. That state keeps its permit, so a paused profile could
      hold the place of another one for hours.
      A change of the mode needs nothing more: it ends the runtime, and a transfer
      that has not landed goes with it.
      Done when a test for each mirror holds a transfer, pauses, changes the file on
      the side that it goes to, and lets it go. The text stays while the pause
      lasts, and it stays after a change to `two-way` and a `resume`. Red before
      the repair. A `resume` with no change of the mode still ends as a mirror.
      The line about the pause in `docs/architecture/data-flow.md` says the
      difference. 2026-12-27.
- [ ] P-330 (fault) Keep the text of a file when a slow upload of another file
      lands over it and Vapor hears of the new name of the object only after that.
      Google Drive only. When the index knows the new name at the answer of the
      upload, that is P-282. The first face: the user renames a folder
      (`lib/b` to `act-moved`) and makes a new `lib/b` with a new `index.js` at
      once. At the end `act-moved/index.js` has the text of the new file, on both
      sides, with no word about it. Its old text is only in the version history
      of Google Drive. In most cases the new file is not at `lib/b/index.js` any
      more either: Vapor takes it for removed in the cloud and moves it to the
      trash of the device.
      The order:
      1. The request of the rename gets no answer. Google Drive makes it some
         seconds later.
      2. Vapor plans the upload of the new `lib/b/index.js`. The row of that path
         still names the old object, so the upload goes for that object.
      3. The rename lands. The old object is `act-moved/index.js` now.
      4. The upload lands in it, over the old text. The answer has the same name
         and the same folder id, and the index does not know the new place yet,
         so nothing looks wrong.
      5. The planner looks at `act-moved/index.js`. The file here is as it was
         synced, and the object has another text. So the new text comes down over
         the old one ("Remote changed while the local copy stayed at the last
         sync; downloading instead of uploading").
      Seen in random programs that rename a folder and make a new one with its old
      name: in 3 of 11 274 with the repair of the slow upload (1201002033,
      1201004026, 1202000496) and in 2 of 10 406 before it. An older one: 1 of
      5 000 orders of 168012067 (order 823277641).
      The second face, with one file: the user lets two files trade their names,
      and another device lets them trade in the cloud too. The look at the new
      name goes out before the upload lands, and its answer comes right after the
      one of the upload. So the index gets the old text for an object that has the
      new one, and the next news of the object brings the new text down over the
      old one. From one log and from reading the code. Seen in 30 of 17 580 orders
      of 293 programs that were picked because they lost a text before (1250001831,
      order 1250041426).
      Two places for the repair, from reading the code, and not tested. At step 2:
      no save goes into an object while a move of this device, of the file or of a
      folder above it, has no known outcome. The new file goes up as a new one
      then. At step 5: the object has the tag of an upload of this device for
      another path, so it is no change of somebody else, and the file here goes up
      again over it. That one would cover both faces. Done when a test forces each
      of the two orders, and both texts are in a file on both sides at the end.
      2026-12-27.
- [ ] P-317 (fault) Keep the file that a question about a file against a folder does
      not name, with a cloud folder on a disk. With Google Drive it stays
      (`send_again_what_lost_its_object` in the answer). The order needs no race:
      1. `notes.txt` is in sync. Another device removes the folder `lib/b` in the cloud
         and gives `notes.txt` that name. This device has a new file in `lib/b`.
      2. The removal at the old name runs here. The provider for a disk cannot say where
         an object went (`look_for_removal` has its default there), so nothing knows
         that the new name has no room, and `notes.txt` goes to the trash of this
         device. Google Drive answers "moved", and the file stays.
      3. Vapor asks which of the two stays at `lib/b`. The user keeps the folder, and the
         answer moves the file `lib/b` of the cloud to its trash.
      What a user sees: `notes.txt` is gone on both sides, and the question named `lib/b`
      only. The text is in both trashes, and with the trash off it is gone. A folder that
      gets the name of a file here goes the same way, with all its files.
      Seen in a test with a cloud folder that gives ids: the file leaves in the tick
      before the question comes, with the repair for Google Drive and without it.
      A way to do it, not tested: the removal at the old name asks whether an entry with
      the id of its row stands at another path, and whether that path has room here. The
      feed names the new path in the same poll. A scan of everything has to give the same
      answer, because it finds nothing at the old name either. The ids of a disk are
      numbers that the disk gives again, so the size and the time have to fit too, and a
      share, exFAT, and FAT32 give none.
      With Google Drive one exact race is left. In the seconds between the answer and the
      removal another device removes the file at the name and moves one with the same
      content there. The deletion has the approval of the answer, so it does not compare
      the id (`is_another_object` in `core/daemon/src/executor.rs`), and the content fits.
      The same holds for a file past the 10 000 entries that a look lists. The way: the
      last look before the removal asks for a row with the id of what is there, and sends
      that file again, as the answer does. Found by reading, in a review.
      Done when a test for a file and one for a folder keep both sides whole after the
      answer, with a scan before it and without one, and one forces the race. 2026-12-30.
- [ ] P-139 (fault) Keep the cloud copy of a renamed file in the rare
      orders that are left (`docs/architecture/data-flow.md`, "Some cases
      are left"; `core/daemon/src/rule_marks.rs`). The user gives a file
      another name, a rule hides that name before the cloud has it, and
      the user removes the file: its cloud copy goes to the trash of the
      cloud. Repair the cases with more than 256 waiting changes of one
      kind, a storm of files into a synced folder or a rename while Vapor
      is stopped, an error of the state database in the pass, a second
      change of the rules during an upload, and the record of an upload
      whose landing was not stored. The storm and the record of an upload
      come from a review, and nobody reproduced them. Give the look at the
      changes a limit in time, and let it enter no other volume: on a slow
      network disk it can hold up all profiles. Done when each of the
      seven points has a test that fails without its repair. 2026-12-24.
- [ ] P-157 (fault) Know a file that got a hidden name also while its row
      has no time of this device. After a pair of two folders that no
      number proves, the rows have no such time until a worker compared
      the files. When the user gives a file a name that a rule hides in
      that time, Vapor does not recognise it (`got_a_hidden_name_in_work`
      in `core/daemon/src/runtime.rs`), and its cloud copy goes to the
      trash of the cloud. The file stays on this device. P-139 has the
      same end. Done when a test with a rename to a hidden name between
      the pair and its comparison keeps the cloud copy. 2026-12-24.
- [ ] P-363 (fault) Keep the cloud copy of a hidden file also when another device moves
      its folder right after this one did. A rule hides `*.raw` in the folder `pics`. The
      user moves the folder `in` there, with `x.raw` in it, and the cloud makes the move.
      Two orders are left. `x.raw` leaves this device under the rule in both, and another
      device moves the folder of the cloud to a place where no rule hides the file. Then
      `x.raw` goes to the trash of the cloud, and it should stay.
      1. Vapor stops one or two ticks after the move, less than a second. The user removes
         `pics/in` while it is stopped.
         Forced at 72 moments: `main` (`6cbcb65f0`) and #407 lose the file in 4.
         The steps, for `run` in `core/daemon/src/runtime_rule_order_tests.rs` with passes
         of 250 ms: `[RemoveFile(10), Ticks(3, 6000), Rule(5, 0), MoveFolder(0),
         Ticks(2, 250), StopOrStart, RemoveFolder(1), CloudMovesFolder(1)]`.
      2. No stop. The news of the other device comes before the answer to the own move, or
         with it. The rows go to their last place then, and nobody asks the rules of the
         place in between.
         Forced at 216 moments: `main` (`0eb047545`) loses the file in 75, #407 in 27.
         The steps, with `World` in the same file: `RemoveFile(10)`, `Ticks(3, 6000)`,
         `Rule(5, 0)`, `HoldLandings`, `MoveFolder(0)`, ticks until the cloud has
         `pics/in/x.raw`, `RemoveFile(1)`, `NoRule(0)`, the cloud moves `pics/in` to `in`,
         `Ticks(1, 1000)`, `HoldLandings` for the answer, `Ticks(3, 1000)`.
      Random programs around the rules that begin with such a move: 24 of 28 800 lose the
      file on `main` (`8218785f3`), each with an act of another device. Of 88 800 programs
      with any beginning, 11 lose a file. Nobody looked yet which order each of them has.
      Two more things about the rules that Vapor keeps during a move, from two reviews that
      read the code. No test forces them, and no file is lost. With two moves at the same
      time, a file that came with the second one can get the mark of a rule that went
      before: when the user removes it, it comes back one time. And a folder with hidden
      files only, which the user moves two times during one move of the cloud, can be there
      two times.
      A way to do it: ask the rules when the move starts, and not when it ends. The rows
      are still under the old name then, and `mark_a_part` can ask for the new one, as it
      does for a name that the cloud does not have yet (`name_carries`). The marks go along
      with the rows and outlive a stop, and nothing has to keep old rules. Look at two
      things first: a folder whose rows are all marked is no pair for a move any more
      (`folder_pairs`), and a move that is given up leaves marks that the scan after it has
      to take away.
      Done when a test for each of the two orders keeps the file, and the two other things
      are gone or are a stated limit. 2026-12-29.
- [ ] P-368 (fault) Take no file for removed after a stop in the middle of a join on Google
      Drive. Vapor joins two folders of one name and stops in the middle. Before the
      first check after the start, somebody removes the folder that was made first, and a
      third folder gets the name. `the_join_has_to_end` in
      `core/providers/src/gdrive/twins.rs` lets a look go on then, because another folder
      has the name. The third folder does not hold the files that the join had moved, and
      a scan can take them for removed. A file goes to the trash of this device, and it
      is lost only with the trash off.
      A first repair looked for the own folder in that case too. Its review found two new
      orders: a wait with no end while the folder that stays still has the name (P-369 has
      the reason), and an own folder that is live, with the note of the join, while its
      record has no id. So do P-369 first, or both at once: they are in the same functions.
      From reading the code: nobody reproduced it, and it needs a rare order. Done when
      forced orders of the stop, the removal, and the third folder keep each file, with
      and with no id on record, and each wait has an end. 2026-12-30.
- [ ] P-369 (fault) Let a join on Google Drive go on next to many uploads with no record.
      After a stop the daemon tells the provider of the uploads whose outcome nobody
      stored. `place_the_told_creates` in `core/providers/src/gdrive/twins.rs` runs first
      in each poll and spends one request for each. When eight or more of them are under a
      folder that is being joined, each look at that folder says "wait", the 8 requests of
      the poll are spent, and the join gets none. The next poll begins the same way. The
      folder can stop syncing until the records are 30 days old. Nothing is lost. P-368 is
      in the same functions, and its repair needs this one.
      From reading the code: nobody reproduced it, and it needs a rare order. Done when a
      test with eight such uploads ends the join. 2026-12-30.
- [ ] P-389 (improvement) Read the changes of a busy Google Drive with fewer questions. Google
      Drive has one feed for the whole account. For each changed object that Vapor does not
      know, `path_for_changed_file` in `core/providers/src/gdrive/mod.rs` asks for the folder
      above it, and for each one above that, until it knows whether the object is in the
      synced folder. While it asks, the news of the synced folder waits.
      Measured one time, on 2026-12-30, on a test account with several runs at the same
      time: one daemon sent 2 674 questions by id in 91 reads of the feed, and another one
      712 in 41 reads. One earlier run read the feed only every 23 seconds. No answer was a
      refusal. Three scenarios ran out of time then, with two different programs.
      Only thought: that a person whose Google Drive changes a lot outside of the synced
      folder sees the same, and that the questions are the cause of the slow reads.
      From reading the code: the memory of what is outside (`out_of_scope`) is for each
      object, so many new files in one foreign folder cost the same walk for each file.
      The first step is a measurement with such an account and one daemon. Then see
      whether the entry of the feed can carry what Vapor asks for, and whether one answer
      for a foreign folder can count for all files in it. A folder that moves into the
      synced folder must still be found. Done when the questions for many files in one
      foreign folder do not grow with the files, and a test holds that. 2026-12-30.
- [ ] P-372 (fault) Watch every folder of a new tree on Linux, also when a folder in it goes
      at once. When a folder appears, `notify` 8.2.0 walks it by itself to add the watches
      (`src/inotify.rs`, `handle_inotify`). A folder in it that goes during that walk ends
      the walk, and `notify` reports nothing, except when the host has no watches left. The
      folders that it did not reach have no watch until the next start of Vapor. The scan of
      each 24 hours finds what changes in them, and no file is lost. A `git clone` or an
      unpack into the local folder is the likely moment. The walk at the start of the
      watcher goes on after such a folder (`what_stopped` in
      `core/platform/src/fs_watch/notify_backend.rs`).
      A folder that moves can lose its watch too, also at the start. The walk watches `a/x`,
      another program moves it to `b/x`, and the walk watches it again there. inotify gives
      the same number for both, because it is the same folder. Then `notify` reads that
      `a/x` moved away and removes that number.
      Linux only, and from reading the code: nobody saw it. Done when a test makes a new
      tree in which one folder goes during the walk, and a new file in each other folder of
      it is reported, and one with such a move. 2026-12-30.
- [ ] P-181 (fault) Give each row a note of the disk also when the disk is
      silent right after the take of the cloud folder. The write that
      adopts the folder holds the note. When the disk answers the take,
      and does not answer the question about its names a moment later,
      rows come with no note until the next check, about 15 seconds. A
      stop in that time, and a copy of the folder to another kind of disk
      before the next start, can cost a file. The take could give back the
      names that it read. Two tests are missing next to it: the note in
      the write of an answer about the root, and the note after a merge of
      two cloud folders. From reading the code. Done when no row comes
      before the note, and both tests are there. 2026-12-24.
- [ ] P-184 (fault) Ask which folder a row is of before a scan of one
      folder removes a file from the cloud. This device and another one
      both make a new folder at the place of an old one, and the new cloud
      folder has a file with the content that the old one had. A scan of
      only that folder does not see that the cloud folder is another one,
      so the file counts as one that the user removed here, and it goes to
      the trash of the cloud. The rule for deletions allows it: the
      content is exactly what the index saw. When the old folder has
      another place now, the content is still there. When the other device
      removed the old folder, the trash of the cloud has the only copy.
      The same can happen in a scan of everything, when both devices give
      the old folder the same new name while Vapor does not run, and the
      other device puts a copy with the same content at the old name: the
      copy goes to the trash of the cloud, and the folder under the new
      name has the content. Found by reading, not reproduced. A change of
      an ignore file in a folder starts such a scan too since #415. A way to
      repair both: when the id of a cloud folder says that it is another
      one than the index knew at the path, the old rows there go before
      the comparison, also when this device has nothing at the path. Done
      when a test for each of the two orders keeps the file of the other
      device. 2026-12-24.
- [ ] P-186 (fault) Ask for the number of a file at the last step of its
      removal. A removal that came from the cloud compares the size and
      the time of the file when it moves it to the trash. Another file
      with both, which takes the path between the decision and that step,
      goes to the trash in place of the first one. The moment is very
      short on the tick, and longer when a worker makes the move. The
      trash keeps the file. From reading the code (`Takes::TheJudged`).
      The check whether a file that a crash left set aside equals the
      original (`SetAsideVerdict::still_same_as`) compares the size and
      the time in the same way. Done when such a file stays in both
      places, with a test that swaps it at that moment. 2026-12-24.
- [ ] P-213 (fault) Keep a file out of the trash of this device in two
      rare orders after a move that had no answer. Google Drive only, from
      reading, no run showed one. Both begin the same way: a copy asks for
      the object of a file, the answer is lost, and the save of the file
      is in that object. Order 1: Drive makes the move late, the upload of
      the file answers after that, and the user renames the folder of the
      file in that moment. The record of the move keeps the old path. The
      text stays in the cloud under the name of the copy. Repair: the
      record follows the rename of a folder in `rekey_sync_index_under`,
      as the upload records do. Order 2: the folder of the copy left the
      cloud, and the request that takes the move back fails. The object is
      in the trash of Drive, and the file goes to the trash here. Repair:
      the provider says that the way back failed, and the record stays
      then. Done when a test holds each order. 2026-12-24.
- [ ] P-221 (fault) Move only the object that was seen in a cloud folder on
      a network share, exFAT, FAT32, and Windows too. The order: the user
      gives a file another name here, and Vapor looks at the old name.
      Another device removes that file and puts a new one there before the
      rename. The rename goes by the name, so the new file goes over the
      file of the user. A folder has the same gap. The time is short,
      because both are calls on one volume. A disk that keeps the numbers
      of its files compares before and after the rename and puts back what
      came in between (`move_in` in `core/providers/src/filesystem/mod.rs`).
      On a share that was tried and taken out again, because each repair
      brought a new fault, from reading and with pretended shares:
      1. The system remembers the size and the time of a file for up to a
         minute, so both looks can miss the new file. A look has to ask the
         server (`look_at_file`).
      2. That look asks for a lock. A program that keeps the file open to
         write refuses it, and the move waits for as long. The listing of
         the folder tells the size and the time then (`listed`).
      3. The rename can take the claim of another device for a new file. At
         the new name that claim holds up each upload for a day.
      4. When the claim goes back, it can replace the new file of its
         device, because no rename on a share refuses a taken name. Removed,
         it does not, but a device that stalls right before its rename can
         then replace a third file at the old name.
      5. An SMB server with no such lock answers "busy" also when the opened
         file and the listing differ. So "busy" does not prove that the other
         device still writes its claim, and fault 4 comes back there.
      A way that was not tried: take the object to a name that no other
      device draws, compare it there, and give it the new name after that.
      exFAT and FAT32 make up the number of a file at each mount, and
      Windows gives none yet, so only the size and the time tell a file
      there, and nothing tells a folder. Done when a test holds each of the
      five on a pretended share, and a run on a real SMB and a real NFS share
      shows no lost file. 2026-12-24.

- [ ] P-229 (fault) Find a version again that a `cloud-only-files` answer
      took, also when the daemon crashes right after the request. Google
      Drive only. The user says that the files which no listing shows go,
      and Vapor asks for their removal. Another device changes such a file
      between the look and the request, and the daemon crashes before the
      next save of a tick. The check of the provider is lost then. The new
      version is in the trash of Google Drive for 30 days, and on no
      device. The user sees a file that is gone, and can take it out there.
      A removal of a file or a folder that syncs has a record of the engine
      for that (`removals_that_a_stop_cut_off` in
      `core/daemon/src/state_db.rs`), and this answer has none. Done when a
      test with a crash in that moment leaves no version in the trash. From
      reading the code. 2026-12-25.
- [ ] P-245 (fault) Never give a file the cloud object of an equal file that
      is still here. Google Drive only. It needs one device, and nobody
      removes a file. The most ordinary order: a folder holds two equal
      photos, one of them in the cloud and the other one new. The user moves
      both into another folder. The new photo has no row in the sync index,
      so it counts as the first one under another name, and it takes the
      cloud object of that one. With a stop of the daemon or a lost answer in
      that moment, one of the two photos can go to the trash of this device.
      Its text stays in the cloud, under the name of the other one, and
      `vapor trash restore` brings the file back. With no stop, the two files
      only swap their cloud objects, and with them their versions, comments,
      and sharing. In 197,074 random runs with many faults, 3 lost a file
      this way (seeds 40005404, 44005185, 47004126) and 108 swapped objects.
      The swaps have three forms. The file that takes the object has no row
      (32 runs). It has a row and an object of its own, which it may not take
      in that moment, so it takes the equal one (42 runs, 41002761). Or two
      files swap their names while a folder above them gets another one (34
      runs, 41004037). One cause: a file with no object of its own to take
      takes the one of any equal file whose old path is free, and a free path
      does not say that the file is gone (`move_source_for` in
      `core/daemon/src/executor.rs`). The repair: a file takes the object of
      another row only when something proves that the file of that row is
      gone. On a volume that keeps file numbers, a number that no row knows
      is a new file. In every other case the file goes up as a new one.
      A safe object goes before fewer uploads, so a folder that is copied
      and then removed can go up again, and its test can change (`a_copy_that_kept_its_times_takes_the_files_of_the_folder_that_is_removed`).
      A second part, for the record of a move with a lost answer (`AskedMove`
      in `core/daemon/src/state_db.rs`): it names the file by one path, and
      the file can be at another name now. The record only adds a name of the
      file. It never replaces one, and the name that the move asked for never
      changes. A record that followed the renames lost a file in each of
      seven forms that were tried. The price of the added names: a file that
      another device removes can come back one time. Done when the three seeds
      lose nothing, when a table of the three forms leaves each file its own
      object, with a stop and with a lost answer, and when
      `a_late_move_to_the_name_before_does_not_undo_a_rename_of_the_user`
      stays green. After the first release. 2026-12-25.

- [ ] P-248 (fault) Put each move of this device on record until its
      outcome is known, also one to another spelling of a name and one
      that the cloud is owed because both sides renamed a file. Today
      only the move of a renamed file is on record (`record_move_asked`,
      for `MoveRunning`; the other two run as `RespellRunning`). An
      order that shows the gap: the user renames `a.txt` to `A.txt`. The
      move gets no answer, and the next try makes it. The user renames
      the file to `b.txt`, and that goes up. The user saves `b.txt`, and
      just between the check and the commit of that save, Google Drive
      makes the first move after all. The object of `b.txt` is at
      `A.txt` then, with the tag of the save, so nothing shows the late
      move. When the user also makes a new `A.txt`, `b.txt` goes to the
      trash of this device, and its text is under `A.txt` on both sides.
      No text is lost, and five rare events have to meet. Without the
      save, the tag of the move shows it
      (`has_an_own_tag_that_no_row_knows`). The pull request that keeps
      16 moves of an object on record and not 4 changes the same record,
      so this comes after it. Done when a test with that order keeps
      both files at their names, and a file that only got another
      spelling is not sent again. From reading the code, in the third
      review of the pull request about names that swap and swap back,
      2026-12-25.
- [ ] P-254 (fault) Ask for the folder after a file came back out of the
      trash of Google Drive (`put_back_under_a_free_name` in
      `core/providers/src/gdrive/deletions.rs`). The user removes a file,
      and in that second another device saves it. Vapor sees that the
      removal took a newer text, and takes the file back out of the
      trash. It asks for the folder before that request, and not after
      it. When the other device replaces the folder in between, or the
      request has no answer and lands late, the file comes out of the
      trash into a folder that is in it. The next look finds that nobody
      put the file itself into the trash, and ends. The save is in the
      trash of Google Drive then, and no log line names it. A move has
      the right end for this (`core/providers/src/gdrive/moves.rs`): it
      asks for the folder after the answer, and it stays on a record
      until its outcome is known. Seen in 4 of 9,000 random runs of one
      program that was red before, each time after a sleep of 30 hours, and
      the cause is from reading the code. It waits for the time after the
      first release: it needs a save by another device in the second of a
      removal, a request with no answer or a folder that is replaced in that
      moment, and both at one file (coordinator, 2026-12-25). This device
      can remove the folder itself too. While the removal of the file is in the
      queue, the folder waits for it. But when its request lands and the answer
      is lost, or the way back fails, or the daemon stops there, the next try
      finds nothing at the path and ends. Then nothing holds the folder, and it
      can go while a poll takes the file out of the trash (from reading the
      code, 2026-12-30). Done when a
      test forces the order, with an answer and with none, and the save is on
      both sides. 2026-12-25.
- [ ] P-256 (fault) Keep the text of now in four rare orders after a save
      whose folder left the cloud. Google Drive only. The user saves a file, the
      save lands, and another device removes its folder or replaces it right
      after that. The user takes the save back, so the file has its older text
      again. When the folder or a copy of it comes back in its place, Vapor
      knows the save by its text and keeps the text of now
      (`can_be_a_copy_of_an_upload` in `core/daemon/src/executor.rs`). Four
      orders are left. In the first three the save replaces the text of now:
      1. The other device takes the folder out of the trash and gives it another
         name, before this device followed the removal. The rename here gives the
         index row a new time, and what Vapor kept of the save is then older than
         the row (`touch_sync_index_tree`, which `core/daemon/src/remote_move.rs`
         calls). From reading the code.
      2. The save itself got no answer, and a copy with no tag of this device
         takes the place of the folder. Vapor knows a save with no answer only by
         its tag. It is so on purpose: by its text alone, another synced file that
         gets this name would count as the save. From reading the code.
      3. This device followed the removal of the folder first, so the text of now
         is in the trash of this device. Then the folder comes back with the save.
         Forced on the model of Google Drive: 3 of 135 orders in which the folder
         comes out of the trash.
      4. The user has the text of the save in a second synced file too, and
         another device moves that file to the name in the same seconds. A scan
         gives the row the id of the moved file, so the file here goes over it.
         The text stays in the version history of Google Drive, and the second
         file probably goes to the trash of this device. From reading the code.
      A new file that is saved again in that moment can also get a conflict copy
      that nobody needs. After the first release. Done when a test holds each of
      the four orders, and each text stays in a file, or is in the trash of this
      device with a line in the log that says so. 2026-12-25.
- [ ] P-282 (fault) Keep a save when the slow upload of another file still goes
      into the same object. Google Drive only. An upload that has begun goes by
      the id of its object, whatever name that object has by then. The order:
      1. The user saves `lib/b/LICENSE`. Its upload goes into its object, and
         it is slow.
      2. Another device gives that object the name `lib/a/LICENSE`, for example
         because it lets the two files trade their names. Vapor follows that:
         the object belongs to `lib/a/LICENSE` here now. That is right.
      3. The user saves `lib/a/LICENSE`. The object at the name is the one of
         its row, so the save goes into it.
      4. The slow upload of `lib/b/LICENSE` lands in the same object, over the
         save of `lib/a/LICENSE`.
      The save of `lib/a/LICENSE` is then only in the version history of Google
      Drive. No file has it, no conflict copy, and no line of the log says so.
      The window: the other device changes the names while the upload runs, the
      upload is still running about 5 to 10 seconds later, after Vapor heard of
      the names, and the user saves the other file before it ends. A small file
      is up in about a second, so this needs a large file or a slow or broken
      connection.
      Forced in a test tool with a Google Drive in memory: 31 of 512 orders, all
      of them red on `main` before the repair of the traded names too. Not
      seen in 2 553 621 new random programs.
      An idea for the rule, not tested: no save goes into an object while an
      upload of another file into it has no known outcome. `record_upload_asked`
      keeps each upload into an object that exists by the id of that object, so
      the question can ask it. Then both texts stay,
      one as a conflict copy. A wait for the slow upload would be
      the other way, and it needs an end. After the first release. Done when a
      test holds the first upload over these four steps, and both saves are in a
      file on both sides at the end.
      A second face, with a move in place of an upload: the user renames the
      folder `lib/b` to `lib/b-h0` and makes a new `lib/b` with a new
      `index.js`. Vapor moves the old `index.js` in the cloud, and that request
      is slow. Vapor still finds the object at `lib/b/index.js` and sends the
      new file into it. Then the move lands, and the old file has the text of
      the new one on both sides. Its old text is only in the version history and
      in the trash of Google Drive. Seen in 1 of 5 000 orders of one program at
      `9adf73678` (`168012067:823277641:0:true4:all`), and in no new one. One
      rule covers both: no save goes into an object while a request of this
      device into it, an upload or a move, has no known outcome. 2026-12-25.
      Third face, with a move of this device whose answer is lost. No other
      device takes part:
      1. The user moves `src/main.rs` to `lib/main.rs`. The request gets no
         answer, and Google Drive makes the move 4 s later.
      2. The user makes a new `src/main.rs` with the text A. Its upload finds
         the object at the old name, does its last look, and is on its way.
      3. The move lands. The object is at `lib/main.rs`, and its row too.
      4. The user saves `lib/main.rs` with the text B. B goes into the same
         object, and the row says so.
      5. The upload of A ends 20 s or more after its last look, in the same
         object, over B.
      6. The feed tells of A at `lib/main.rs`. The file there is as its row
         says, so A comes down over it. B is on neither side. The version
         history of Google Drive has it. The check after the upload makes no
         copy, because B is a write of this device.
      Forced on the model of Google Drive at `d364a17ad`: B was gone in 5 of
      45 orders (the move lands after 4 or 8 s, the save of B 0 to 10 s
      after that, the upload of A 5 to 180 s after B). The rule of this row
      covers it: no save goes into an object while a request of this device
      into it has no known outcome. 2026-12-26.
      A fourth face, with a text of ANOTHER device: the user saves a file,
      and the answer of the upload comes about 6 seconds late. In that time
      another device writes a new text into the file and lets it trade its
      name with a second one. The slow upload lands in the object, over the
      text of the other device, and Vapor reads the versions of the object
      and brings nothing back. That text is only in the version history of
      Google Drive then. Seen in 1 of 1,116,418 new random programs
      (`542023042:542023042:0:true:0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25`),
      and in none of 4,000 more orders of it. 2026-12-26.
- [ ] P-285 (fault) Keep both saves of one text when two files trade their names
      while an upload runs. Google Drive only. A user sees one of the two files with
      its older text again, on both sides, with no word about it. The saved text
      still stands in the other file, so no text is lost.
      Way 1, the more frequent one:
      1. The user saves one new text into two files, a few seconds apart. Both
         uploads have had their last look at the names.
      2. Another device lets the two files trade their names.
      3. The first save lands in its own object, which has the name of the second
         file by then. That is right.
      4. The upload of the second file finds that object at its name and sends
         nothing. It waits for a new try. Its request is on record.
      5. The download of the first file lands and takes the object of the second one.
         An older rule sees the request on record ("A move took the cloud object of
         another file; that file goes up again") and removes the row of the second file
         (`send_again_what_loses_its_object` in `core/daemon/src/executor.rs`).
      6. With no row, the equal text at the name counts as the save ("Upload skipped:
         the cloud already holds these bytes"). The other object keeps the older text,
         and that comes down over the first file.
      Way 2: a copy took the place of the whole folder before (a copy of `src`, the old
      one goes, the copy gets its name). Then the object in the row is gone, and the
      equal text at the name counts as the save too, with no request on record.
      Way 3: the feed tells of the trade while the second upload waits, and gives its row
      the object at the name.
      Known rate since the repair of the traded names: 315 of 5 994 runs of the six
      programs that had the fault before (up to 89 of 999 for 142000929). Three of the
      six are red in their own order, which is 3 of 2 553 621 random programs.
      What was tried on 2026-12-25, and why it is not in:
      1. "The record of an upload ends when the cloud refuses it at the begin." No
         measurable difference: 2 of 480 runs were red with it, and 3 of 320 without it.
         No test was red without it.
      2. "The row stays while the file is not as its row tells." It closes way 1. It was
         red in one test, `the_newest_text_stays_when_the_feed_tells_of_a_name_in_between`,
         and there it lost a text. The user saves two times, and the first upload has no
         answer. The same text is written one more time, so the file has the text of its
         row and only another date. Then the first upload lands late, over the newest
         text. The older rule in step 5 is there for exactly that case.
      3. The same, but only when each upload on record is newer than the row. The tests of
         saves were green with it. The whole suite of the daemon did not run on it. From
         reading the code only: the user saves, the answer is lost, and the user takes the
         save back. The upload is newer than the row then, and the file
         has only another date, so this form still takes it for a save. A forced test of
         that order was green, so no loss is shown. The form is not in because nobody ran
         the tables of forced orders on it, and nobody reviewed it.
      Points 2 and 3 have one weakness: the size and the date do not say if the file holds
      another text than its row. The rule needs the text of the file. The tick thread reads
      no file, so a worker has to answer that question.
      The rule that is missing: an equal text at the name is no proof that a save is up,
      when this device sent that text for another file. It needs a record of which upload
      of this device wrote the object at the name, and it asks each save that finds its
      text in the cloud already. A lost index must not turn it into a conflict copy of
      every file: with no record, an equal text stays a proof.
      After the first release. Done when a test forces each of the three ways, both files
      have the saved text on both sides or a conflict copy with it, and a first sync of
      two equal sides still makes no copy. 2026-12-25.
- [ ] P-286 (fault) Take no other file of the cloud away when the user removes a
      file whose row names no object. Google Drive only. The user saves a file, and
      before the save is up another device lets it trade its name with a second
      file. That second file gets the object of the first one here, so the row of
      the first file names none. When the user removes the first file then, the plan
      of the deletion compares only the text, because it needs an id in the row to
      see that another object has the name. With an equal old text in both files it
      puts that other object into the trash of Google Drive.
      What a user sees: nothing is missing here, because the same text stands in the
      other file. On the other device the file that got the name is gone, and it is in
      the trash of Google Drive for 30 days. It happens on `main` before the repair
      of the traded names too.
      One condition closes it (no id in the row, and an id at the name: another
      object). It was built and taken out again on 2026-12-25: the test
      `a_deletion_that_runs_when_its_folder_is_owed_a_move_back_removes_nothing_of_it`
      is red with it, because its row has no id either. Nobody read yet if that row can
      exist outside the test.
      After the first release. Done when a forced test removes such a file, the other
      object stays, it comes down one time at most, and the next removal goes to the
      cloud. 2026-12-25.
- [ ] P-281 (fault) Keep a save that goes with a backup of another device in the
      orders that are left. Google Drive only. A save of one file next to a backup of
      that file is repaired. The first two are from reading the code, not from a run.
      1. A backup of a whole folder. A program on another device gives a folder
         another name (`src.old`), puts a new folder at the old name, and removes the
         old one some seconds later. The user saves a file of that folder here in that
         moment, and its upload is on its way. The upload goes to the cloud object by
         its id, so it lands in the old folder. The answer of Google Drive names the
         object and its folder, and both are as before: only the folder has another
         name. This device records the save as synced, and the save goes with the old
         folder into the trash of Google Drive.
      2. A file whose row knows no local time. The row knows none after the user saved
         the file again while its upload ran. The file follows to the name of a backup
         then, when the save is not in the queue: in its first seconds, or after a crash
         in these seconds, until a scan finds the save. The feed has to tell of the new
         name first, or a scan has to compare the folder of the backup first. The save
         goes with the backup into the trash of this device and of Google Drive. The
         same with one save only, and very rare: the save is not in the queue yet, the
         feed tells of the backup before the new file is there, and the removal of the
         old name that waits then takes the time off the row
         (`take_a_report_that_waits` in `core/daemon/src/executor.rs`).
         The rename could refuse a row with no time too. That costs a download in place
         of a rename in `a_file_that_the_cloud_renamed_in_the_folder_leaves_the_look_once_the_feed_says_so`,
         so somebody has to read first when else a row has no time.
      The random search shows three more, on the code with that repair:
      3. The file goes up again, and that second upload is too late. The log says "The
         cloud object of a file left its name with an older save on its way; the file goes
         up again". Then the other device writes the new file before the upload lands, or
         the daemon stops first. The new file comes down over the save ("Remote changed
         while the local copy stayed at the last sync").
         `300456474:300456474:0:false:all:9-1-Stopped-kept`,
         `401325924:401333843:0:true4:all`, `401154279:401170117:0:true4:all`.
      4. A save that keeps the size and the old date of the file, while no daemon runs.
         After the start the file gets the name of the backup ("Renamed the local file
         instead of downloading a moved cloud object"), and only then Vapor sees that it
         holds another text. `300297470:300297470:0:false:all:0-72-Stopped-kept`,
         `300629673:300637592:0:false:all:0-1-Stopped-kept`.
      5. The save is up in the backup, and the daemon stops before it hears of the new
         name. After the start the file follows to the name of the backup.
         `401384017:401399855:2000:true4:all:23-72-Stopped-kept`.
      Known rate: 2 of 2 000 000 new random programs lose the save in their own order, and
      128 did before that repair. Over all orders it is 6 of 40 764 runs.
      After the first release. Done when forced orders of all five leave the save on
      both sides. 2026-12-25.
- [ ] P-279 (fault) Give a new file its own cloud object also when a file with
      the same text was just removed. The user removes a file, or a folder with
      it, and makes a new file at another place that has the same text by
      chance: a licence, an empty file. Vapor takes the two for one renamed file
      and moves the cloud object ("Moved the cloud object instead of
      re-uploading a renamed file"). When the other device had changed the old
      file in between, its newer text comes down over the new file.
      What a user sees: the new file holds the text of the other device on both
      sides, with no word about it. In one log a new `LICENSE` holds the text of
      an `index.js`. The text of the user is gone when it stands nowhere else.
      For a file that the user really renamed, the same behaviour is right: the
      change of the other device follows it.
      A second face: the user copies a file, and the copy takes the object of
      another file with the same text that got a new name in the same moment. The
      save of the other device in that object comes down over the copy, and the
      other file keeps its old text (171033095). No text is gone there.
      Seen in 2 of 2 553 621 new random programs (141041722, 171033095), and in two
      programs that were red before, 1 of 1 000 orders each (10088678, order
      12591082, and 15021514, order 19978808).
      An idea for the repair, and nobody has read the code for it: where the
      index has the number of the file on its volume, a rename is only sure when
      the new file has that number. Without it, the new file goes up as a new
      one when the object of the old file changed since the last sync.
      Done when a test makes such a new file while the other device changes the
      old one, and the new file keeps its text, and a second test renames the
      file for real and still gets the change. 2026-12-25.
      The known limits of `1.0.0-alpha.3` have no row for it. The one for the next version:
      - When: Google Drive: you remove a file and make a new one with the same text in
        another place. Another device had just changed the old file.
      - What you see: the new file has the text of the other device.
      - What you do: put your text into the new file again. It is the text of the file that
        you removed, so look for that one first, in the Trash of the Finder or in a backup. If
        you gave the old file another name, the text is in that file.
      Not checked, so the row does not promise it: the older versions of the file in Google
      Drive. The object had that text at its last sync, so they should hold it.
- [ ] P-269 (fault) Keep a file that gets its old name back while another
      device makes a new one there. The user gives `src/main.rs` another
      name, and gives it the old name back some seconds later. The first
      rename reaches Google Drive, and its answer is lost. In that time the
      other device sees no `src/main.rs` and makes a new one. Vapor puts the
      new file over the file of the user, and the object with the text of
      the user goes to the trash of Google Drive under the other name ("it
      was deleted on this device"). The cause, as far as it is read: the
      rename has no recorded end, so the row of `src/main.rs` still has the
      text of the user. The file here has that text too and counts as
      unchanged. The other object at the name counts as a change of the same
      file, although the row names another object. Seen in 1 of 1,038,000
      random runs of programs that were red before, and in none of 464,002
      new programs with a Google Drive in memory. Nobody forced the order.
      It waits for the time after the first release, because it is that rare
      and the text is in the trash (coordinator, 2026-12-25). Done when a
      test forces the order and both files stay, one of them as a conflict
      copy. 2026-12-25.
- [ ] P-253 (fault) Keep a file that the user renames and renames back while the
      answer of the move is lost, where the cloud gives files no id. The cloud
      folder on a disk is such a cloud. It needs one device, and nobody removes a
      file. The cloud makes the move of `x.txt` to `y.txt`, and its answer does
      not come. Some seconds later the user gives the file its old name back.
      The cloud has nothing at `x.txt`, and the row in the sync index says that it
      synced there. So Vapor reads a removal: the file goes to the trash of this
      device, and the object at `y.txt` leaves the cloud too. `vapor trash
      restore` brings the file back. A whole folder can go the same way. With ids,
      the record of the move (`AskedMove` in `core/daemon/src/state_db.rs`) says
      that the move took the object. Without one there is no record. On a local
      disk the answer of a rename is not lost, so this needs a volume that can
      fail after the work is done. A network share is one by its nature, and none
      was tested. A stop of the daemon in that moment loses nothing (112 forced
      runs). Forced on the test cloud: 5 of 42 runs with one rename, and 15 of 100
      with two folders that swap and swap back. The repair can be a record of the
      move by its two paths for such a cloud. Done when these orders leave the
      tree as before and the trash empty. 2026-12-25.
- [ ] P-260 (fault) Keep a save when a late move and a removal of this device
      meet at one file of Google Drive. The order: the user gives
      `src/same.rs` the name `lib/b/h0.txt`, and the move gets no answer.
      The device sleeps for days, and another device replaces `lib`, so
      the old `lib/b` is in the trash. After the sleep the other device
      saves `src/same.rs`, and Vapor removes the file at its old name in
      the cloud. Between the look of that removal and its request, the
      first move lands: the file is `h0.txt` in the old folder now, in the
      trash. The removal puts the file itself into the trash too, sees
      another text, and takes it out again. The save is in the trash of
      Google Drive at the end, with its folder, and no log line names it.
      Two places are behind it, from reading the code:
      1. A file that got another name or folder after the look comes out
         of the trash where it is (`take_out_where_it_is` in
         `core/providers/src/gdrive/deletions.rs`). Nothing asks if that
         folder is in the trash.
      2. In that second the look of the late move sees the file in the
         trash by a request, and takes that for a removal by somebody
         (`look_at_what_moved` in `core/providers/src/gdrive/moves.rs`,
         `explicitly_trashed`). It was the request of this device, which
         is undone a moment later. The record of the move ends, and
         nothing looks for the file again.
      Seen in 1 of 18,000 random orders of one program that was red
      before. Related to P-254, the other way out of the trash that does
      not ask for the folder after its request. One end for both can be a
      record for each way out of the trash, as a move has one. It waits
      for the time after the first release, because it is rarer than 1 in
      500,000 random programs (coordinator, 2026-12-25). Done when a test
      forces the order, and the save is on both sides. 2026-12-25.
- [ ] P-291 (fault) Send no file over an upload of this device that is newer than
      it. The user saves a file, and while the upload is on its way another device
      gives the file a new name. At the end the file has its old text under the new
      name, on both sides, with no word about it.
      The order (222020970, no fault of the network, times in seconds):
      1. 147: the user saves `lib/a/LICENSE`. The upload begins, in two parts, as
         the one of a large file does.
      2. 163: the other device gives the file the name `lib/a/c2.txt`.
      3. 177 to 192: this device takes `lib/a/c2.txt`. It still has the old text,
         because the save has not landed. The row now names the object there.
      4. 205: the save lands in the object, at `lib/a/c2.txt`. That is right.
      5. 215: the feed tells of the change. Vapor finds its own upload in the object,
         with no record of its end, and takes the file here for a newer save: "The
         cloud holds an earlier upload of this device that the index did not record;
         the newer local save goes over it", for `lib/a/c2.txt`.
      6. 224: the old text goes over the save. Then `lib/a/LICENSE` is removed here
         ("Cloud copy is gone and the local copy is unchanged since the last sync").
      Where the text is then: in the version history of Google Drive, and in the
      trash of this device under the old name. No file has it.
      Seen in 1 of 1 075 959 new random programs of the usual share, on the branch
      of #328 (`37911f069`). It did not come again in 5 000 orders of that program,
      and also not in 5 000 orders on `main` `473c3a1bc`. So no program shows it
      each time, and a test has to force the order.
      `main` has the same step. In an old red program (`13037833:15326424:0:true4:all`,
      engine `3b8e74cf8`) an old text goes over a late upload in the same way, with
      the same two lines in the log. There the text stands in another file too, so
      nothing was lost.
      An idea for the repair, from the logs and not tested: only a file that is really
      newer goes over an upload that is not recorded. Here the file has the text of its
      row, so it is no save at all, and the upload in the cloud comes down.
      The words: `222020970:222020970:0:false+parts:all`. The logs:
      Done when a test holds the upload of step 1 until this device has the file
      under the new name, and the save is there at the end on both sides. A second
      test saves the file again under the new name, and that save still goes over the
      earlier upload. 2026-12-26.
- [ ] P-301 (fault) Keep the conflict copy of a save in the folder of the file, also when
      another folder has the name now. Google Drive only. Google Drive can hold two
      folders of one name, and Vapor syncs the one that was made first.
      The order: the user saves `lib/a/index.js`. In the same seconds somebody gives an
      older folder the name `lib/a`. That folder has an `index.js` too. The save becomes a
      conflict copy, and it goes up into the older folder. Later somebody removes the
      older folder, for example to clean up the two names.
      What a user sees: the copy goes with that folder. `lib/a` is the folder of the user
      again, and its `index.js` has the text from before the save, with no word about it.
      The save is only in the trash of Vapor on this device, for 7 days
      (`trash.retentionDays`).
      It counts as no loss by the rule, because a person removed the folder with the copy
      in it. But the save belonged to the other folder.
      Seen in 1 of 24 forced orders on `f38970dd9`, and in 2 of 24 on `d364a17ad`. The save
      has to be on its way in the moment of the rename: with everything at rest, or with
      the save after it, it is 0 of 24. The log:
      An idea, not tried: the save goes into the folder that its row names, as an edit
      there does that waits for a name of its own.
      Done when a test saves the file while the older folder takes the name, removes the
      older folder, and finds the save on both sides. 2026-12-26.
- [ ] P-311 (fault) Keep a new file next to an equal one that a person moves to
      its name in the same second. Google Drive only. This device sends a new
      `main.rs`. In that second a person moves another `main.rs` from another
      folder to that place, in the Drive page. That file is at most 10
      minutes older than the upload, always had that name, and holds the same
      text. Vapor takes it for one of two files that two devices made at one
      moment, and puts its own new file into the trash of Google Drive. Then
      the person moves the other file away again, or removes it.
      What a user sees: `main.rs` is gone on both sides, and its text is in
      the trash of Google Drive for 30 days.
      The same can happen in a merge of two folders of one name, with a file of
      any age. Another device makes the folder `docs` first and moves its old
      `a.txt` into it. This device makes `docs` at the same moment, with a new
      `a.txt` of the same text. The merge asks for no time, because two devices
      that fill one folder can come to a file at times that are far apart. The
      new `a.txt` goes to the trash, and later the old one goes or moves away.
      The check knows a file that is older, one that had another name first,
      and one that Vapor moved (`are_of_one_moment` in
      `core/providers/src/gdrive/twins.rs`). Nothing that it reads tells that a
      file came from another folder. An idea, not tested: a file that this
      device knew at another path before the upload is no new one.
      Found by reading. No random search and no user met it. After the first
      release. Done when a forced test of each of the two orders keeps the new
      file. 2026-12-26.
- [ ] P-315 (gap) Keep a file that a join moved when somebody removes the first folder and
      empties the trash of Google Drive. Google Drive only. Two devices make one new folder
      at the same moment. Google Drive then holds two, and Vapor joins them: it moves the
      files of the later folder into the first one.
      The order:
      1. Vapor moves a file that the user just saved into the first folder.
      2. Somebody removes that folder while the join runs.
      3. The same person empties the trash of Google Drive before Vapor looks at the
         folder again. That is a few seconds, or the whole time that Vapor is off.
      What a user sees: the file is gone in Google Drive for good. Vapor takes that for a
      removal, and the file goes to the trash of this device. It stays there for 7 days
      (`trash.retentionDays`), and `vapor trash restore` brings it back. With the trash of
      Vapor off it is gone at once.
      From reading the code. Nobody saw it, and no test forces it. Without step 3 the file
      comes back (D98).
      A way to do it: the join tells the engine which files it moved and cannot find any
      more. The engine then sends the file of this device up again as a new one.
      The owner decides whether this is a limit or work. 2026-12-26.
- [ ] P-318 (gap) Bring back also the file whose move lands after the join of two
      folders ended. Google Drive only. Two devices make one new folder at the same moment,
      and Vapor joins the two: it moves the files of the later folder into the first one.
      The order:
      1. Vapor joins its folder into the first one. Another device removes the first one in
         the same moment.
      2. The move of one file gets no answer: the connection drops. The request lands some
         seconds later.
      3. The join finds the first folder in the trash and brings back what it moved. The
         one file is still in its old folder, so there is nothing to bring back, and the
         join ends.
      4. The late move lands. The file is now in the removed folder, in the trash of Google
         Drive.
      5. Vapor takes that for a removal, and the file goes to the trash of this device.
      What a user sees: one new file is gone from the folder on both sides. It is in the
      trash of this device for 7 days (`trash.retentionDays`), and `vapor trash restore`
      brings it back. It is in the trash of Google Drive too.
      Seen in 1 of 4 602 random programs that force the removal during the join.
      Two ways to do it. A move with no answer stays open until a look finds its file, and
      the join does not end before that, also after a stop of the daemon. Or the move puts
      the note of the join on the file (`vaporJoined`), and a file with that note in the
      trash is no evidence of a removal. The second one needs no limit in time. A file that
      a person removed by itself (`explicitlyTrashed`) stays removed.
      Done when a test removes the first folder during the join, drops the answer of one
      move, lets that move land after the join ended, and the file stands on both sides; the
      same with a stop of the daemon in between. 2026-12-26.
- [ ] P-312 (fault) A save goes along with an older file of the same name and the
      same text. The user has `new.txt` in sync. Somebody gives the name to an
      older file in the web page of Google Drive, so two objects have it, and
      Vapor syncs the older one. The user saves `new.txt` with exactly the text
      of that older file. Vapor finds the text in the cloud already and sends
      nothing, so the own object of the user keeps the text from before the
      save. When somebody then removes the older file, or gives it another
      name, the save goes with it on this device. The own object has the name
      alone now, and its old text comes down to `new.txt`. No question names
      that.
      The text of the save is not gone: it is in the trash of Google Drive with
      the older file, or in the older file under its other name. But the user
      sees an old text in the file and no word about it.
      Found on 2026-12-26 in random programs with an act made for equal files:
      46 of 47 062 programs on `main` (`ba5420d9d`), and 42 of 43 256 with the
      repair of the new file that an older one took along (#338). It is the same
      with both: 40 and 40 of the 38 773 programs that ran on both sides. In
      about half of them Vapor had asked about the second file of the name
      before. No program without that act met it.
      Numbers of programs: 710001998, 710002035, 712001888, 712004474 (the words
      are `<number>:<number>:<lag>:<faults>+equal`, some with `+page`).
      Two ways to think of: the save goes to the own object also when another
      object under the name has the text already; or the row names the object
      that it stands for, so the end of another object says nothing about the
      save.
      Done when a test does the four steps, with a removal and with a rename as
      the last one, and the save stands on both sides after it, or a question
      names it. 2026-12-26.
- [ ] P-313 (fault) A file goes along with another one that had its name and its
      text before. Two files here have the same text, and both are synced. The
      user gives one of them another name, or saves another text in it, and
      gives its old name to the other file. In the same time another device
      removes the file of that name in the cloud, or saves another text in it.
      Vapor looks at the name: the text there is the one that it synced last, so
      it takes the file for the one of before, and nobody seems to have changed
      it. It does with it what the other device did: the file goes to the trash
      of this device, or gets the new text of the other device. The own object of
      the file goes too, because nothing has its old name any more. Then the text
      is on no side, only in the trash, and nobody removed this file.
      It needs two equal files, a name that goes from one to the other, and an
      act of another device at that name before the next look.
      Found on 2026-12-26 in random programs with an act made for moves and
      equal files: 2 of 137 502 programs, one with the change of #339 and one
      without it, and one more in a short run before, which was red two times.
      The large count before the release, without that act, had one case near to
      it in 1.4 million programs (556011181, which stands under P-245).
      Numbers of programs: 790000198 and 731004398 (a removal takes the file),
      736000605 (a save of the other device replaces it). The words are
      `<number>:<number>:<lag>:<faults>+moves`.
      An idea: the row keeps the number of its file. When the file at the name
      has another number than the row, it is another file, also with the same
      text, so a removal or a new version in the cloud says nothing about it. It
      then counts as a new file at a name that is taken: it goes up, or it stays
      next to the other version. On a volume that keeps no numbers all stays as
      it is. Look first at the cases that need the rule of today: a save by a new
      file with the same text, a folder that comes back from a backup, and a
      restore from the trash all give a file another number, and there the
      removal of the other device has to go on.
      Done when a test does the steps with a removal and with a save of the other
      device, the file that got the name stays on both sides, and the three cases
      above end as today. 2026-12-26.
- [ ] P-411 (fault) Let a removal leave the file that another device put at the name. A removal
      compares the cloud object with the id of the row, and a scan can have given the row another
      id (`continue_plan_delete` in `core/daemon/src/executor.rs`). The order:
      1. A file is in sync. Another device removes its object in the cloud and puts a file with
         the same content at the name.
      2. A scan on this device finds that, and the row takes the id of the new object.
      3. The user removes the file here before the next transfer of it. The ids are equal, so
         the file of the other device goes to the trash of the cloud.
      Two readings, and the repair has to choose:
      - A normal file: it can be what the user meant. They removed the file that they saw, and
        it has this content.
      - An object of git: `git gc` removes it here because nothing here names it, and the commit
        of the other device can need it. That device still has it, and sends it again only when
        git there renews its date.
      `displaced_object` in `core/daemon/src/state_db.rs` has the id from before the scan. From
      the review of a repair for objects of git and from reading the code, not forced. After the
      first release. Done when a test forces the order for both kinds of files, and each one
      ends as its reading says. 2026-12-30.

### A file or a folder comes back, stays, or gets a second copy

- [ ] P-381 (fault) Give a new folder its new name with every file, also while Google Drive
      has a second folder of its name. Two devices make the same new folder in the same
      seconds. Until Vapor joins the two (`core/providers/src/gdrive/twins.rs`), files of
      this device can be in both. The user renames the folder in that time, and the move
      takes the one that the path stands for. The files of the other one come back under
      the old name, here and in the cloud. Nothing is lost.
      Four orders are known. "Wrong" was 5 of 5 runs, and since #452 the other two are the
      wrong ones:
      1. The own folder answers first, and the check of the name is in time: wrong in
         1.0.0-alpha.2, right since #452.
      2. The same with a slow check: wrong in 1.0.0-alpha.2, right since #452.
      3. The files go into the first folder before the own one is there, and the check is in
         time: right in 1.0.0-alpha.2, wrong since #452.
      4. The same with a slow check: right in 1.0.0-alpha.2, wrong since #452.

      With a change of only the capitals, the cloud can keep two folders, each with the files.
      That was seen with the second form below, before it changed the id in the index.
      Three forms of a repair were built (#464, closed; the branch
      `vap/rename-during-a-check` has the last one with its tests). Each review found the
      next fault:
      1. `move_object` said "not found" while there was another folder. The engine then drops
         the index rows of a move that the cloud is owed, and of a change of the capitals, and
         makes a second folder.
      2. The engine asked the provider before the move and waited, and it wrote the id of the
         first folder into the index at the start of the wait. A create with no answer stays
         on record for 24 hours (`can_come_late`), so a normal rename could wait that long.
         The id was wrong when the first folder left, and for a folder below the name. After a
         start, the path can stand for the own folder, and the move took only that one.
      3. Such a create did not count any more, an own folder of an earlier run did, and the
         index took the new id only on the note that the folder in the trash carries
         (`went_into`). But the check of a folder waits for the check of the cloud root, up to
         10 minutes when this device made that root too (`waits_for_a_root_check`). So after a
         start in that time, each rename of a new folder waited, with nobody else there. And a
         renamed file could wait for the check of a new folder that has its old name.

      To let the files decide when the id does not fit is wrong too: it breaks
      `an_owed_folder_move_leaves_alone_another_cloud_object_under_the_old_name`.
      What the next form needs: every move of a folder starts at one place (`RespellRunning`
      in `core/daemon/src/executor.rs`). A wait there may start only when a look saw two
      folders, never because no look was made yet. After a start, one read of the name says
      it: an own folder that is alone or the first one joins nothing. The wait needs an end by
      the clock, and then the move goes out as it does today. The write of the new id has to
      compare the old one. Below two cloud roots that become one, a folder in the trash has no
      note. An idea with no wait, only thought: give both folders the new name, and let the
      check join them there.
      These stay on purpose: two folders that cannot be joined (a file of one name with other
      content in each, more than 1 000 entries, 20 refusals), and another device that renames
      or removes the first folder in the same seconds.
      Done when the tests of that branch are green, a normal rename is as fast as before, also
      after a start and below a cloud root that this device just made, and a test holds each of
      these. After the first release. 2026-12-30.
- [ ] P-234 (fault) Follow two folders of a cloud folder on a disk that
      change names. The other device has `Photos` and `Invoices`, and lets
      them change names. Then two things go wrong on this device until the
      next whole scan, which can be a day away. A file can be missing: Vapor
      takes it out of its old folder, as it should, and does not bring it to
      the new one. It is in the cloud and in the trash of Vapor, so nothing
      is lost. Or a file stays in its old folder too, next to the new one.
      Until then a person can ask for a scan: `vapor reconcile`, or Sync Now
      in the app. The feed of the provider reports one move for one of the
      two folders and the files that appeared in the other one. For the rest
      it reports nothing, because a folder has that name again. Seen in four
      stories of a person on 2026-12-25, about one in 90 with two devices,
      and it comes again each time or each second time. Google Drive gives
      each object an id, so it should not have this; not checked yet. Done
      when a swap of two folders with files, and one of a folder with an
      empty one, end right with no scan. 2026-12-25.
      Seen in another form on 2026-12-31, in one of 117 rounds of a person on macOS
      (seed 529481148770005, round 88). Here a scan does not end it. This device swapped
      two folders, and the other device swapped them again 13 seconds later. After its
      second rename no folder had the first name in the cloud. Vapor uploaded a file of
      that folder once more then, and so made the folder new. The third rename found the
      name taken, so the person on the other device has a swap that stopped half-way, and
      one file became two, one in each folder. No text was lost, and both sides were the
      same, so a scan has nothing to repair. The judge calls it `came-back`, because the
      person had deleted another file with the same text before. That deletion was carried
      right. The same round again ended with a whole swap, and one file became two too, so
      the seed gives it each time. Why Vapor uploads an unchanged file there is open. Not checked on
      `1.0.0-alpha.2`, and not with Google Drive.
      The known limits of `1.0.0-alpha.3` say that Sync Now puts it right, and here it does not.
      A sentence more for the next version: when both sides have the file two times, delete the
      one that you do not want.
- [ ] P-252 (fault) Bring the files of a folder to its new place when
      another device moves the folder in the same second as Vapor. The user
      gives a folder another name or place, and Vapor makes the same move in
      a cloud folder on a disk. In that second another device moves the
      folder on. The feed of the provider reports the two moves as one, from
      the first name to the last one. Vapor compares only the first name
      with its own move. So it takes the report for its own move and drops
      it, with no line in the log (`settle_move` in
      `core/daemon/src/remote_sync.rs`). The removal at the name between
      still arrives. The files of the folder then go to the trash here, and
      they do not come to the new place until the next whole scan, which can
      be a day away. They are in the cloud, so nothing is lost. Until then a
      person can ask for a scan: `vapor reconcile`, or Sync Now in the app.
      Seen two times in 365 logs of stories of a person with two devices.
      One of the two ended right, because a later change in that folder made
      Vapor look again. The cause is from reading the code and both logs,
      and no test forces it yet. Done when such a move ends at the last
      place with no scan, and a move of Vapor alone still asks for no work.
      2026-12-25.
- [ ] P-113 (fault) Take `Photos` out of the cloud in `push-only` when
      this device has only `photos`, and the cloud holds both. A Mac finds
      `photos` at the name `Photos`, so the walk calls the cloud folder a
      clash and leaves it, and the mirror does not end exact. In `two-way`
      the walk carries that removal, on the evidence of the index. From
      reading the code. Done when the mirror ends with the files of this
      device only. 2026-12-24.
- [ ] P-118 (fault) Keep the trash folder of a volume while `vapor.json`
      cannot be written. An install that cannot store its device id has no
      name for that folder in this run. A local folder on a card or a
      share then gets a conflict copy after each change from the cloud.
      Done when such a run has one name for the folder, or says in the
      status why the copies come. 2026-12-24.
- [ ] P-119 (fault) Say what is wrong when a file has the name of Vapor's
      trash folder on a card. Each change from the cloud then leaves a
      conflict copy of the old version, and only the log names the cause.
      Done when the status names the file, or the trash takes another
      name. 2026-12-24.
- [ ] P-120 (fault) End an old version that a stop left under its
      temporary name without a scan. A move into the trash by a copy can
      still run when the daemon stops, and the file that it leaves has no
      record. The next scan gives it its name back. Done when the stop
      waits for that copy within its time, or the next start ends the
      file. 2026-12-24.
- [ ] P-122 (fault) Keep the right start of an owed move when the cloud
      refuses a change of a spelling. The user renamed `Photos` to
      `photos`, and a folder in it owes the cloud a move. When the cloud
      refuses the new spelling, `abandon_respelling` in
      `core/daemon/src/executor.rs` takes the start of that move to the
      new spelling too, and in the cloud the folder still has the old one.
      The move then looks in the wrong place. The worst end is one copy
      more on both sides, and a scan of everything settles it. No content
      is lost. From reading the code. Done when a test with a refused
      change of a spelling and an owed move below it ends with one folder
      on both sides and no copy. 2026-12-24.
- [ ] P-127 (fault) Keep the move of a folder whose old place another
      folder has. While a move is owed to the cloud, an upload into a new
      folder at the old place gives that path the id of the new cloud
      folder. The provider can then refuse the move, because the id is
      another one. The folder goes up again, and the moved one comes down
      as a second copy. No file is lost. This comes from reading the code.
      Done when a test with a new folder at the old place during an owed
      move ends with one cloud folder for each folder of the device.
      2026-12-24.
- [ ] P-130 (fault) Take no empty cloud folder of another device when the
      user removes a file. The user has a file `Top` where the cloud has a
      folder `Top`, and the open question is the one about files that do
      not sync in it. When the user removes the file, Vapor takes that for
      a removal of the folder. No file is lost: each one is compared. This
      was read in the code and not run. With the question about the file
      open, a run showed that nothing leaves. The question can say that a
      file has the name here. Done when a test is red first, and the
      folder of the other device stays, with a provider that has ids and
      with one that has none. 2026-12-24.
- [ ] P-131 (fault) Try again to remove an empty cloud folder that the
      cloud refused for good. A scan queues the removal of a folder while
      the index holds a row of a file in it. An empty folder has none, so
      it stays in the cloud when the refusal ends. Done when a scan takes
      such a folder after the refusal ends, and one that another device
      made stays. 2026-12-24.
- [ ] P-132 (fault) Ask the server of a network share before a deletion
      counts as done already. macOS remembers for up to a minute that a
      name is free. When the user removes a file here in that time, the
      provider answers "already gone" from that memory, and the file in
      the cloud stays. The next scan brings it back here. No file is lost.
      Done when a deletion on a share asks as `claim::metadata_at` does,
      also for a name that the memory holds in other capitals, and a test
      with an old answer proves it. 2026-12-24.
- [ ] P-133 (fault) Leave a file in its place when another device has it
      open to write and this device wants to remove it. The provider moves
      the file into the trash of the cloud folder first and compares it
      there. On SMB that look is refused while the file is open, so the
      file goes back to its name, and the deletion tries again, at most
      every five minutes, until the file is closed. The other device sees
      its file leave and come back. Done when a refused look is known
      before the file moves, or the listing of the folder decides, and
      S275 or S276 removes a file that the other device has open.
      2026-12-24.
- [ ] P-141 (fault) Give each folder that took the place of another one
      its new number, and not only the folders above an uploaded file. Two
      orders are left. In the first one a program saves a folder again as
      a whole, and an edit from the cloud in a folder below it makes a
      conflict copy that nobody needs. The second one needs a cloud
      without ids. The user removes a synced folder and makes an empty one
      with its name, another device sends a file into it, and then the
      file is removed in the cloud. The file stays here and goes up again.
      Both end with the next scan, after a day at most. A way: after a
      download, do what an upload does (`record_folders_with_no_id` and
      `compare_a_folder_that_took_a_place` in
      `core/daemon/src/executor.rs`). Done when a test of the first order
      makes no copy, and one of the second order keeps the removal.
      2026-12-24.
- [ ] P-146 (fault) Keep what Vapor knows of a removal that waits when
      another device made the folder again. The removal in work ends with
      `AnotherFolder`, and the mark of the second one, which waits, goes
      too. It then counts as one of the user, and an empty folder of
      another device can leave. Done when a test with the two leaves that
      folder. 2026-12-24.
- [ ] P-147 (fault) Say it when a folder stays for more refused files than
      one list holds. The list of a removed folder ends at 10 000 entries.
      With more files that the cloud refuses, the ones after them are
      never tried, and nothing says so. Done when each file is tried one
      time for each scan, or `vapor blocked` says how many were not.
      2026-12-24.
- [ ] P-161 (fault) End an old version with a very long name. With the
      trash off, it cannot get its name back when another file has it, and
      the name of a copy has no room (`give_its_name_back` in
      `core/daemon/src/conflict.rs`). It waits under its temporary name
      for good, and the passes of `core/daemon/src/files_aside.rs` try
      again with longer and longer pauses. Done when such a file gets a
      name that it can have, and no pass tries it again. The short name of
      P-160 does it. 2026-12-24.
- [ ] P-165 (fault) In a `pull-only` profile with a cloud folder on a
      disk, pair a file that moved along with its folder. The removal of a
      file waits for a running scan only when the row of the file has an
      id (`core/daemon/src/executor.rs`, the wait of a half rename). On a
      disk only folders have one, so a file can go to the trash and come
      down again. No content is lost. Done when that wait also counts the
      id of the folder above, and a test moves a cloud folder in
      `pull-only` with no download. 2026-12-24.
- [ ] P-174 (fault) Leave no rest of a folder whose removal stopped, with
      the trash off. A file that comes into a folder while Vapor removes
      it stops the removal, and no file is lost. In a cloud folder on a
      disk the emptied folder can come back at its place, and a rest stays
      in the folder of the day until the trash is on again. Done when a
      later step ends both. 2026-12-24.
- [ ] P-176 (fault) Keep the scan away from a version that an answer to a
      conflict set aside, until the answer is over. The trash refuses a
      version, and the answer is undone. Between its two renames the scan
      of the daemon can find the version that waits aside and make it a
      conflict copy. Then both versions are copies, no file has the name,
      and the daemon can take the empty name for a removal. No byte is
      lost: the cloud has its trash, and both copies go up. It needs a
      volume with no exchange of two files (exFAT, FAT32, HFS+, a share).
      `keep_with` in `core/daemon/src/conflict.rs`,
      `recover_set_aside_file` in `core/daemon/src/reconcile_walk.rs`.
      Done when a test runs the scan between the two renames and both
      versions have their names after it. 2026-12-24.
- [ ] P-177 (fault) Keep a removal by the user when the file left with a
      folder that goes back to its place in the cloud (`finish_respelling`
      in `core/daemon/src/executor.rs`). A file goes up under `in` before
      the feed says that the cloud has another folder there. The user
      removes the file while the move of that folder waits. The move takes
      the cloud file along, the row goes, and the file comes down one time
      in the folder that moved. A review found it, and nobody reproduced
      it. Done when a test with that order ends with the file on neither
      side. 2026-12-24.
- [ ] P-178 (fault) Do not take an old report of a move that this device
      made for news, on a cloud without ids (`DeviceRenames::settle` in
      `core/daemon/src/remote_move.rs`). The feed of a cloud folder on a
      disk is read between two moves of this device, and its answer is
      applied after the second one, later than the device remembers its
      own moves (30 seconds, or 5 with little memory). The folder that has
      the name here then gets the old name until a scan. A review found
      it, and nobody reproduced it. Done when a test with that order
      renames nothing on this device. 2026-12-24.
- [ ] P-180 (fault) Correct a time that a wrong clock wrote for another
      folder. While the clock of the device is ahead, another folder takes
      the path of a synced one, and the index notes a time in the future
      (`another_since_ms` of `sync_folders`). After the clock is right
      again, no row of that folder is renewed until the clock passes that
      time. A file that is removed in the cloud then goes up again. No
      file is lost. A way: `another_folder_in_a_list_since` in
      `core/daemon/src/state_db.rs` takes a time that is later than now as
      now. Done when a test with a clock that goes back keeps the removal.
      2026-12-24.
- [ ] P-185 (fault) Keep the owed move of a folder when another cloud
      folder takes its old place. The cloud is owed the move of a folder
      that it renamed too, and another device makes a new folder at the
      old place. An upload into that place writes the id of the new folder
      over the one of the move. The cloud then refuses the move, and the
      folder is on both sides under both names. No content is lost. Found
      by reading, not reproduced. Done when a test makes the new cloud
      folder while a move is owed, and one folder is left at the end.
      2026-12-24.
- [ ] P-188 (fault) Remove the record of a folder with no id when its last
      row goes. The record of a folder stays with no id while index rows
      are left at a place that its cloud folder left. When these rows go
      one by one and the empty folder leaves while Vapor does not run,
      nothing removes the record. A new folder at that place then counts
      as one that took the place, and one file that another device removes
      can stay here until the next scan. Found by reading, not reproduced.
      Done when the last row under such a record takes it along, and a
      test removes the files one by one. 2026-12-24.
- [ ] P-189 (fault) Keep the removal of a single file that both sides had
      moved back. The content of such a file is compared first, and its
      row goes for that time. When the user removes the file within a few
      seconds, before the comparison, the removal finds no row, and the
      file comes back from the cloud. Nothing is lost.
      `what_the_user_does_after_both_sides_moved_an_entry_back_stands`
      names this one case. A way: `take_the_common_name` in
      `core/daemon/src/remote_move.rs` keeps the row at the old place with
      the mark of a name that left both sides
      (`mark_rows_that_left_both_sides`), so that a deletion finds it by
      the id of the cloud file. Two points need a look first: who removes
      the marked row, and a folder with no number. Done when that test has
      no such case. 2026-12-24.
- [ ] P-190 (fault) Make no extra conflict copy on a share where the Mac
      makes the number of a file from its name. A download moves the file
      here aside and asks whether a worker read the same file. On such a
      share the new name gives another number, so the answer does not
      count. A file that the user only touched then stays as a conflict
      copy when the cloud has a new version. Nothing is lost. Nobody
      measured it. Done when the number counts only on a volume that keeps
      it, with a test of a number that changes with the name. 2026-12-24.
- [ ] P-192 (fault) Put a changed file back in a `pull-only` profile also
      when it has the size and the date of the synced one. The user or a
      tool changes a file on this device, and the mirror compares only the
      size, the date, the number, and the time of the last change of the
      file. On exFAT, FAT32, a network share, and Windows there is no
      number and no such time, so any other file with the same size and
      date stays. HFS+ has the number only, so a write into the same file
      with the old date stays there. On APFS nothing stays. The cloud stays right, and nothing is lost. The cases are named in
      `is_a_known_gap` in
      `core/daemon/src/runtime_file_moved_over_tests.rs`. Done when a
      report of the watcher for such a file reads its content one time,
      and the function has no case left. 2026-12-24.
- [ ] P-195 (fault) Keep the rows of a folder that a scan listed before
      Vapor moved it back (`forget_names_that_left_both_sides` in
      `core/daemon/src/reconcile_walk.rs`). The scan compares its old list
      after the move landed, finds the folder on neither side, and takes
      the rows away. An edit made in the wait can then become a question
      about two versions, and a file removed in the wait can come back. No
      content is lost. A review found it, and nobody reproduced it. Done
      when a test with that order asks nothing and brings nothing back.
      2026-12-24.
- [ ] P-198 (fault) Keep the record of an upload that landed in the trash
      of Google Drive (`forget_upload_try` in
      `core/daemon/src/executor.rs`). The provider says that the folder
      left, and the engine forgets the try as one that landed nothing.
      When the other device undoes the removal and the user saves again
      within seconds, the cloud holds the first save of this device and no
      record says so: a needless conflict copy comes, or a file that the
      user set back gets the version from before. Let the error say that
      Drive answered the commit with success, and keep the record then. A
      review found it, and nobody reproduced it. Done when a test with
      that order makes no copy and undoes no save. 2026-12-24.
- [ ] P-202 (fault) Keep a removal by the user when a folder goes back out
      of the trash of Google Drive (`take_back_out` in
      `core/providers/src/gdrive/mod.rs`, and `put_where_it_belongs` in
      `core/providers/src/gdrive/moves.rs`). The user removed a file from
      the folder before. The folder moves into one that leaves, Drive
      marks what it holds, and the move back takes it out of the trash.
      Drive brings the removed file back with it. No content is lost. A
      review found it by reading, and nobody ran it. Done when a test with
      that order ends with the file on neither side. 2026-12-24.
- [ ] P-203 (fault) Keep the move of another device that comes between a
      move and its move back (`take_back_out` in
      `core/providers/src/gdrive/mod.rs`). The window is one to two
      seconds. The move back asks nothing first and names a folder in
      `removeParents` that the object left, so it can undo the name or the
      place that the other device gave. Ask the real Google Drive first
      what it does with such a request. No content is lost. A review found
      it by reading, and nobody ran it. Done when the answer is in
      `docs/architecture/provider-onboarding.md` and a test with that
      order keeps the place of the other device. 2026-12-24.
- [ ] P-205 (fault) Take the old name away when another device renames
      what came here a moment ago. Another device copies a folder in the
      cloud, and gives the copy another name while its files still come
      down here. The new name comes here, and the old one stays too, as
      one copy more. The next whole scan removes it (at a start, or within
      24 hours). Nothing is lost. A file that another device moves into a
      folder that was just removed does the same. Seen in two random runs
      with their traces read: 31028 (the folder, red again in 4 of 48
      replays) and 34749 (the file, 12 of 48). No fixed test shows it yet.
      Done when a test forces both orders, and the old name is gone here
      with no whole scan. 2026-12-24.
- [ ] P-206 (fault) Take the old copy of a file out of the cloud at once
      when its folder takes the name of another one. The disk gives its
      files no number (exFAT, FAT32, a network share, Windows). A file
      gets another name, and then its folder and another one take the name
      of each other, before the cloud has the first change. The cloud
      keeps the file under its old name too, until the next scan. No
      content is lost. The cases are named in `is_a_known_gap` in
      `core/daemon/src/runtime_file_moved_over_tests.rs`. Done when the
      function has no case for them, and the whole table is green.
      2026-12-24.
- [ ] P-208 (fault) Make one conflict copy of a replaced version, also
      when the user restores its folder (`note_unrecorded_write` in
      `core/providers/src/gdrive/mod.rs`, and its call in
      `core/daemon/src/executor.rs`). Two devices save one file in the
      same moment, and the folder goes to the trash. The copy goes into
      the cloud root, and its check ends. The user restores the folder
      before the next try of the upload. The engine finds its own upload
      with no record there and starts a second check, so the same version
      comes a second time, in the folder. No content is lost. Look for the
      copy in the cloud root too, or remember which versions have one. A
      review found it by reading, and nobody ran it. Done when a test with
      that order ends with one copy. 2026-12-24.
- [ ] P-209 (fault) Carry the removal of a file to the cloud when the
      answer of its move comes after the feed. The order: the user moves a
      file, and the cloud makes the move. Another device moves it back,
      and the feed says both before the answer of the first move is here.
      The user moves the file back too, and removes it. The file is gone
      here and stays in the cloud, with no work left. Google Drive only.
      Nothing is lost. Seen in a form of
      `what_the_user_does_after_both_sides_moved_an_entry_back_stands`
      with steps of 6 seconds and an answer that came one tick after the
      feed. The test as it is does not show it. Done when that test passes
      with the answer after the feed too. 2026-12-24.
- [ ] P-212 (fault) Let a removed file come back one time only while a
      move is on record. Google Drive only, from reading, nothing was run.
      A move of this device had no answer, so its record stays for 24
      hours. Case 1: somebody renames the file in the cloud, this device
      looks at the old name first, and both names stay. When somebody
      removes the second name, that file comes back one time too. Case 2:
      the file went up again, and somebody removes `q.txt` and gives the
      file that name. A scan that hears it first takes the id off the row
      of the file, so the old path in the record decides, and the file
      comes back. That repeats with each more round of the same steps.
      Nothing is lost. The repair for case 2: end the moves of a path when
      the path alone decided (`send_again_what_a_move_took`). Done when a
      test holds both cases. 2026-12-24.
- [ ] P-222 (fault) Make no conflict copy of a large file that something
      only tagged while Vapor compares it after a download. Another device
      changes a file of more than 8 MiB, and the user only opened the file
      here. The worker of the download reads the file here in steps
      (`DisplacedFileCheck::run` in `core/daemon/src/local_hash.rs`). When a
      program tags the file during that read, the time of its last change
      moves, so the hash is of no use and the file here becomes a conflict
      copy. No content is lost. Found by reading, not reproduced. Done when
      a test tags the file in the middle of the read, and the new version
      lands with no conflict copy. 2026-12-24.
- [ ] P-235 (fault) Make one file in Google Drive when the other device
      renames a file and this device saves it a second later. The person
      has two files then, on both devices: the new name with the text from
      before, and the old name with the new text. Nothing is lost. The log
      says that the object that the cloud moved is another one than the
      entry that the index holds. Read, not proved: the save goes up before
      the feed tells of the rename. The cloud has nothing under the old
      name, so the save makes a new object, and the row takes its id. The
      row had the id of the renamed object until then, so a look by that id
      would find it. Seen in a round of a person on the test account. It is
      not the cause of the same end in a cloud folder on a disk (P-232).
      Done when such a round ends with one file under the new name, with
      the new text. 2026-12-25.
- [ ] P-243 (fault) Bring down a file whose folder got another name right
      before its download. Another device puts files into a new folder and
      gives a folder above it another name some seconds later. The feed names
      the files, and the look of each download still finds its file. The
      folder gets its new name, the transfer finds no file, and the download
      ends with no word. Then the feed tells of the rename as one move, and
      Vapor renames the folder here. It compares the folder after that only
      when work still waits under the old name (`settle_entry` in
      `core/daemon/src/remote_sync.rs`), and none does. The files are in the
      cloud and not on this device until the next whole scan, which can be a
      day away. Nothing is lost, and nothing says that files are missing: the
      queue is empty. Until then a person can ask for a scan: `vapor
      reconcile`, or Sync Now in the app. A story of a person showed it 1 time
      in 12. Forced on the model cloud of the tests, 10 of 72 cases in
      `two-way` miss files on this device, and 22 of 72 in `pull-only`, with each kind of
      cloud ids, so Google Drive can too. The gate `download_begins` holds
      the moment, and the rename comes with no entry in the feed until the
      transfer is over. A repair that is not in: remember the folder of each
      download that found no file, and compare the folder one time after its
      rename. It brings all these files. But on a cloud whose folders have no
      id (exFAT, FAT32, a network share), a file of the user can be up in a
      folder that it made again under the old name, while its row went along
      with the rename. The comparison then takes that file off this device,
      hours before the whole scan does. So the comparison has to tell such a
      row first. Done when a table of these orders is green in both modes, and
      when a file of the user in the renamed folder stays in each of them.
      2026-12-25.
- [ ] P-246 (fault) Keep a new file on this device when its cloud folder gets
      two new names during the upload. Another device gives a folder in a
      cloud folder on a disk another name, and Vapor works file by file. The
      user has a new file in a folder with that name here, and its upload
      starts before Vapor knows the new cloud folder. The cloud folder then
      gets one more name. The upload makes the folder with the first name
      again, for this file alone. Vapor renames the folder here to the next
      name, with the file in it. It finds no such file in the cloud, and
      takes it for one that another device removed. So the file goes to the
      trash of Vapor. It is also in the cloud, under the first name, so
      nothing is lost. The next whole scan brings it back to this device
      under that name (6 of 6 times in a test), and that can be a day away.
      Until then a person can ask for a scan: `vapor reconcile`, or Sync Now
      in the app. A test that holds the upload while the feed tells of one
      move of the folder is red each time. The same end was seen one time on
      Windows with a feed that tells of each file. That order is read and not
      forced: 12 tries were right. A move has the same gap, from reading the
      code: two folders change names here, and in the same seconds another
      device gives one of the cloud folders another name and makes a new one
      with the old name. The move goes into the new one, and the folder here
      follows the other one. The files are then in two folders, and a file
      can go to the trash here while it is in the cloud. Done when the row of
      a file does not follow a folder that its cloud object is not in, or
      when the upload waits for news of the folder. 2026-12-25.
- [ ] P-249 (fault) Keep a new file in a folder that its cloud folder left file
      by file. Another device moves a folder in a cloud folder on a disk, and
      saves a file in it at the same moment. The feed then names the files and
      not the new folder. The files follow here one by one. The old folder
      stays here because of a file that a rule hides, or it is empty and waits
      some seconds for its removal. It has the id of the cloud folder until the
      next scan. The user puts a new file into it, and the cloud folder gets
      one more name. When a scan sees that name before the new file is in the
      cloud, Vapor gives the folder of the user that name, with the new file.
      The file is then in that folder on every device, and no text is lost.
      Forced on a Mac: 1 of 80 times when only the order of threads decides,
      and each time when the scan comes before the removal of the old folder.
      It also comes each time when a hidden file keeps the folder and Vapor
      does not run during the last two steps. Six repairs were tried on
      2026-12-25, and a review found a fault in each one:
      1. The folder gives up the id when a file leaves it while its removal
         waits. The feed can hold that removal back for 4 seconds while a write
         runs somewhere in the cloud folder, so a part of the gap stays.
      2. Vapor asks the cloud about the folder when no synced file is left in
         it. With the answer "gone", the removal takes the empty folders of the
         user in it too, also in a hidden `.git`.
      3. The folder gives up the id with its last synced file. Then an emptied
         folder does not follow its next name in the cloud and is removed.
      4. The folder does not follow when no synced file and a new one is in it.
         After an index that was set aside no file is known yet, so a whole
         folder is copied on both sides.
      5. A note of the moment in `sync_folders.another_since_ms`. The folder
         then loses its record at its next rename, and in `pull-only` a hidden
         file can go with it.
      6. A file that follows here records the id of its new cloud folder, as a
         download does, so the old folder loses it with the first file. This
         is the cause, and the first one to try again after the repair of
         P-243: a file that waits for its download is forgotten when its folder
         gets another name. That repair must not take the new file of P-246 off
         this device. Before that repair, the new folder follows a next
         name as one, and the files that did not follow yet leave this device
         until the next scan. The form also gave up the id when the cloud has
         no folder there and a hidden file keeps the one here. Then such a
         folder does not follow a move that a scan finds.
      Done when the story above ends right with a hidden file and with an empty
      folder, and when the orders of the six forms still end as today.
      2026-12-25.
- [ ] P-233 (fault) Keep a file deleted when another device moves its folder
      at the same time. The user deletes a file here, and another device
      gave its folder another name or place a moment before or after. With a
      cloud folder on a disk, such a move can arrive file by file. The
      removal waits under the old path, the file comes down at the new path,
      and it is back on both sides. It is also back when the other device
      changes only the capitals of the folder while the removal is on its way
      to the cloud, also where each cloud object has an id. The same happens
      the other way around:
      another device removes a file or gives it another name, and this
      device gave the folder another name in that moment. The cloud folder
      then holds one file less than the index, so Vapor does not move it as
      one, and sends its files one by one, the deleted one too. Two folders
      that change names here at that moment end the same way. Here Vapor
      can see that nobody changed the file. The user deletes it again:
      nothing is lost. It is the most frequent fault in the rounds of a
      person, about one in 20 with two devices. Rounds of that day that show
      it (a later soak can draw other stories from a seed): seed 6, rounds
      1, 15, and 69, and seed 7, round 14; the other way around seed 6,
      round 18, and seed 7, round 51. A repair is a new rule for a deletion,
      so it needs a design round with the owner first. Vapor would remove
      the object at the new path only when all of this is true: the old path
      has a row and a removal by the user that waits; the cloud has nothing
      at the old path; the new object has the same name, size, and date; and
      it has the same content. The danger: a program copies a file with its
      date, and the first one is removed. That looks the same, and Vapor
      would remove the copy, which goes to the trash of the cloud. Done when
      the owner decided, and when a table of orders covers the copy too.
      2026-12-25.
- [ ] P-241 (fault) Take a deleted file out of the cloud when the cloud
      folder was away right after a rename of its folder. A person renames
      the folder `Photos` to `Trip`, and in the next second the cloud folder
      on a disk goes away. It comes back, and the person deletes a file in
      `Trip`. The cloud keeps the file in `Photos`, and so does each other
      device, until the next whole scan, which can be a day away. Nothing is
      lost. Until then a person can ask for a scan: `vapor reconcile`, or
      Sync Now in the app. One device is enough. Seen in a round of a person
      on 2026-12-25, one time in about 60 with one device. The cause is
      read, not proved: Vapor drops the deletions that waited while the
      cloud folder was away, and the scan at its return still finds the file
      under the new name. The later deletion is of a name that the cloud
      never had, and nothing looks at the old one again. Done when such a
      round ends right with no scan. 2026-12-25.
- [ ] P-239 (fault) Do not remove an empty folder that a person made a
      moment ago because the cloud lost another one with its name. The
      Finder calls each new folder `untitled folder` until the person types
      a name. The lid of this device is closed, the other device makes a
      folder and names it, and the lid opens. The feed gives both names, and
      Vapor queues a removal of `untitled folder`, which this device never
      had. When the person makes a folder here in the next three seconds,
      it vanishes before they type its name. The folder is empty, so no
      file is at risk. Seen in a round of a person on a disk (seed 7, round
      62). It happens in the cloud too: the person makes a folder here, and
      its first name is gone when they type the real one. Vapor then removes
      `untitled folder` from the cloud, and that was a new one of the other
      device ("Removed from the cloud", seed 39, round 93). The cause is
      read, not proved: the index has no row for a folder with no file, and
      the log has no line for the removal of a folder here. Done when Vapor
      removes only a folder that it made or saw before, on both sides, the
      log names each folder that it removes, and such a round ends right.
      2026-12-25.
- [ ] P-232 (fault) Make one file of a rename on one device and a save on
      the other one at the same moment, in a cloud folder on a disk. One
      device renames a file, and the other one saves it a second later. The
      person has two files then: the new name with the text from before, and
      the old name with the new text. No text is lost. The save of the other
      device is a new file on the disk, so its number is not the one that
      the index holds, and the rename becomes an upload
      (`data-flow.md` §Local to remote, item 14). In Google Drive the save
      goes into the renamed object. The rounds of a person count such files
      (`old_texts_kept` in the report of `./scripts/soak.sh --load person`).
      Done when such a round ends with one file under the new name, with the
      new text, and no edit is ever replaced. 2026-12-25.

- [ ] P-228 (fault) Leave no record of a removal that sent nothing. The
      provider looks at the path first, and when the object is not there it
      answers with an error before any request. The engine cannot tell that
      error from one after the request, so the record of the removal stays
      for 24 to 48 hours. When another device removes the file in that time,
      this device takes the removal for its own and sends the file up again,
      one time. No file is lost. The idea: the answer of `Provider::delete`
      says that nothing went out, and the engine ends the record of that
      request. The end of a stop can do the same for a removal whose answer
      came after the last tick, or that the stop put off: today its record
      says that it is still out. Done when a removal whose look finds no object leaves no
      record. A run with Google Drive found it: a folder that the user
      replaced while another device moved the old one (S288). 2026-12-25.
- [ ] P-247 (fault) Make no conflict copy of a version that Vapor itself
      replaced. The other device saves a file, and this device brings the
      new text down. In the same moment the person gives that file and
      another one each other's name. Seconds later a conflict copy with an
      older text appears on both devices, and nobody caused it. No text is
      lost. Seen in a round of a person on a disk (seed 38, round 11), one
      time in six runs of it. The log says "Recovered a local item that was
      set aside before a crash as a conflict copy" (`reconcile_walk.rs`),
      and there was no crash. The cause is read, not proved: a download sets
      the old version aside while the new one takes the name
      (`conflict.rs`), and the file moves in that moment, so the old version
      stays aside until the next walk of the folder. The other way is two
      folders that get each other's name while a file came down into one of
      them (seed 31, round 88, and seed 45, round 76). Its cause is read too:
      the old version waits in its folder for 3 to 5 seconds, until Vapor has
      asked whether a program has it open, and it moves along with the folder.
      `FileAside::end` (`core/daemon/src/files_aside.rs`) then finds the other
      folder at the old path, answers `End::Gone`, and Vapor forgets the file.
      A plain move of the folder is enough too, when a scan comes soon after it.
      Seen on 2026-12-30 (seed 528166881920610, round 7, on a disk, `30ce9a8ac`):
      the new texts of two files came down, this device moved their folder in
      that moment, and a scan 90 seconds later made two copies. With no scan
      Vapor looks at the old path for 10 minutes (`End::Missing`), and no copy
      comes. So a test can force it: a file waits, its folder moves or changes
      names with another one, a pass runs, and then a scan. The judge of the soak
      excuses such a copy (`OLD_VERSION_MOVED` in
      `tools/soak/src/driver/rounds.rs`); that rule goes with the repair. Done when
      a forced rename at that moment leaves no copy, for two files, for two
      folders, and for one folder that moves, and a version that
      was set aside before a real crash still becomes one. 2026-12-25.
- [ ] P-250 (fault) Make no copy of a text that the other device had seen
      when it saved over it, in Google Drive. This device saves a file. The
      other device sees the new text and saves the file some seconds later.
      Then `recipe~conflict-replaced-….txt` appears on both devices. The
      file itself has the last text, and no text is lost. Seen in a round of
      a person (seed 42, round 3). The log says "Two writes of one file
      landed in Google Drive at the same moment". The cause is read, not
      proved: the check after an upload (`data-flow.md` §The check after a
      Google Drive overwrite) reads the versions of the file some seconds
      later. A save that came after ours in full sight looks the same there
      as one that came at the same moment. An idea: each Vapor writes on the
      object which version it saw, so the check can tell the two cases
      apart. A save by another program has no such word, and keeps its copy.
      Done when a second Vapor that saw the text makes no copy, and two
      saves at the same moment still keep both. 2026-12-25.
- [ ] P-263 (fault) Show a file one time after the user put it back from the
      trash and the other device gave it another name. The user deletes a
      file on this device and puts it back some seconds later. About two
      seconds after that, the other device gives the file another name. Then
      this device has the file under both names, and the next whole scan
      sends the old name up again, so both devices have it twice. The user
      sees two files with one text, and deletes the old name again. No text
      is lost. Seen in a round of a person with a cloud folder on a disk
      (seed 47, round 31), and in each of four more runs of it on `main` at
      `8cb2ae2a5`. The log says "preserving local file of unknown provenance
      over a remote deletion": Vapor finds no row that it trusts for the old
      name (`row_behind_a_cloud_removal` in `core/daemon/src/state_db.rs`),
      6 s after "Upload skipped: the cloud already holds these bytes" for
      the same path. That skip writes a row (`record_upload_index` in
      `executor.rs`), so something takes the row away in between, or one of
      the checks turns it down. Which one is not known, and the code was
      read only to that point. The four steps alone do not show it: 38 short
      stories on `main` ended right, with and without another file with the
      same bytes, with the file away for 2 to 12 s, and with the cloud
      folder gone before. In the long story the cloud folder came back 4 s
      before the file did, a scan ran, and other files were on their way.
      Begin with that round, and a log line that names the check. Done when
      the old name goes to the trash of Vapor here with no scan, and a file
      that really is another one stays. 2026-12-25.
- [ ] P-273 (fault) Leave no file at the old place when the user moves a
      folder on right after both sides moved it back. The user moves the
      folder `in` into `pics`, and Vapor moves it in the cloud. Another
      device moves it back to `in` before it hears more, the user moves it
      back here too, and then on to `album`. Between the first and the last
      of these lie less than two seconds. The folder ends at `album` with
      all its files, on both sides. But one or all of the files are also at
      `in`, on both sides and with the same text. No text is lost. The user
      deletes the folder `in` again. Only in a test so far, with a cloud
      that has ids, as Google Drive has. The count: the acts at 144 moments,
      with 0 to 5 looks of Vapor between them. With looks 250 ms apart 12 of
      72 moments leave files at both places at `281d56f19`, and with looks
      one second apart none of 72. The fault is older than the change that
      made it visible (#298): the code before it leaves them at 14 of
      the same 72 moments. The whole table of what the user does after both
      sides moved an entry back meets three of these moments. It names them
      as a gap (`is_the_gap_of_a_folder_that_moves_on` in
      `runtime_cloud_rename_tests.rs`). The cause, from the log and the
      code, not proved by a repair: the cloud is owed the move of the folder
      to `album`. While it is, `take_the_row_of_a_removed_file` in
      `core/daemon/src/remote_move.rs` answers that no row says that this
      device had the file at `in` (`owed_moves_clash`). So the removal of
      that file reads the cloud file as one that this device never had
      ("Kept a cloud file that this device never compared; downloading it
      again"). The likely repair is small: the removal waits until the owed
      move is over or given up, as it does for work that runs at that path
      (`RowOfARemovedFile::WorkRuns`), and asks again. Look first at a move
      that is owed for hours, because the cloud does not answer: the wait
      needs an end and a reason in the status. Done when the 144 moments
      leave each file at one place, and the gap is out of the table.
      2026-12-25.
- [ ] P-266 (fault) Remove a file here that the other device gave other
      capitals and then deleted. The other device renames `budget.xlsx` to
      `BUDGET.xlsx` and deletes it about one second later. On this device
      `budget.xlsx` stays until the next whole scan, which can be a day
      away. The scan moves it to the trash of Vapor. No text is lost. Until
      then a person can ask for a scan: `vapor reconcile`, or Sync Now in
      the app. Seen in a round of a person with a cloud folder on a disk
      (seed 48, round 23), and in each of four more runs of it on `main` at
      `8cb2ae2a5`. Both changes come in one look at the cloud folder. The
      new capitals are not carried to this device, but the removal of
      `BUDGET.xlsx` is queued, and the plan drops it. The log says "this
      device stores the entry under another spelling; nothing to remove"
      (the plan of `ApplyRemoteDelete` in `core/daemon/src/executor.rs`,
      `LocalSpelling::Other`). That line is right for two files that differ
      only in capitals, which a cloud can hold. It is wrong when the index
      has a row for `budget.xlsx`, this device has the file as the row says,
      and the cloud has nothing at both spellings. Not checked with Google
      Drive, where each object has an id. A whole folder can do it too:
      another device gave a copied folder other capitals and deleted it one
      second later, and its 19 files stayed here until the scan (seed 50,
      story 84, with the repair of the traded names). Done when a rename to
      other capitals and a removal that come in one look take the file away
      here with no scan, and a file that differs only in its capitals from a
      removed one stays. 2026-12-25.
- [ ] P-268 (fault) Take an emptied folder out of the cloud also when the
      folder above it moves in that moment. This device gives the folders
      `Trip` and `Música` each other's name, and moves `Música` into
      `Trip/details` about nine seconds later. The files of the old
      `Música/details` leave the cloud, as they should, and the removal of
      that folder still waits for them ("waiting for the entries under a
      deleted folder to leave"). Then the cloud folder `Música` is moved,
      and Vapor withdraws the removal: "Withdrew the intents that the move
      of a folder made needless", with `deletions=2`. So the empty folder
      `Trip/details/Música/details` stays in the cloud, and no person made
      it. All files are right on both sides, and this device does not have
      the empty folder. A person sees it on the other device, and can delete
      it there. Seen in a round of a person with a cloud folder on a disk
      (seed 49, round 16), and in each of four more runs of it on `main` at
      `8cb2ae2a5`, and in four with the upload that makes its folder at the
      last step (#318). The withdrawal is right for a removal whose files
      came along with the folder. It is wrong for a folder that is not on
      this device any more. No check of the rounds looks for such a folder:
      an empty folder does not sync, and the driver was changed for this
      run. Not checked with Google Drive. Done when the emptied folder
      leaves the cloud after such a move, and a folder that the other device
      made there in the meantime, or that holds a file, stays. 2026-12-25.
- [ ] P-274 (fault) Take the old object out of the cloud when a file is
      saved right after its folder got two new places. This device renames
      the folder `Work` to `Reading`. Some seconds later it gives `new
      project` and `details` in it each other's name, and renames the folder
      again, to `Reading/Work`. Then the person saves `naïve plan.txt` in
      it. The other device has the file twice then: with the new text at
      `Reading/Work`, and with the text from before at `Reading/details`. A
      whole scan takes the old one away, which can be a day later. No text
      is lost. Until then a person can delete the old file, or ask for a
      scan: `vapor reconcile`, or Sync Now in the app. Seen in a round of a
      person with a cloud folder on a disk (seed 52, round 31, on a runner
      of GitHub, at `281d56f19`), and in the one more run of it on a Mac.
      What the log shows: Vapor moved the cloud object to `Reading/details`,
      the place of some seconds before, when the folder had left it here
      already. The folder `Taxes 2026` next to the file was then taken to
      its right place. For `naïve plan.txt` no line follows until the scan,
      58 s later: "Removed from the cloud ... cause=it was deleted on this
      device". Read, not proved: the save gave the file another content, so
      nothing pairs it with that object any more, and it goes up as a new
      file. Not checked with Google Drive. Done when a forced save at that
      moment leaves one file on both sides with no scan, and an object that
      another device changed in that time stays. 2026-12-25.
- [ ] P-275 (fault) Carry a rename of the other device that came right
      before the cloud folder went away. The other device renames
      `School/Résumé copy.docx` to `contract final.docx` while the lid of
      this device is closed. The lid opens, and Vapor queues the removal of
      the old name and the download of the new one. Then this device has no
      way to the cloud for some time. When the cloud folder is back, the
      person renames the folder `School` to `new project`. At the end both
      devices have the file under both names, and a scan does not change
      that. No text is lost. The person deletes the old name again. Seen in
      a round of a person with a cloud folder on a disk (seed 52, round 66,
      on a runner of GitHub, at `281d56f19`), and in the one more run of it
      on a Mac. What the log shows: the removal waited in the queue when the
      cloud folder left. At its return Vapor dropped it with six others
      ("Dropped deletions queued while the sync root was missing",
      `forget_the_outage` in `core/daemon/src/runtime.rs`), because a
      removal of that time can be one of the outage. The scan that follows
      compares the two sides, and would find this one. But the person
      renamed the folder before that. The file went up at its new place as a
      new one ("Server-side move not possible; uploading instead"). Not
      checked with Google Drive, where an object has an id. Done when a
      removal that Vapor heard of before the cloud folder left still counts
      after its return, also when the folder of the file gets another name
      at that moment, and a removal that only the outage caused removes
      nothing. 2026-12-25.
- [ ] P-292 (fault) Keep a new folder under its name when the old one got another name
      at the same moment. The user installs a new version of a folder, as a package
      tool does: the old `lib/b` gets the name `lib/b.old-h4`, the new one gets the
      name `lib/b`, and the old one is removed.
      What a user sees: there is no `lib/b` at the end. Its new files stand in
      `lib/b.old-h4`, the folder that the user removed, on both sides and with no word
      about it. No text is lost. To repair it, give the folder its name back.
      The order (247019135, times in seconds): 160.8: the request that gives the cloud
      folder the name `b.old-h4` goes out, and its answer comes late. 162.9: Vapor
      works file by file. 167.7: the new files of `lib/b` go into the old cloud folder,
      because it still stands at `lib/b`. Then the late rename lands. 170.7: Vapor
      follows the objects ("Renamed the local file instead of downloading a moved cloud
      object", from `lib/b/index.js` to `lib/b.old-h4/index.js`).
      Close to the second order of P-280, where the file is deleted in place of moved.
      Repair it together with the second order of P-280 and P-330. The idea is in P-280.
      Seen in 1 of 1 785 458 new random programs, one of four writes gets no answer.
      The words: `247019135:247019135:8000:true4:all`.
      Done when a test holds that rename until the new files are up, and at the end
      `lib/b` has the new files and `lib/b.old-h4` is gone, on both sides. 2026-12-26.
- [ ] P-303 (fault) Leave no second folder in Google Drive when a synced folder gets its
      name back. The order, seen on the test account:
      1. Somebody gives the synced folder `lib` a name that another folder has. Its
         files stay on this device.
      2. The user makes a new file in `lib` here. The cloud has no folder at that path
         now, so Vapor makes one, and the new file goes into it.
      3. Somebody gives the first folder its name `lib` back. Now two folders have the
         name, and a path stands for the older one.
      What a user sees: all files are on this device. The new file is in the second
      folder in Google Drive, and another device does not get it. The question about
      the name comes with the next whole scan only, because Vapor made both folders
      and the second one is less than 10 minutes old. Three minutes after a scan it
      was not there. That the next scan asks is read in the code and not seen.
      It takes a new file in the minutes between the two names, so it is rare.
      A way to look at: join the folder that Vapor made for the upload into the older
      one, as for two devices that make one folder at the same moment.
- [ ] P-289 (fault) Send a save over its own object when the answer of the
      move before it was lost. The user moves a file, and Vapor sends the
      move to Google Drive. The connection goes away before the job of the
      move is over, so the move lands and Vapor does not know it. The user
      saves the file with no connection. When it is back, Vapor finds the
      moved object under the new name and takes it for the version of
      somebody else. The old text keeps the name of the file, and the save
      goes into a conflict copy, on both devices, with a question that
      nobody needs. No text is lost. Seen one time on the real Google Drive,
      in a round of two people. A forced order on the model of Google Drive
      gives it each time: 18 of 18 with the answer of the move lost, for a
      move to another folder, to the top folder, and a new name, with a save
      0, 6, or 40 s later. It comes too when the move is answered and the
      look at the new folder after it is lost: 12 of 12, and none of 6 for
      a move to the top folder, which needs no such look. With one second of
      connection after the move it is right, 54 of 54. The code before #328
      does exactly the same. The record of the move
      (`AskedMove` in `core/daemon/src/state_db.rs`) names the object and its
      new path. The plan of the next try looks for a file with the same
      content to pair with the object, and the save changed the content, so
      it finds none and plans a first upload onto an object of somebody else.
      The plan of an upload can ask the record first: an object with the tag
      of a move to this very path is the own one, so the row follows it and
      the save is an edit. P-224 is the same loss for a first save. It waits
      for the time after the first release, because no text is lost.
      A first repair (#335) is not merged: its review found two orders in which it
      sends a new file over an older text that `main` keeps. In both, the line at the
      path says which text was there and not which file. So the line has to end when
      the file leaves the path. The two orders come into the tests first.
      Done when a test loses the answer of a move and saves the file before
      the next try, and the save goes over the moved object with no conflict
      copy. 2026-12-26.
- [ ] P-320 (fault) Let a removal wait while the move of its folder is not
      settled. The user moves a folder, another device moves it back, the user
      moves it back too, and then removes or renames a file in it. When the
      answer of the first move comes after that, the index has the files at the
      other place for some seconds. A removal that runs in that time finds no row
      and reads the file in the cloud as one that this device never had. So the
      file comes back, and a renamed file is there under both names. No text is
      lost. The repair of the wake (#356) took out the way that came each time.
      Two ways are left, and both are rare:
      1. The walk of the folder, which starts at the end of the move
         (`finish_respelling`) or when a removal finds nothing in the cloud
         (`PlanOutcome::LeftBothSides`), lists the folder before the rows are
         back. It meets the file in the cloud with no row and queues its download.
         A cloud with no ids (a folder on a disk) has no guard there. Google Drive
         has one while the removal is in the queue.
      2. The removal waits 1 second for the move (`RESPELL_WAIT`) and is due
         before the rows are back. With ids `take_the_row_of_a_removed_file` finds
         the row at the other place. With none, the file comes down again.
      The same root has one more order, which loses nothing: an edit waits for its
      name in such a folder, and it runs before the rows are back. Then both texts
      stay, as two files.
      From reading the code, by a review and by the worker. Not seen in a test:
      the whole table of these moves (72 cases) was green in 20 of 20 runs after
      #356. The known gap `is_the_gap_of_a_folder_that_moves_on` is next to it. An
      idea for the rule, not tested: a removal with no row, and a walk of a folder
      with no rows, first ask if a move of that folder or of one above it has no
      settled end, and wait for it. The wait ends with the move. Done when a
      forced test holds the answer of the first move over the acts of the user, on
      a cloud with ids and on one without, for both ways, and the file stays
      removed. 2026-12-27.
- [ ] P-328 (fault) Carry the records of a folder to its new name also when the answer of its
      move is lost. No text is lost.
      What a user sees, with one device alone and `two-way`: they give a folder another name,
      the cloud makes the move, and the connection drops before the answer comes. In the
      seconds before the next try they edit or remove a file in the folder. An edited file has
      its old text again, and the edit is next to it in a conflict copy. A removed file comes
      back on both sides. A user who touches nothing sees nothing.
      Forced, with no scan in between: red with a cloud folder on a disk for a change of
      capitals and for another name, and red with ids for another name. With ids and a change
      of capitals it is red only when a scan runs in that time.
      A second way in, from reading: between two tries no move is out, so nothing says to a
      scan that the records under the old name are on their way. For a change of capitals it then
      forgets them. While a move is out, a scan keeps them (#361).
      Next to it, from reading, and the same before #361: with ids, a scan that runs while the
      move of a change of capitals is out takes the id of the folder from the row of the old
      name. When the answer comes, the folder has no id in the index until the next scan, which
      compares its files by content.
      Not known: since when, the exact step, and whether the real Google Drive does it. A lost
      answer is recognised by the id there in some cases.
      Where to begin: a move whose answer is lost first asks whether the folder is at the new
      name already, also with no id, by the files that the records name.
      Done when a test of its own loses the answer of a move, with and without ids, with and
      without a scan, and an edit and a removal both hold. 2026-12-27.
- [ ] P-329 (fault) Pair a folder that another device takes out of one that gets another name
      here at the same moment. Google Drive only. No text is lost.
      What a user sees: they give a folder another name here (`in` to `album`). At the same
      moment another device moves a folder in it to another place (`in/more` to `other/more`).
      At the end the files of `more` are there twice, on both sides: in `album/more` and in
      `other/more`. A later scan does not change that.
      Forced, with the end the same on `main` and with the repair of P-325 and P-326: double in
      all four forms with ids, and right in all four without ids.
      Why, from reading: the cloud names the folder by its id at `other/more`, the index still
      has it at `in/more`, and this device has it at `album/more`. No side has it where the
      index says, so the two do not pair, and Vapor works file by file.
      A way to do it: when the move is over, and before the comparison of `album` runs, look at
      the folder that holds the new place. The rows are at `album/more` then, and the id pairs
      the two with no transfer. Only to leave such a folder out of the scan made it worse in a
      first try: the files were gone from this device for up to a day, because nobody looked at
      `other/more` again. Done when the four forced forms end with one copy and no transfer, and
      a test shows that the look always comes. 2026-12-27.
- [ ] P-325 (fault) Take the late news of an own move that the user took back for old
      news. Two forms of a repair were built and stopped, because each made another order
      worse. It waits behind the repair of P-282. No text is lost.
      What a user sees: with one device alone, they give a folder another name, take
      it back, and remove or rename a file in it. Some seconds later the removed file
      is there again on both sides, or the renamed one is there under both names.
      Sometimes a second copy of another file is there too, under the name that the
      user took back.
      The order:
      1. Vapor makes both moves of the folder in the cloud.
      2. The news of the first one comes only now, without the second. Vapor takes it
         for a move by another device and moves the folder here again.
      3. Work under the old place makes a folder there. The news of the second move
         comes, and its place is taken, so there are two folders.
      4. The download of the removed file waits 3 seconds for a removal at its own
         path. The removal waits at the other path, so the file comes back.
      It is older than #353. Not proved: that Google Drive gives such news. The cloud of
      the tests does it on purpose. First step: on the test account, move a folder and
      move it back within a second, and look in the feed for an entry with the place in
      between. A cloud folder on a disk is open too.
      Both forms kept the places that this device gave to an entry, by its id, and followed
      no news of an earlier one. That closes this order: 0 red in 26 800 repeats on Linux.
      It breaks another one: Google Drive often names no own move, so a note stays for
      hours. Then another device takes the folder back, the news looks old, and a file with
      an edit that waits is there two times at the end. On `main` there is one.
      What the next form must have: an own move is old news only while nothing else happened
      to that entry since. It asks the cloud by the id where the folder is now, and the
      other changes of the page wait for that answer. It holds for folders only, or the look
      finds a file by its id too. It is not worse than `main` in the orders that stopped the
      two forms.
      The test of this shape, `late_news_of_a_folder_move_brings_no_removed_file_back`, does
      not run since 2026-12-29, because it was red now and then on GitHub's Macs. So nothing
      holds this until the repair is there. Done when the `#[ignore]` of that test is gone,
      and the test is green in a loop next to the other tests, on macOS and on Linux: it was
      red in 185 of 412 such runs on macOS and in 57 of 874 on Linux. 2026-12-27.
- [ ] P-386 (fault) Delete a file in the cloud whose name this device cannot hold.
      Google Drive keeps a name with a NUL character, or one of 300 letters. A
      deletion of such a file in the cloud first looks at its path here
      (`a_link_in_the_way_of_a_deletion`, `keep_cloud_file_of_present_path` in
      `core/daemon/src/executor.rs`). The disk refuses the look, and the
      deletion takes that for a fault that passes. Two cases:
      1. A `push-only` profile removes what only the cloud has, and cannot remove
         such a file.
      2. The user deletes a folder here, and its copy in the cloud holds such a
         file. The folder stays in the cloud with that file.
      In both Vapor tries for some minutes, shows a file that failed, and ends. In
      case 1 the next scan of everything begins again. No file is lost.
      The simple repair is wrong: to end each such deletion with nothing done.
      `continue_plan_directory_delete` plans the folder again until each file in
      it went, was asked for again, or has a failure on record. With none of these
      it plans the folder with no end. A mirror has to delete the file, because
      nothing here can have its name. In `two-way` the file never synced, so it
      stays, and the folder with it (`stays` in that function).
      Found by the review of the same fault in a removal on this device. After the
      first release. Done when a `push-only` profile removes such a file, when a
      `two-way` deletion of a folder that holds one ends with the file still in the
      cloud, and when neither shows a file that failed. 2026-12-30.
- [ ] P-399 (fault) Take a file off its old name when it gets the name of a new file with
      the same text. Google Drive only. The order, which needs no luck:
      1. `old.md` is in sync. The user saves `new.md` with the same text.
      2. A few seconds later, another device gives `old.md` the name `new.md`.
      3. A look of this device at `new.md` comes before the entry of the rename: the look of
         the upload, or the one that checks the new file after it. The file that was
         `old.md` has the name, because Google Drive made it first.
      4. The entry of the rename comes after that. The provider knows the file under
         `new.md` already, so the entry says nothing of `old.md`.
      What a user sees: `old.md` stays on this device with no file in the cloud, until the
      next whole scan, up to a day later, or until Sync Now. No text is lost, and nothing
      goes to the cloud. With the model of Google Drive, where the upload lands 4 seconds after
      the save, the old name stays when the rename comes from 1.25 to 6 seconds after the save
      (36 of 40 runs), and it goes with an earlier or a later one. 1.0.0-alpha.2 does the
      same. S375 holds it as a known gap.
      The cause, from reading the code: the row of `new.md` takes the id of the file
      (`record_remote_id` in `core/daemon/src/executor.rs`), and the row of `old.md` loses it
      (`set_sync_index_remote_id`). `look_at_the_old_place` runs next and asks only for rows
      that an earlier look marked (`files_displaced_from`). This row has no mark.
      The plan, about 25 lines:
      1. Read which file has the id in the index before the row takes it. Then ask for the
         look at that old name too, while a file is still there.
      2. That look is the removal of today (`ApplyRemoteDelete`) with each of its checks:
         the cloud has nothing under the old name, and the file here is the one of its row.
         A file with an edit stays. So there is no new rule for which file wins.
      3. Do it where a download ends and where a download finds the same text here. Both call
         that function today. Do it too where an upload finds the same text in the cloud
         ("Identical content converges silently"), which does not. The walk gives a row
         another id too (`settle_moves` in `core/daemon/src/reconcile_walk.rs`): test first
         whether an old name in another folder stays there, and leave the walk alone when it
         does not.
      4. The forced order is the direct test: the rename comes at some moments before the
         upload and after it, for an old file with a tag of Vapor and one without.
      The repair removes files on this device where two files have one text, so it needs the
      long random search again. That is why it does not hold the release (coordinator,
      2026-12-30). Done when that test is green, and red without the repair, when an edited
      `old.md` stays, and when S375 has no marker and no check for a look that failed.
      2026-12-30.
- [ ] P-412 (fault) Keep the name for a save in a folder that was moved right before a
      crash. The user makes a folder, moves a file into it, and moves that folder into
      another one. Vapor sends the move, the cloud makes it, and the daemon ends before
      it has the answer: a crash, or a power cut. The user saves the file, before Vapor
      starts again or in its first seconds.
      What a user sees: the file has its old text, on both sides. The save is whole in a
      conflict copy next to it. With Google Drive Vapor asks which of the two stays. No
      text is lost.
      Why: the index has no record of the moved folder yet. A move records no folder
      that it makes. The next scan does. Without that record Vapor knows the folder
      again only by its files, and the save changed one. So it gives the move up ("the
      folder under the new name is no longer what the index describes",
      `folder_is_still_the_renamed_one` in `core/daemon/src/executor.rs`) and goes file
      by file. At the new path the index has no row, the cloud has the old text, and the
      device has the save: two versions with nothing in common.
      A folder that a scan recorded is safe. On a disk that does not tell its folders
      apart, no folder is.
      Seen in the soak of 2026-12-30 (`two-way-coding-crash`, seed 528166881920806, a
      cloud folder on a disk, Linux, `30ce9a8ac`). Forced on that day on `main` and on
      alpha.2, 36 orders on each, with the same end in each order: 24 have the save in a
      copy, and the 12 with a recorded folder are right. One stop is enough.
      The order for a test: the cloud makes the move and its answer waits, the daemon
      stops with no further tick, the user saves the file, and the daemon starts.
      Two ideas, not tried. A move records the folder that it makes, as an upload does
      (`record_folder_ids`); today its answer names no folder. Or the row at the old
      path and the record of the open move say that the cloud has the text of the last
      sync there, so the save is a change on one side only.
      Done when a forced test has the save under its name on both sides and no copy,
      with Google Drive and with a cloud folder on a disk, and a text that another
      device saved there in that time still gives two versions. Until then the judge of the
      soak counts such a file and is not red (`tools/soak/src/driver/cut_moves.rs`): about one
      full run in four meets one. That rule goes with the repair. 2026-12-30.
- [ ] P-415 (fault) Record each folder above a file that goes up to Google Drive. The order:
      1. A program empties `exports` and `exports/sub` on this device and makes both anew.
      2. A file goes up from `exports/sub`. When Google Drive confirmed that folder in the 5
         seconds before (`FOLDER_WRITE_TRUST`), the answer names only that one. So the index
         keeps the number of the old `exports`.
      3. Another device changes the file, or removes it.
      What a user sees: the change leaves one conflict copy, or the removed file stays on this
      device and goes up again. Nothing is lost. The next download into the folder or the next
      scan from above it ends the state. `1.0.0-alpha.2` does the same.
      The cause, from reading the code: the row of each file in a folder that is another one
      than the index knows is no evidence (`row_is_of_an_entry_elsewhere`), and the end of an
      upload records only the folders that the cloud named. The end of a download records each
      folder above the file (`record_the_folders_of_a_landing` in
      `core/daemon/src/executor.rs`).
      The plan: do the same at the end of an upload, with what told the folders before the
      upload read its file (`folders_here` of its plan), because the user can have replaced a
      folder since. Done when a test with a cloud that names only the lowest folder is green,
      and red without the repair. 2026-12-30.
- [ ] P-421 (fault) Remove the cloud folder too when a folder goes in the middle of a scan.
      The order:
      1. A scan compares the folder that holds `Work`. Both sides have `Work`, so the scan
         goes into it later.
      2. The user renames or removes `Work` on this device in that moment, and the watcher
         does not tell of it.
      3. The scan comes to `Work`. The folder is gone here, so the scan asks for the removal
         of each file in it, and not for the one of the folder.
      What a user sees: an empty folder `Work` stays in the cloud, for good. Each file is right
      on both sides then, and nothing is lost. The index has no file under `Work` any more, and
      the walk asks for nothing else (`sync_index_has_unhidden_rows_under`). The row of the
      folder in `sync_folders` stays, with its cloud id.
      Forced on 2026-12-30 on `main` (f5a9fe914), on 30ce9a8ac, and on `1.0.0-alpha.2`, with
      the same result: a rename, a removal, and a move into another folder, each before one
      of the first four lists of a scan. With the word of the watcher all 12 orders are
      right. Without it 7 of 12 are wrong after the scan. In 5 of these a file and an empty
      folder stay under the old name until the next scan. In the other 2 the folder had left
      right before the list of itself, and it stays, empty, for good.
      Found by a test with transfer workers and no watcher, red one time in about 750 runs on
      Linux (`a_folder_that_was_the_local_root_takes_other_capitals_in_the_cloud_after_a_move_to_its_parent`).
      It waits for the end of the scan now.
      Two ideas, not tried. A walk that finds its folder gone here, with rows under it and no
      other folder at its place, asks for the removal of the folder, as the walk of the folder
      above does (`PendingIntentKind::Delete` for a folder in
      `core/daemon/src/reconcile_walk.rs`), before the removals of the files take the rows
      away. Or the walk of the folder above takes the row in `sync_folders` as evidence that
      this device had the folder, when the cloud folder has the same id and is empty. The
      removal of a folder decides about files in the cloud, so the repair needs the forced
      orders of a removal and the random search. Done when the forced table has no folder left
      behind, and when a folder that came back or that has a file of another device stays.
      2026-12-30.

### A change comes late, waits, or goes file by file

- [ ] P-394 (fault) Send a new `HEAD` of git before the list of branches that lost its old
      one. After `git gc` a branch can be only a line in `packed-refs`. The user goes to
      another branch and deletes that one. The new list goes up first, and `HEAD` in the
      cloud names a branch that is gone until the new `HEAD` is there. In a cloud folder on a
      disk that took 0.01 to 0.03 seconds in 15 of 15 cases (watched each 10 ms). S373 holds
      it as a known gap, and reads the order from the times of the two files. The gap
      takes longer when the daemon ends in between, when the network goes, or with Google
      Drive, where it is one small upload (not measured). git says then that the copy has no
      commit. No object and no commit is lost.
      One fixed order is not enough, because the right one depends on where the branch of the
      new `HEAD` is:
      1. It has a file of its own, or the list in the cloud has it already: `HEAD` goes first.
      2. It is only in the new list (a new branch, a commit, and `git pack-refs` before
         Vapor sent it): the list goes first.
      3. A new branch needs the place of the old one (`git branch -m a a/x`): the list, then
         the removal of `a`, then `a/x`, then `HEAD`. Any other order is a ring.
      4. The first `HEAD` of all, also of a new submodule, goes last.
      5. A branch of an old copy comes back as a file of its own. The old copy in the cloud has
         `HEAD` on `work/6`, and `work/6` only in its list. The user deleted it here. The worker
         for the old copy writes `work/6` again and sends the list of this device without it. The
         new file rests for 2 seconds, and the list does not: that branch goes first, then the
         list, then `HEAD`. S350 with the seed 598451913 showed it on 30ce9a8ac, one time for
         such a repository, for about 2 seconds. A look came 0.6 seconds after the decision. A
         list that waits for each branch is a ring with case 3.

      Two forms of a repair were built (#478; the second one is commit bb025cf95), each with
      `a_head_comes_first` for the list too:
      1. The list waited for each new `HEAD`, and only the removal of case 3 waited for
         nothing. With one thing at a time, the removal of a tag asked first and put that
         removal off again and again. The repository never synced again.
      2. The list waited only while no removal of a ref was queued, and only for a `HEAD` that
         synced before. That had a ring too: the first `HEAD` of a new submodule waits for
         the list and puts off each other `HEAD` of the `.git` with it, and the list waits
         for one of those. The removal of a branch file that never synced switched the rule
         off for 30 seconds. A `HEAD` that an open rebase in a submodule or in a linked
         worktree holds back held the list of the project for days. A second device that
         was off during `git switch -c`, a commit, and `git gc` got the new `HEAD` before
         the list that has its branch.

      What the next form needs: it reads both lists or knows the branches of the one in the
      cloud, so that case 1 and case 2 are told apart by what is there. Its tests are a
      model of all parts with one thing at a time, `git branch -m a a/x` with a tag that
      goes, a new submodule next to a `HEAD` that synced, and an open rebase. Done when a
      scenario packs the branches, goes to another one, and deletes the old one, and the
      copy is a whole repository at each moment. 2026-12-30.
- [ ] P-112 (fault) Keep a clash of two folders of one name when a tick is
      not saved. The daemon holds the clash in memory. When it ends, a
      walk of the other folder goes into the queue in the same tick. If
      the save of that tick fails (a full disk), the walk is gone and the
      clash too, and the other folder comes down only with the next scan.
      From reading the code. Done when the folder comes down after such a
      tick with no scan of everything. 2026-12-24.
- [ ] P-124 (fault) Give each folder its scan while others change all the
      time. Two folders that get a burst of changes in one exact rhythm
      (every 1.8 to 2.2 seconds, with scans of about a second) can keep a
      third one from its scan for as long as the rhythm lasts. This comes
      from reading the code and from a model of the times. Nobody saw it.
      No file is lost or mixed, and a restart or Sync Now ends the wait.
      When a scan ends, each other scan that is due soon becomes due at
      once, the oldest first. Done when a test with three folders in that
      rhythm gives each one its scan. 2026-12-24.
- [ ] P-128 (gap) With a used-up quota, take the oldest days of Vapor's
      trash in the cloud folder and try the upload again, as on a full
      volume. A quota of the user does not show in the free space of a
      volume, so the write is the first to find it. The upload waits then,
      and a file that the user deletes to make room still counts while it
      is in that trash. The status names the trash, and `vapor trash
      empty` gives the room (`docs/architecture/data-flow.md`). Done when
      a test with a quota error on the first write frees the oldest day
      and the upload ends. 2026-12-24.
- [ ] P-134 (fault) Report a new spelling of a name on a network share at
      once. The feed drops the change of a name when macOS still remembers
      the old capitals or the old Unicode form (`release_settled` in
      `core/providers/src/filesystem/feed.rs`). Then the new spelling
      comes down with the daily scan. Seen in the code, not measured. Done
      when the feed takes the spelling from a listing on a share, and a
      scenario renames `a.txt` to `A.txt` on the server and finds it here
      after two rounds of looks. 2026-12-24.
- [ ] P-135 (fault) Spend no try of a deletion when the hash of the cloud
      file has to wait. A hash on SMB can answer that another device
      changes the file at this moment. An upload waits for that with no
      try spent. A deletion takes the class of the error and counts a try,
      so it comes later and later. Done when the deletion waits as an
      upload does, with the reason in the status, and a test finds the
      count of tries unchanged. 2026-12-24.
- [ ] P-136 (fault) Let one name with a lasting error silence no folder on
      a network share. A round of looks passes by a name that is refused,
      or that is listed and not there. Another error of one name, such as
      an input or output error of a damaged file, ends the listing of its
      folder in each round. What another device does in that folder comes
      with the daily scan then. Done when such a name stays as the engine
      knows it, the rest of the folder is told, and a test has one name
      with such an error in a folder where another file changes.
      2026-12-24.
- [ ] P-140 (fault) Keep the new number of a folder when a long upload
      from the old folder ends late. The upload began before another
      folder took the place, and it ends after the index got that folder
      with the same cloud id. It writes the old number back. The rows of
      the folder then count for nothing until the next scan or upload. No
      file is lost. Done when a test with such an upload keeps the new
      number. 2026-12-24.
- [ ] P-142 (fault) Queue the upload of a file that stays because its row
      belongs to an entry at another place. Today the file goes up with
      the next scan of its folder, up to a day later when no event names
      it. Done when the file goes up with no scan and no event of its own.
      2026-12-24.
- [ ] P-148 (fault) Try a refused deletion again after the clock went
      back. A removal leaves alone what failed since it was queued. A
      failure from before the clock went back has a later time, so the
      file gets no new try until the clock passes it. Done when a test
      with a clock that goes back tries again at the next scan.
      2026-12-24.
- [ ] P-159 (fault) Send a file up at once when its rule goes and its
      cloud folder is gone. A rule hides a file, another device removes
      the cloud folder of the file, and the user takes the rule out. The
      index still knows the cloud folder by its id, so the upload waits
      for news of it, five minutes at the most, and the status shows the
      reason. The scan that found the file read the cloud folder above
      with no error, so it knows that the folder is gone. Done when that
      scan ends the wait, with Google Drive and with a cloud folder on a
      disk, and
      `a_file_that_left_the_cloud_while_an_ignore_rule_hid_it_goes_up_when_the_rule_goes`
      needs no more than 100 seconds of its clock. 2026-12-24.
- [ ] P-164 (fault) Compare the folder at the old name at once when both
      sides gave an entry the same new name. The rows of that folder go
      with those of the entry, and only the next scan compares it. Until
      then a removal in it does not reach the cloud, and an edit can make
      a conflict copy. A way: `take_the_common_name` in
      `core/daemon/src/remote_move.rs` queues a scan of the old name when
      an entry is there. The end of a refused pair has the same gap:
      `abandon_respelling` in `core/daemon/src/executor.rs` removes the
      rows of a new folder at the old name too, and they have to stay. A
      single file whose move got no answer also comes down one time only
      to be compared, and the upload that `queue_a_comparison` asks for is
      enough. Done when a test of each of the two orders compares the
      folder with no scan of everything, and one of the single file
      downloads nothing. 2026-12-24.
- [ ] P-166 (fault) Give a folder its id as soon as this device knows it.
      A folder whose rows came before its id is worked file by file when
      another device renames it before the next scan, with Google Drive
      and with a cloud folder on a disk. No content is lost. Done when a
      table names each way in which rows come with no id, and each one of
      them writes the id or says why it cannot. 2026-12-24.
- [ ] P-167 (fault) Pair a renamed folder on exFAT and on a share also
      when one of its files changed in the cloud. Nothing tells the
      folders apart there, so each of the first 16 files has to be as the
      last sync left it, and one edit of another device sends the rename
      file by file. Both versions stay. Done when a share of unchanged
      files is enough, as it is for the pairing on this device, and the
      table of both sides loses no more than today. 2026-12-24.
- [ ] P-175 (fault) Decide what a cloud folder does on a network volume
      that refuses the flush of a folder. Suspected from the code, seen on
      no server: SMB and NFS of a Mac take the call. The question to the
      server needs that flush (`forget_what_is_in` in
      `core/platform/src/fs_ops/open_folder.rs`), and each error of it but
      "permission denied" ends the question. On such a volume a round of
      looks says nothing, each 35 seconds as on every share. A removal in
      the cloud does not come to this device, and an upload over a file
      that is there fails at its last look, after its bytes were sent.
      Both try again after 2 seconds, then later each time, up to 15
      minutes, and end after 10,000 tries. So a changed file is sent again
      each 15 minutes, for about 100 days. The repair: the last look
      before an upload (`rename_over_the_verified_file` in
      `core/providers/src/filesystem/mod.rs`) waits with a reason before
      it sends a byte, or takes a plain look, as `is_free_now` in
      `core/platform/src/fs_ops.rs` does for the local side. Done when no
      upload there sends its bytes again and again, a removal still needs
      the proof, and a test has a volume that refuses the call.
      2026-12-24.
- [ ] P-179 (fault) Do not take an edit of another device for an echo when
      the index has no time of the cloud file. A row can hold no time of
      its cloud object. A change of the object that comes in the feed is
      then an echo when its size and its tag are the ones of the row, so
      an edit that keeps both waits for the next scan. No content is lost.
      Suspected from the code, no test yet. Done when a row with no time
      is no proof of an echo, and a test makes such an edit and sees it
      come down without a scan. 2026-12-24.
- [ ] P-187 (fault) Tell another file of the same size and time from the
      echo of a rename that Vapor made, on a disk that gives files no
      number (exFAT, FAT32, a network share). For 30 seconds after Vapor
      renames a file on this device, an event at that path counts as its
      own when the file has the size and the time of the renamed one. A
      tool that moves another such file there in that time gives no event,
      and the next scan compares only the size and the time too. A file
      that a program writes there is found, and so is any other file on a
      disk with numbers. From reading the code (`own_rename_echo` in
      `core/daemon/src/runtime.rs`). Done when the event of such a file
      queues its comparison. 2026-12-24.
- [ ] P-191 (fault) Keep the scan that is owed when the state database
      fails in the check of the local root. The check can drop the index
      in one write, and an error in the write after it loses the word that
      a scan must follow. The index is then built again at the next start
      or by the daily scan. From reading the code
      (`settle_the_local_place`). Done when a scan follows also after such
      an error. 2026-12-24.
- [ ] P-193 (fault) Compare the files of a folder that another device made
      again while Vapor moved it back (`RespellRunning` in
      `core/daemon/src/executor.rs`, `made_again`). Only on a cloud
      without ids. The move that puts a folder back lands, and before
      Vapor takes its answer, another device removes the folder and makes
      it again. A file there with the same name, size, and time to the
      millisecond, but other content, then counts as unchanged. Count the
      folder as the same one only when the report that it left
      (`FolderWaits::told`) is older than the start of the move. A review
      found it, and nobody reproduced it. Done when a test with that order
      ends with the new content on both sides. 2026-12-24.
- [ ] P-194 (fault) Move a folder in one step when another device moved
      the folder above it away and back in the wait
      (`other_folders_are_there_now` in
      `core/daemon/src/folder_waits.rs`). Only on a cloud whose files have
      no ids. The report of the return does not end the word that the
      folder left, so its rows lose the times of the cloud files, and the
      files go one by one. No file is lost. A review found it, and nobody
      reproduced it. Done when a test with that order makes one move.
      2026-12-24.
- [ ] P-196 (fault) Bring a new version down when its cloud folder gets
      another name in that moment. Another device saves a file and renames
      its folder while the download is on its way here. The download finds
      nothing under the old name and ends as done, because it waits for a
      removal that the feed never reports. The folder gets its new name
      here with the old version of the file, until the next whole scan (at
      a start, or within 24 hours). The cloud holds the new version all
      the time. Seen in the trace of one random run; no fixed test shows
      it yet. Done when a test forces that order, the new version is here
      with no scan, and an edit of the old version before that keeps both.
      2026-12-24.
- [ ] P-197 (fault) Bring the other file of a name down when the synced
      one leaves. Google Drive can hold two files with one name. Vapor
      syncs one of them and asks about the other. When the user removes
      the synced one on this device, or moves it away, the other one is
      the only file of that name, and no event says so. It comes down with
      the next whole scan (at a start, or within 24 hours). Nothing is
      lost. A scan of the folder when the question ends may be enough;
      that is not tried. Done when a test with two files of one name has
      the second one here with no whole scan, after a removal and after a
      move. 2026-12-24.
- [ ] P-199 (fault) Compare the exact time of a cloud file with the one in
      the sync index. The index holds milliseconds
      (`remote_modified_at_ms` in `core/daemon/src/state_db.rs`). Two
      devices that save one file on an NFS share at once can reach the
      server in one round trip, and the later upload replaces the other
      version, which is the stated limit of a share. The device that lost
      should then get the version of the other one. When both versions
      have one size and the server wrote them in the same millisecond, it
      takes the new one for its own write, and the two devices differ with
      no word until the next edit. The tag of the last write tells the two
      apart, but on NFS it is a file of its own and can stand next to the
      other version. Measured in a guest, 200 names on NFS saved on two
      devices at once: one version was replaced in 12, and in 5 of those
      12 the file had the tag of the other version. None of the 12 had the
      same millisecond; S275 had it one time in CI. The repair needs one
      more column for the part of the time past the millisecond, so the
      version of the state database goes up. A patch with tests is
      written. Done when a scan and the changes feed find a version with
      the same size, the same millisecond, and the same tag. 2026-12-24.
- [ ] P-204 (fault) Make the move of a single file again when its folder
      left and came back before Vapor read the feed
      (`continue_plan_delete` and the wait for news of a folder in
      `core/daemon/src/executor.rs`). The feed shows the folder at its
      place, so no news of it comes. The deletion at the old path waits
      300 seconds from an earlier start and goes first. The object goes to
      the trash, and the file goes up as a new one. The version history
      stays with the old object. No content is lost. A review found it by
      reading, and nobody ran it. Done when a test with that order makes
      one move and no upload. 2026-12-24.
- [ ] P-219 (fault) Take the old copy of a hidden file along when its
      folder leaves the place where a rule hides it. `pics/.vaporignore`
      has the rule `*.raw`, and `pics/in/x.raw` is on both sides. The user
      saves that file here, so the save does not go up. Then the user
      moves the folder `pics/in` to `in`, where no rule hides the file.
      With no save, the folder is one move in the cloud, with the hidden
      file in it. With the save, it goes file by file: the cloud has the
      new text at `in/x.raw`, and the old text stays at `pics/in/x.raw`
      for good. No content is lost, and a device with the rule does not
      show the old copy. Seen in a daemon test with a cloud in memory,
      before #268 and after it. A save made before the folder came
      under the rule is right since #268
      (`a_save_follows_its_folder_out_of_a_rule` in
      `core/daemon/src/runtime_rule_order_tests.rs`). Done when the same
      test holds the save under the rule too: one move in the cloud, and
      the new text in the place of the old one. 2026-12-24.
- [ ] P-251 (fault) Carry a swap of two folders that comes right after Vapor
      renamed the folder above them. The other device gives a folder other
      capitals, and this device follows. Some seconds later the person
      gives two folders inside it each other's name, here. The cloud and the
      other device keep the old names until a scan. No text is lost. Seen in
      a round of a person on a disk (seed 39, round 72): the swap came 4 s
      after the watcher had reported the rename of Vapor. In ten more runs
      it came 8.5 s after it and went up (these are red for another fault, a
      conflict copy after a swap of two folders). The cause is read, not
      proved: for one debounce window (8 s) after that report, an event in
      the renamed folder counts as a part of the rename when a folder with
      synced files is at its path (`own_rename_echo` in `runtime.rs`). Both
      swapped folders are such ones. Done when a forced swap in that time
      goes up, and the report of a rename by Vapor still sends nothing.
      2026-12-25.
- [ ] P-271 (fault) Give a folder that holds only folders its id in the sync
      index at the first sync. Google Drive only. An upload names the
      folders on its way with their ids, so the index has them at once. But
      when another upload walked into the same folder a moment ago, it names
      only the folder right above its file (`only_the_folder` in
      `ensure_folders`, `core/providers/src/gdrive/mod.rs`). When that one
      ends first, the folder above, which holds only folders, has a row
      under it and no id. The upload that names it comes later, and the
      engine takes no id for a folder that has other rows by then
      (`record_folder_ids` in `core/daemon/src/executor.rs`). So the id
      comes with the next scan, a day later at most. Seen in 20 of 60
      first syncs of the test tree, always at `lib`, which holds `lib/a`
      and `lib/b` and no file. What a user sees: when somebody renames such
      a folder in Google Drive before that scan, this device follows file by
      file, and not with one rename. No file is lost. The count is measured,
      and the cause is from reading the code. The smallest repair: an upload
      that finds its folder in the cache names the folders above it too, from
      the same cache. Done when each order of the first sync leaves an id at
      each folder, and a rename of `lib` in the cloud is one rename here.
      2026-12-25.
- [ ] P-300 (improvement) Name a save that waits for a locked file, and send it when the
      lock goes. Google Drive only. A person can lock a file on the web page of Google
      Drive ("Lock"). Google Drive then refuses new content and a new name, and it
      still takes a move and the trash (measured on the real one, 2026-12-26: 403 with
      the reason `contentRestrictionViolation`).
      What happens now: the user saves the file here. The upload fails for good
      ("Intent failed terminally ... Drive denied the operation (403):
      contentRestrictionViolation"), and only the next whole scan tries it again. The
      save stays on this device, and the cloud keeps the older text. No text is lost,
      and after the unlock a scan sends the save. But no question says it, and until
      then the other devices have the old text. Not checked: what the app and
      `vapor status` show for the failed upload.
      Seen in 48 of 48 forced runs on the model of Google Drive (d364a17ad: the user
      saves with the daemon running, or while none runs). When the user gives a
      locked file another name here, its text is on both sides at the end in 48 of 48.
      Not checked: which name the cloud has then.
      Done when the status names the file with the reason "somebody locked it in Google
      Drive", the save waits and costs no attempt, and it goes up soon after the unlock
      with no whole scan. A test locks a file, saves it, unlocks it, and sees the save
      in the cloud. 2026-12-26.
- [ ] P-309 (system) Find why an upload to a network share fails six times
      in a row. Two devices share one SMB folder, and one of them saves ten
      files at one time. Eight reached the share at once. Two did not: Vapor
      wrote its temporary file and removed it again in the tries 0 to 5,
      each time later, and the first of the two went through at the seventh
      try, 118 seconds after the first. Nothing was lost. The two are the
      only ones of the ten that the other device had taken already in its
      first scan. Seen in S298 on a Mac runner on 2026-12-26, one red run of
      14, and one more run that was slow. The log has no line that says why
      a try failed. First write that reason into the log of the daemon, for
      each provider. Done when a run names the reason, and the edits of S298
      arrive with no wait of minutes. 2026-12-26.
- [ ] P-353 (fault) Give each profile its turn at the places when there is
      one of each. With somebody at the device all profiles together have
      one place to plan, one read token, and one upload slot. A profile
      frees a place in its own tick and takes it back there, before the next
      profile looks. Forced by a test: 40 of 40 large files of a busy
      profile go before the 2 files of another one. With two places or more
      it hardly shows, and one profile is not concerned. The way
      (coordinator, 2026-12-29): the turn belongs to a profile, and has a
      length. One profile has the turn, and works as today. Another one
      starts nothing new while the one with the turn has work due; what it
      has under way goes on. The turn passes after 1 second, or at once when
      the one that has it starts nothing in its tick and waits for no place,
      and then the loop ticks again at once. The rule holds only while there
      is one place. It is work for after `1.0.0-alpha.3`. A first way kept a
      free place for each asker and each kind of place. It needed one more
      condition for each case below, so it was dropped. Done when the forced
      test is green, and a test with the wait of the real loop holds each of
      these: a hash asks again in the tick in which a slice of a scan ends;
      a scan that waits for one place keeps no other one empty; no place
      stays free for a profile that cannot use it (as much in flight as it
      can hold, or a slowdown of its cloud); a place that passes to a
      profile that had its tick already is taken at once; many short hashes
      run between two slices of scans; a profile whose slowdown ended gets
      its turn next to one with a long backlog; the scans of two profiles
      both go on; and each profile looks at the free places with its own
      caps. 2026-12-29.
- [ ] P-361 (fault) Let the move of a folder wait when the folder above it
      left in the cloud. Another device renames `docs` to `papers`, and the
      news of it is late. In that moment the user renames `docs/deep` to
      `docs/inner`. The move of the inner folder finds no source in the cloud,
      four times, and then its files go one by one. After that, each other file
      of `docs` goes to the trash of this device and comes down again. Nothing
      is lost, and both names are there at the end, but large files travel two
      times. Seen in a test with three files, when the watcher reports the inner
      folder only. With a report about `docs`, the upload of a file in it finds
      first that the folder left, and everything waits for the news. The test ran
      on a branch with a change to the reports of the watcher, and not on a build
      of `main`. None of that change runs in this case. An idea for the repair: the move asks for the folder above when its
      source is not there, and waits for the news, as an upload does
      (`FolderWaits::found_gone`). Done when the three files stay in their place
      in that test, with no download. 2026-12-29.
- [ ] P-357 (system) Keep a tick from waiting for the file event service of
      macOS. When a watch of a folder starts or ends while the daemon runs (a
      profile that comes or goes, a folder that is back), the tick thread
      waits for an answer of `fseventsd` with no limit. While that service
      gives none, the sync of every profile stands still. From reading the
      code. The same wait at the end of the daemon was measured with the
      service stopped by hand. The watch of a cloud folder on a disk ends on
      the thread of a profile that leaves, and a stop of the daemon waits for
      that thread for 4 seconds at most. The end of a watch can go to a thread of its
      own with a few lines. The start cannot: the tick needs to know if the
      watch is there before it scans. Done when a daemon whose service gives
      no answer syncs its other profiles, with a test in a guest. 2026-12-29.
- [ ] P-366 (system) Keep a tick from waiting for the disk when SQLite moves
      the log of the state database into the database. The commit that finds
      1,000 pages in the log (about 4 MB) does it, on the thread that writes,
      and for this database that is the tick thread. It waits two times until
      the disk has a file, and the next commit waits one time for the start of
      the new log. On a busy disk the sync of every profile stands still for
      that time. The first two waits were seen at the close of the database,
      with a disk that was made slow on purpose. Nobody measured
      such a wait of a tick on a normal Mac yet. Done when a worker moves the
      log, the log keeps its bound, and a daemon with a slow disk
      (`tools/e2e/src/slow_disk.rs`) goes on with its ticks. 2026-12-30.

- [ ] P-419 (fault) Let no old name come back without its files. The order, forced on `main`:
      1. Another program left an old copy of a repository in the cloud, and the first sync begins.
      2. A tree or a file of a commit in that copy is on this device too, so it gets a row in the
         sync index. The commit is not here yet.
      3. The user throws the object away, with `git gc --prune=now` or `git prune`. Its row stays,
         and its removal goes to the cloud after all names.
      4. The commit comes down. It has no row. Then the old branch or the old reflog comes back.
      Vapor asks only whether the commit is here (`Objects::has` in `git_objects.rs`, called in
      `repository_work.rs` and by the landing of a ref), and for a reflog it asks nothing. So the
      name lands, and the removal takes the object out of the cloud. Then nobody has it.
      What a user sees: `git gc`, `git repack`, and `git fsck` say "bad tree object" in that
      project until the old name goes. The files, the branches, and the commits of this device are
      whole. What is lost is a part of an old branch that this device had thrown away. The usual
      `git gc` removes only an object that is older than two weeks and that no ref and no reflog
      names, so it can do this practically never. Random work of git with `--prune=now` found it
      (S350, seed 198739936).
      A way to do it: before a name of the cloud lands, look for removals of objects of that
      repository that still wait. When git here has such an object in no pack either, drop its row
      and bring it down again. The name waits for objects on their way already. No walk over the
      trees is needed, and with no such removal it costs one question to the queue. It has to run on
      a worker, because it reads the lists of the packs. The other way is to walk what the commit
      needs, which is slow for a large project.
      Done when a forced test with a branch and one with a reflog end with `git fsck` clean here and
      in the cloud, and a normal `git gc` next to a commit of another device brings nothing back
      that is in a pack. 2026-12-30.
- [ ] P-425 (fault) Let an update take nothing away in a one-way mirror. `1.0.0-alpha.3` took
      `vendor/` out of the built-in ignore rules, and an ignore rule hides no part of a
      `.git` any more. A mirror leaves what is hidden alone. After the update these files are
      not hidden, so they are extra for a mirror: `pull-only` moves the ones that only this
      device has to the trash, `push-only` removes the ones that only the cloud has, and a
      file that differs is overwritten. Vapor asks nothing first, because the user confirmed
      the mirror before. That is against the rule that an update makes no deletion of its own
      (`AGENTS.md` §1.1).
      From reading `core/daemon/src/reconcile_walk.rs`. For `push-only` a test expects it
      after a rule goes (`a_hidden_folder_that_leaves_this_device_stays_in_the_cloud`).
      Nobody ran it as an update. `docs/product/install.md` tells the user before the update.
      The same comes with each built-in rule that a later version takes out.
      A design question for the owner, after each change of the rules that shows more: the
      one-way profile asks for its confirmation one more time, or it keeps the old rules until
      the user changes them. The first one also covers a mirror that the user had paused in
      `1.0.0-alpha.2`, which starts to sync after the update.
      The owner accepted this as a limit of `1.0.0-alpha.3` on 2026-12-31.
      Done when an update of a mirror with a `vendor` on one side only removes nothing
      without a yes, in both modes. 2026-12-31.
- [ ] P-416 (fault) Lose no stash and no commit when two devices with Vapor changed one git
      repository. Each file of the `.git` goes for itself. The version of one device takes the
      name, and the other one becomes a conflict copy, which git does not understand.
      What a user sees, each measured with two devices on 2026-12-30:
      1. `1.0.0-alpha.2` used the ignore rules of a project for its `.git` too. With a rule such
         as `logs/` each device has a list of stashes of its own. The devices update one after
         the other, and both lists go up. `git stash list` on the second device then has only the
         stashes of the first one. A stash of the second device can have no name any more, and a
         later `git gc` removes it.
      2. With `build/` or `*`, a branch that differs gets a copy in `refs/heads/`. `git fetch`,
         `git pull`, `git gc`, and `git log --all` fail then on both devices. The same comes with
         no update, when both devices moved one branch before they synced.
      `docs/product/install.md` says what to do before the update. That text goes when this is
      repaired.
      The repair is built and not merged (#496, for the version after `1.0.0-alpha.3`). The new
      lines of a list of stashes go after the ones of the cloud, and each commit that only one
      version names gets a ref under `refs/remotes/<device>/`. The text of this task on that
      branch has what its last reads left open. It comes here with the change.
      Done when S376 and S377 of that branch are green on `main`, when 160 forced orders with a
      stash on each device lose none, and when no conflict copy lands in `refs/`. P-395 is the
      step after it: one state of the repository wins as a whole.
      Two gaps next to it are on `main` too, read in the code and not forced. A commit counts as
      not there when nobody could look it up: a pack that cannot be opened at that moment, or an
      `.idx` of version 1. Then a stash of a list that gives way, or a branch that is only
      packed, gets no ref, and nothing says so. The lookup has to say "unknown", and the landing
      has to try again. And a ref or a reflog here that cannot be read one time counts as one
      that nobody can read, and gets a conflict copy. 2026-12-30.
- [ ] P-395 (fault) Let one state of a git repository win as a whole when two devices of Vapor
      changed it. Today each file of the `.git` goes for itself. So a branch or the index can get a
      conflict copy, git refuses one in `refs/`, and `git status` in an editor is enough for one of
      the index. Known gaps: S338 (both have a commit on one branch), S339 (six commits on two
      devices that were off), and S340 (a branch on each device). Two more scenarios are written: a
      second device with an old copy of a repository, and `git status` all the time next to the
      commits of another device. The decision is in `core/daemon/src/repository_merge.rs` and
      tested; only an old copy that another program left starts it
      (`Work::decides_over_devices`). The wait for the user with its texts, the wait for a device
      in the middle of its upload, and the one question for a repository exist too, outside of
      `main`. What random orders found in that form, each time while somebody removes a project
      and a commit of another device comes: (1) a new repository in the place of the old one got
      the old index back, while its objects went; this is repaired; (2) a reflog that the other
      device removed went up again; (3) a branch stayed in the cloud alone, although its commit
      came down; the cause is not known. Three more orders are red on `main` too, each time
      (`Step::ACommitMeetsAnother` in `runtime/tests/repository_orders.rs`, with the flag that says
      who works): (4) `SlowOrFast, ACommitMeetsAnother(0, 2), RemoveTheProject(0, true),
      Ticks(4, 1_000)`, false: the objects of a project that another device removed stay here;
      (5) `ACommitMeetsAnother(3, 3), Gc(3, false), Restart(false)`, true, and (6)
      `ACommitMeetsAnother(1, 3), Restart(false), Gc(1, false)`, true: a branch of another device
      comes down before its commit, whose folder git throws away here. Done when these scenarios pass and some thousand random
      orders are green, a third of them with a repository that waits. 2026-12-30.
- [ ] P-398 (fault) Send the objects again that another device threw away and that this one still
      names. A device removes a project while this one has work in it, and stops in the middle,
      for example to sleep. This device sends its state again. Then the other one goes on and
      removes the old objects from the cloud, and nobody sends them again: their rows say that
      they were sent. The copy in the cloud is not whole then, and this device keeps everything.
      After P-395, which makes that order possible. 2026-12-30.
- [ ] P-403 (fault) Take no old file of a work tree from an old copy of a repository. The index
      and the files of an open merge or rebase (`MERGE_HEAD`, `rebase-merge/`) follow the
      `HEAD` next to them. Two cases are open:
      1. Only the cloud has such a file, from the middle of a merge long ago. It comes, as each
         file that this device lacks. What a user sees: `git status` says that a merge or a
         rebase is open, which they did not begin, and changes of other devices wait until it
         ends (`docs/product/what-syncs.md` says how).
      2. `HEAD` is as both sides had it last, and only such a file in the cloud is an old one,
         because a rule hid that name alone. It takes the place of the one here, also of
         `ORIG_HEAD` and `COMMIT_EDITMSG`. What a user sees: other files count as staged. No
         commit is lost.
      Nothing tells case 1 from the open rebase of a repository that is still on its way to a new
      device, or case 2 from the work of another program on a second device. There the file has
      to come. A rule for case 2 was tried and taken out for that. Done when a forced test has
      all four. 2026-12-30.
- [ ] P-404 (fault) Let the branch of another device wait for its object also after a kill next
      to `git gc`. The order, with two devices of Vapor:
      1. `git gc` removes the folder `objects/01` on this device, because its objects are in a
         pack now.
      2. The other device sends a commit whose object goes into `objects/01`, and its branch.
      3. The daemon here is killed before it saw either.
      4. The scan of the start finds that the folder is gone here and queues its removal. The new
         object is in no queue until that removal lists the folder. So nothing seems to be on its
         way, and the branch comes down first.
      What a user sees: git on this device says for about 40 seconds that the object of the new
      branch is missing. Then the object is there. Nothing is lost. Random orders found it one
      time in about 1,300 (`AnOldCopy(1), Ticks(2, 1_000), ACommitComes(1), Gc(1, false),
      Restart(false)`), and it is red 12 of 12 times when forced. Done when that order is green in
      `the_orders_that_showed_a_fault_are_right`. 2026-12-30.
- [ ] P-406 (fault) Take the new commit of another sync program for a new one. The order:
      1. This device sent a repository. `git gc` packed `main` here, so no side has a file for it.
      2. A second computer syncs the same folder with another program and commits. The cloud gets
         the objects, the index, the reflogs, and a new `refs/heads/main`.
      3. The index and the reflogs come here first and get their rows. Then the branch comes.
      4. No row and no sender vouch for the branch, and `packed-refs` has another commit. So the
         worker starts, and `side_in_doubt` lets this device win, because it wants a `HEAD` and
         an index in the cloud that never synced.
      What a user sees: `main` is one commit back, here and then on the second computer, and the
      new commit is at `cloud/main` (`docs/product/what-syncs.md` says how to bring it back).
      No commit is lost. With two devices of Vapor it does not happen, because the op-id says who
      sent the branch.
      A way to do it: the cloud wins too when its commit has the one here in its history and its
      index fits that commit, also when that index has synced already. The index here can be the
      same one by then. That lets the cloud win more often, so an old copy of the branch next to
      a synced index has to lose as before. Done when forced tests have both, and a branch that
      is not checked out. 2026-12-30.
- [ ] P-407 (fault) Wait for no commit that git removed on this device. The order:
      1. The user drops a stash, and `git gc` removes its commit here. An old copy of the
         repository in the cloud still names it.
      2. The worker for that copy finds a name with no commit here, and waits at least 2 minutes
         for the object to come down (`OBJECTS_COME_WITHIN_SECONDS`). It never comes: this
         device had it.
      3. The wait is in memory only. Each start of the daemon begins it again.
      What a user sees: the state of that repository goes up 2 to 3 minutes late, one time. It
      never goes up while the daemon stops more often than that. Nothing is lost, and no name is
      wrong. S350 with an old copy and the seed 7 is red for it ("to have the newest commit").
      The same sandbox was whole 133 seconds after a start with no further stop.
      A way to do it: the sync index has a row for the object, and the file is gone here. That is
      evidence that git here removed it, so the worker goes on at its first look. It covers an
      object with a file of its own and not one in a pack. To keep the start of the wait over a
      restart is no way: after a start the queue does not know yet what has still to come. Done
      when a forced test has an object with a row, which costs no wait, and one with no row,
      which waits as now, and when `docs/product/install.md` no longer says "2 to 3 minutes".
      2026-12-30.
- [ ] P-408 (fault) Let what git writes wait for its objects in two more cases. Both are read in
      the code and not forced.
      1. A branch that waited for more than 10 minutes, for example because the device was
         offline, skips the rule that nobody wrote it for 2 seconds (`Waits::hold`, `is_old`). A
         commit in that moment joins the old row. When no report of its object is here yet, the
         branch goes up some seconds before the object. A program that commits without a pause
         must still get its branch up after those minutes, so the rule cannot just hold here:
         it has to count into the last minute of that wait.
      2. `git commit` with an open editor counts as closed while the time of
         `COMMIT_EDITMSG` is ahead of the clock (`git_at_work.rs`, `is_open_in`), as on a share
         whose clock is ahead. A branch can come down in those seconds.
      What a user sees: in case 1 the copy in the cloud names a commit that is missing for some
      seconds, or until the Mac is awake again. In case 2 that `git commit` ends with an error,
      and the second try works. Nothing is lost. Done when a forced test has each case. 2026-12-30.
- [ ] P-409 (fault) Name the cause also in the rows that wait behind it. In a git repository a
      branch, the index, and `HEAD` wait for work before them. When that work fails again and
      again, only its own row counts as blocked and has the reason. The rows behind it say
      "waits for the other files of its git repository", as in the first second. Read in the
      code, not forced:
      1. A scan of the `.git`, or of a folder above it, that fails each time.
      2. An object that cannot land, for example because `sudo git` made its folder. The worker
         for an old copy then waits too, and calls it an object on its way.
      3. A folder of branches that is not writable, or a `packed-refs` that cannot land. A
         `HEAD` or the removal of a branch waits behind it.
      4. A branch that waits for the folder with its name in other capitals, while the removal of
         a file in that folder fails.
      What a user sees: `vapor blocked` and the app name the one file that fails, and not the
      files that wait for it. Nothing is lost, and all of it goes on when the cause goes. A clock
      is no way to end these waits: it would send a branch before its commit. A way to do it: a
      wait of the order for a row that is blocked, or for a scan that is, takes the reason
      `REPOSITORY_BLOCKED_PREFIX` with that path, as it does for an object. Done when a forced
      test of each case has the path in each row that waits. 2026-12-30.
- [ ] P-410 (fault) Let a file of the cloud take the place of an ordinary folder that has its
      name in other capitals. Another device replaces the folder `Notes/` with a file `notes`.
      On a disk that folds capitals the scan takes the two for names that it cannot hold
      together: `Notes/` stays with its files, and the file comes as
      `notes~conflict-…`. With the same capitals the file takes the place of the folder, when
      each file in it is as it synced. In a git repository the scan does so with other capitals
      too (`settle_spellings`), because a branch under another name is none for git.
      What a user sees: a folder that they removed on the other device is still here, next to a
      copy of the file. Nothing is lost. `1.0.0-alpha.2` does the same.
      In a repository the rule has a gap. The other device removes the folder last, so for some
      seconds Google Drive has `Foo/` and the new branch `foo` side by side. A scan in that
      moment takes them for two entries, and `foo` comes as `foo~conflict-…`: `HEAD` then names a
      branch that git does not find, until the branch gets another name. The scan has to wait for
      the end of such a removal, and to give up after some minutes, because the cloud can hold
      both for good. `runtime_second_spellings_tests.rs` has a Google Drive in memory that can
      force it.
      The landing over an empty folder records no echo, so the watcher makes a removal of the
      folder in the cloud. For an ordinary folder it has to record one.
      The rule is there, and only its limit to a repository has to go, in four places: the
      scan, the wait of the download for the folder, the landing over an empty folder, and the
      downloads that can be a rename. It is a new way to remove files of a user. So it needs the
      random search on a disk that folds capitals first, which runs on Linux only today. Done
      when the row "a folder of the user" in
      `a_cloud_file_takes_the_place_of_a_folder_in_other_capitals` expects the removal, and
      that search is green on a Mac. 2026-12-30.
- [ ] P-384 (fault) Send no half-written file from a queue that is slow. An upload
      can wait in the queue for a while, as in a first sync. The order:
      1. A file is quiet, and its upload goes into the queue.
      2. A program begins to write the file again, and pauses for a moment.
      3. The upload has its turn in that pause. Vapor reads the file, and nothing
         changes until the upload begins.
      What a user sees: the cloud holds a half-written file until the program ends and
      the next upload goes, some seconds later. Nothing is lost. Vapor looks for a
      change only after it read the content. A way to do it: at the start of that read,
      where the metadata is there already, an upload waits while a report of its path
      waits for its quiet window (`ChangesNotQueued`). Found by reading the code, not
      seen in a run. Done when a test forces the order, the file waits for its writer
      with no try spent, and a plain save is not slower. 2026-12-30.
- [ ] P-324 (gap) Say it when macOS refuses to watch a folder.
      While other programs write very many files, FSEvents can lose the events of
      single files. It gives no sign of it (`MustScanSubDirs`), so Vapor does not
      know that it has to look.
      What a user sees: a file that they saved in that time does not sync. The
      status shows nothing about it. It syncs when something touches the file
      again, at Sync Now, at the next start, or with the whole-scope scan, so
      24 hours later at most. No text is lost. The cloud folder on a disk has the
      same limit for the changes of another program in it.
      Measured on 2026-12-27 on a Mac whose `fseventsd` used 100 to 110 % CPU
      and 2.3 to 2.6 GB, with a small program that has no code of Vapor and no
      library: 6 folders, a new file in each every 250 ms, 8 streams.
      - Alone: 0 of 360 files lost. The longest wait was 1.5 s.
      - Next to the daemon tests, which make very many files: 161 of 720 lost,
        in bursts. All 8 streams missed the same files, and none got a flag.
        An event that came was up to 9 s late.
      - The watcher test of the daemon waited 90 s for the event of one write in
        vain, and the same watcher heard the next write after 0.7 s.
      Not the cause, measured too: the moment after the start of a stream. A
      stream since the last event id (`FSEventsGetCurrentEventId`) loses as much as
      one since "now", so a stream of our own is no repair.
      **A healthy Mac loses none.** The same program on a Mac runner of GitHub
      (macOS 26.7.3, 3 cores, `fseventsd` with 12 MB and 1 to 12 % CPU), 2026-12-27:
      0 of 360 files lost alone, and 0 of 1,440 next to the whole daemon tests.
      The longest wait was 0.24 s. On the first Mac the service held 2.6 GB then,
      and 3.5 GB three hours later. So the loss belongs to a service in a bad state.
      One run, and an older macOS: it is strong, and no proof for macOS 27.
      So the look at the local tree is not built. The stated limit in
      `docs/architecture/platform-abstractions.md` stays, because such a Mac exists.
      What is left to do is the start of the watcher. The library under it
      (`notify` 8.2.0) does not read the answer of `FSEventStreamStart`. When
      macOS refuses a stream, Vapor hears nothing and says that it watches.
      Found by reading. In 60 starts macOS refused none. The start has to fail
      with its reason then, as it does on Linux when the watches run out.
      Done when a start that macOS refuses fails with its reason, and a test
      forces it. The measurement can be repeated in a guest with macOS 27.
      2026-12-27.
- [ ] P-327 (fault) Let no removal wait for a download that waits for
      its folder. Another device moves a folder and removes files, and
      Vapor stops and starts in that moment. Files that are gone in the
      cloud then stay on this device for five minutes after the start,
      also files in other folders, and then go to the trash as they
      should. Nothing is lost. Two limits meet. A download that was
      queued under the old place of the folder finds the folder gone and
      waits for news of it (`FOLDER_NEWS_WAIT_REASON`). A removal waits
      while a download of the same size waits, because that can be the
      file under its new name (`RENAME_HALF_WAIT_REASON`). After a start
      the sizes of the queued downloads are not known, and a download of
      unknown size counts as any size, so one such download holds each
      removal until `RENAME_HALF_WAIT_MAX_SECONDS`. The scan after the
      start does not end the wait of the download, because it began one
      or two seconds before that wait (`FolderWaits::scan_ended`), and
      the feed has a new baseline and says nothing. Seen two times on
      2026-12-27 in the coding cell of the soak on Linux. Done when a
      test starts the daemon after a folder moved in the cloud with
      downloads and removals in the queue, and the removals run without
      the wait of five minutes, while a real rename on the other device
      stays a move. 2026-12-27.
- [ ] P-413 (fault) Let the removals of old git objects go on when one of them is back.
      `git gc` removes objects on this device, and their removals wait in the queue until no
      other work of the repository is on its way. Some of these objects can be here again
      with no report, as from an old copy in the cloud. When such a removal has its turn,
      Vapor drops it ("the file is on this device again") and looks at the file for an
      upload. That look counts as work of the repository, so all other removals wait 30
      seconds more. Nothing is lost, and nothing of the user waits: with 58 to 70 removals
      stuck, files in the project and outside of it were in the cloud after 1 to 2 seconds,
      and a commit after 3. Until the queue is empty, old objects stay in the cloud, and
      the status shows waiting work.
      Measured: 80 removals with 40 of the objects back needed 341 seconds, about six rows
      each 30 seconds. It can take longer: 2 of 40 random rounds of S350 next to an old copy
      (seeds 321547475 and 52666177) still had 582 and 161 rows after 300 seconds, at about
      one object each 30 seconds. By calculation, 582 such rows would need almost 5 hours.
      An idea: the index knows the object, and the file is the one that synced, so a dropped
      removal needs no look for an upload, or that look does not hold the other removals.
      Done when a test queues removals, puts the objects back with no report, and the queue
      is empty after one look. 2026-12-30.
- [ ] P-418 (fault) Take the rest of a move away right after the file came to its new place.
      The other device renames the folder `lib`, and at that moment a program here makes a
      new folder in it. Vapor renames `lib` here, and the new folder goes along. In the
      cloud that folder is in the new `lib`, so Vapor works file by file: it fetches each
      file to the place that it has in the cloud, and the old one stays at the renamed
      folder. One file then stands at two places on this device.
      What a user sees: an extra file for about six minutes. Then it goes to the trash of
      this device. No text is lost: a file goes only while it is as it synced.
      Since a report of the watcher about a file that is as it synced queues no work, the
      extra file waits for a later look. Before, that report led to a look within seconds.
      The skipped report is what makes a large first sync fast, so it stays.
      Seen in the random program 3169001291530000906, where the user removes `lib` in these
      minutes. The test then says `LOST`: 24 and 29 of 1 000 orders, and 0 of 2 000 when the
      user removes nothing. `1.0.0-alpha.2` gives 4 of 2 000.
      Done when a test forces the order, and the old place is empty as soon as the file is
      at the new one, with no report of the watcher. 2026-12-30.

### A question, the status, or an ignore rule is not right

- [ ] P-323 (fault) Accept a request for a profile that is composed again. A profile
      whose folders, provider, or mode changed ends and is composed again. For a
      moment the daemon has no such profile. No text is lost, and it is not new.
      What a user sees: `vapor config set syncMode two-way` and then
      `vapor resume --profile work` in a script. The second command can answer that
      there is no profile `work`, with exit 1, and the profile stays paused. The
      same holds for `vapor pause --profile`, `vapor reconcile --profile`, and the
      news of a sign-in of one profile. A `vapor reconcile` that is accepted right
      after such a change can get lost: it goes with the old runtime
      (`finish_late_slot` hands on only the pause).
      Why: `DaemonIpcService::control_request` looks for the name in the status
      that the daemon published, and a profile that waits (`awaiting_retirement`)
      is not in it. The gap was about 6 ms in the run that showed it. It is as long
      as the end of the old runtime, which waits for a call to the provider that
      still runs.
      A second way to a wrong pause, from a review: all profiles are paused, and
      `vapor.json` gets a new profile. `vapor resume --profile home` comes before
      the daemon read that. The new profile then runs, although the user resumed
      `home` alone. `forward_external_control` keeps only the profiles of that
      moment paused. A way to do it: take the requests, read the settings, and only
      then hand the requests on.
      Done when a daemon test holds the old runtime at its end, and a pause, a
      resume, and a reconcile of that profile are accepted and count for the new
      one; a name that no profile has is still refused; `vapor status` does not say
      that a profile runs when it waits; a new profile stays paused in the second
      case; and S320 needs one try for its resume. 2026-12-27.
- [ ] P-387 (fault) Take the old conflict copies out of a `.git` with no commit lost.
      `1.0.0-alpha.2` made one for each file of a `.git` that differed on two devices, and each
      has a question. git takes no `~` in the name of a ref. So with one such copy under
      `refs/` (`refs/heads/main~conflict-mac-…`, a tag, the stash, a ref of a remote),
      `git gc`, `git fetch`, and `git log --all` end with an error. The copies of the index,
      `HEAD`, `packed-refs`, a reflog, `ORIG_HEAD`, and `COMMIT_EDITMSG` make no command fail,
      and with the copy of an object `git gc` prints "bad sha1 file" (git 2.54, one try each).
      What a user sees: a question for each copy, five after one commit on both sides, and a
      `git gc` that fails.
      **What the first try showed** (branch `vap/copies-of-branches`, not merged): the copy
      under `refs/` stops `git gc`, and so it keeps the commits that only the other copies
      name. When it goes, `git gc` throws them away after some weeks. A review found three
      ways, by reading:
      1. The look for these commits ends with an error, for example over a `.DS_Store` in
         `.git/worktrees/`, and the copy under `refs/` has gone before it.
      2. git works in a linked worktree, so the commit of its copied `HEAD` waits, and the
         copies of the project do not.
      3. Only a copied reflog or a copied `ORIG_HEAD` names the commit, as after
         `git commit --amend`, or only the copy of an index has the staged content.
      **The order that a repair needs**, one repository at a time, on a worker:
      1. Take a file for a copy of Vapor only when its name has the form that Vapor writes, its
         place is in the state of a repository, and it is exactly the version in its row of
         the sync index.
      2. Give each commit that a copy names a ref under the name of its device
         (`refs/remotes/mac/topic`), when no ref of this device leads to it. A commit that is
         not on this device gets none.
      3. Go on only when nothing of that repository waits or failed. Then each copy under
         `refs/` gets the name `refs/remotes/<device>/<name>`. A name that is taken in the
         `packed-refs` of the cloud is not free, also when it looks free here.
      4. The old name leaves the cloud and each other device only when the new one is there.
      5. The other copies go to the trash, and their questions close.
      **Open:** whether each line of a copied reflog and `ORIG_HEAD` get a ref, or only the
      last one. git keeps such a commit for 30 days.
      Done when a repository with a copy of each kind has no question left, `git gc
      --prune=now` keeps each commit, and a test forces the three ways above, a git that works,
      a stop after each step, and two devices of which only one has the update. 2026-12-30.
- [ ] P-319 (fault) End a question about a file against a folder when the file has come
      down. Seen on the model of Google Drive. A file in the cloud takes the name of the
      folder `lib/b`, and the folder goes there. The order:
      1. The files of `lib/b` leave this device, so the folder is empty for a moment.
      2. The download of the file `lib/b` has made its last look and is on its way.
      3. In the same second a walk of that name sees an empty folder here and a file in the
         cloud, and asks which of the two stays.
      4. The download ends, and nothing looks at the name again.
      What a user sees: a question that has no reason any more. The two sides are the same,
      nothing is lost, and an answer changes nothing. It goes with the next whole scan, up
      to a day later. 4 of 660 runs of that order had it, each with another order of the
      answers of the cloud.
      A way to do it: when a download ends at a name with an open question, ask for one look
      at the name (`names_to_compare`). With that, 0 of 840 runs had it. Two points are open.
      The look leaves out a question that is as new as its own listing, to the millisecond.
      And a download that finds the same bytes, or a file that is moved into place, ends
      with no such look.
      Done when a test forces the order, and the question goes with no scan. 2026-12-26.
- [ ] P-111 (fault) Ask no question about the file `Photos/Straße` and the
      cloud folder `photos/Strasse`. Vapor asks nothing when such a pair
      lies in one folder, because the two are two names. It judges the
      first name on the way that the disk spells in another way, which is
      `Photos` here, so the question can open. From reading the code. Done
      when no question opens for the pair, and one still opens for
      `Photos/Archive` and `photos/archive`. 2026-12-24.
- [ ] P-115 (gap) Say in the status that a cloud folder stays in the cloud
      because of its name. Two cloud folders can have names that are one
      name on this device, such as `Photos` and `photos` on a Mac. The
      files of one come down, and the other one stays in the cloud
      (`docs/architecture/data-flow.md`). Only `vapor timeline` names it,
      and a restart empties the timeline. Done when `vapor status`, its
      `--json`, and the page Help of the Mac app name each such
      folder and the one that has its name, also after a restart, until
      one of them gets another name. 2026-12-24.
- [ ] P-145 (fault) Ask one time about a folder that the user keeps, also
      when two removals run. When the removal of `Top/a` ends while the
      one of `Top` is in work, what Vapor knows of `Top/a/f0` goes, and a
      `keep` answer can get one more question. A review read this in the
      code, and nobody ran it. Done when a test with the two at once asks
      one time. 2026-12-24.
- [ ] P-150 (fault) Read the ignore file of a folder for its content after
      the folder became a conflict copy. A built-in rule hides `*.log`,
      and the folder `docs` has an ignore file with `!keep.log`. When a
      file takes the name `docs`, the folder is `docs~conflict-…`, and
      `keep.log` in it stops syncing: its `!` rule names a path below the
      copy, and the path with the name of the original is asked too. The
      file stays on this device, and `vapor ignored` names it. Done when a
      `!` rule of a folder counts in it also under the name of a copy.
      2026-12-24.
- [ ] P-151 (fault) Keep the second look at the path of a missing root
      over a restart and a change of the mode. The 10 seconds are in
      memory only, so after either one the question "which folder to sync"
      opens at once for a disk that is on its way back. Done when the
      profile looks a second time there too. 2026-12-24.
- [ ] P-153 (fault) Let the provider for a cloud folder on a disk write
      the full name of the original next to a copy whose name it had to
      cut, so that a rule for the original hides the copy too. An upload
      that replaces a version in the same moment keeps that version as a
      copy, and a name over 255 bytes loses the end of its stem
      (`copy_name_that_fits` in `core/providers/src/filesystem/mod.rs`).
      The content was in the cloud folder already. But a rule that comes
      later for the original does not hide the copy, so an edit of the
      copy on this device goes up. Done when a copy with a cut name
      carries the name of its original, a rule for the original hides it
      on each device, and `vapor ignored` names it. 2026-12-24.
- [ ] P-154 (fault) Ask at once when the cloud has a file at the place of
      a folder and is still owed the move of that folder. Today the
      download ends, and the scan leaves the folder out until the cloud
      made the move. The question then comes with the next scan of
      everything, up to a day later. No file is lost. A way: the download
      waits while `row_waits_for_an_owed_move` says so. Done when a test
      with such a file opens the question with no scan of everything.
      2026-12-24.
- [ ] P-160 (fault) Give the conflict copy of a file with a very long name
      a short name that still knows its original. The name of a copy adds
      about 45 bytes (`conflict_copy_path` in
      `core/daemon/src/conflict.rs`), so a name over about 200 bytes has
      no room for it. When two devices edit such a file at once, the edit
      of this device ends as `recovered-file~conflict-…`: it stays on this
      device, and no question asks about it. Close to P-153, which has the
      same gap in a cloud folder on a disk; one way for the name of the
      original can serve both. Done when the conflict opens its question,
      and a rule for the original hides the copy. 2026-12-24.
- [ ] P-217 (fault) Count no failed file when another file takes the name
      of one whose upload starts. The user renames a file in the moment in
      which its upload starts, and gives its old name to another file, as a
      swap of two files does. Vapor then writes an ERROR ("Intent failed
      terminally", "upload source … disappeared"), and the status and the
      app say that a file cannot sync. The next event of the file or the
      next scan clears it, and both files sync. When no file takes the old
      name, Vapor ends such an upload with no error (`executor.rs`, "Local
      file vanished before its upload could start"). Seen in the trace of
      one random run, 1 of 100 orders. Done when a test forces the swap at
      that moment, and there is no failed file and no ERROR line.
      2026-12-24.
- [ ] P-237 (fault) End an upload whose file just left, and do not count it
      as failed. The user renames a file in the moment in which its upload
      opens it, and maybe writes a new one at the old name. The provider
      answers "upload source ... disappeared", which counts as a failure for
      good (`begin_upload` in `core/providers/src/gdrive/mod.rs` and in
      `core/providers/src/filesystem/mod.rs`). No file is lost, and a new
      file at the name goes up on its own. But the status shows one failure
      until the next whole scan, a day at most. The failure can also stay
      over a whole scan (4 of 1,038 programs that were red before, 1 to 3 of
      1,000 orders each). When the scan still finds work for that file, for
      example because the new file at the name has no row in the sync index
      yet, it leaves the failure (`end_failures_the_scan_settled` in
      `core/daemon/src/runtime.rs`). The work then ends with "Upload
      skipped: the cloud already holds these bytes", which does not clear a
      failure either. So the user sees one failed file that is in sync on
      both sides. From reading the code, it ends with the next save of that
      file, or with the next scan that finds nothing to do: the one of the
      day, Sync Now (`vapor reconcile`), or a new start of the daemon. The
      right end is the one that the plan of an upload has for this case:
      "local file vanished before upload". Seen in 1 of 2,400 random runs
      with a Google Drive in memory. Done when a test removes the file
      between the plan and the opening, with both providers, and nothing
      counts as failed. 2026-12-25.
- [ ] P-290 (improvement) Build the second part of the statistics
      (`docs/specs/2026-12-25-statistics.md`, stage 2). Four things are
      missing. The way from Google Drive to this device has no time: ask for
      the time of a change in the request that goes out anyway, correct it
      by the clock of the answer, and check both on the test account. The
      latency suite does not check what the statistics cost, and does not
      compare its own times with theirs. Rows for days, for a year, are not
      kept. `vapor report` does not take the export along. Done when each
      one has a test or a measured budget, and the numbers of a week of a
      real user set the limits of the rules `slower-than-needed` and
      `slow-bytes`, or remove them. 2026-12-25.
- [ ] P-308 (fault) Say what is wrong when a folder in the cloud has the name of a file
      that Vapor sends or fetches. Google Drive only. Google Drive can hold a file and a
      folder of one name.
      The order: somebody gives an older FOLDER the name of the file `lib/b/index.js`
      while work for that file is under way here. The name then stands for the folder.
      Vapor reads the md5 of it, and a folder has none.
      What a user sees: a failed piece of work with "Drive reports no md5 for
      lib/b/index.js (Google-native document types cannot sync as files)". It is no
      Google document. In the log that was read, the right question, a file against a
      folder, was asked some seconds before, so nothing else is missing. No text is lost.
      Seen in 2 of 9 283 random programs with a person on the web page on the repair of
      P-305, and in 2 of 9 213 on `main` (`4171065b4`). The programs: 620002803,
      620008629, 620008341. The message is in `core/providers/src/gdrive/mod.rs`.
      Done when such work ends or waits with the question about the file and the folder,
      with no failed piece of work, and a test with an older folder proves it. The
      message stays for a real Google document. 2026-12-26.
- [ ] P-417 (fault) Finish two ends of the questions about versions. Both come from
      reading the code, and no run has shown them. No file is lost by what was read.
      The first: no test shows the answer to a question about two versions while no
      file has the name. The upload of a file with an open question met another version,
      so Vapor took the file aside, and the download waits. By reading `keep` in
      `core/daemon/src/conflict.rs`, the kept version gets the last name of the file,
      the text of the cloud then takes that name, the kept text becomes a copy, and no
      text is lost.
      The second: when a folder gets the capitals that it has in the cloud
      (`core/daemon/src/reconcile_walk.rs`), the records of second files
      (`name_aliases`) seem to stay at the old spelling. A copy that stands for a second
      file then has no record any more, and nobody asks about its real name.
      Done when a test gives that answer with no file at the name and finds both texts,
      and when a test forces the change of the capitals with a second file in the folder
      and the question about its name still comes. 2026-12-30.

### Speed

- [ ] P-226 (speed) Remember the folders outside the synced folder while
      Vapor reads the changes of a Google Drive account. The feed names
      each object that changed in the whole account. For one outside the
      synced folder, the provider asks for the folders above it, one request
      after the other (`path_for_changed_file` in
      `core/providers/src/gdrive/mod.rs`). It remembers the object as
      outside, and not its folder. So 100 new photos in one other folder
      ask for that folder 100 times, about 0.33 s each, and nothing from the
      cloud comes to this device until the read ends. Two test devices with
      a folder each in one account made reads of 48 s, 47 s, and 37 s
      (2026-12-25). Nothing is lost. The folder can move into the synced
      folder later, so what Vapor remembers about it goes when the feed
      names the folder or one above it. Done when a page with 100 new files
      in one outside folder asks for that folder one time, and a file in a
      folder that moved in comes to this device. 2026-12-25.
- [ ] P-110 (speed) Remember between two looks at a removed cloud folder
      which of its folders hold only hidden files. Each round of a removal
      opens them all again today, so 10 000 of them are 10 000 requests in
      each round (`docs/architecture/data-flow.md`, "The list of a removed
      folder"). Nothing is lost and the removal ends. Done when a removal
      with 10 000 such folders opens each one time, also when a request
      fails between two rounds. 2026-12-24.
- [ ] P-114 (speed) Ask for the state of a path less often. Many of these
      questions protect files: they ask whether a path is still the one
      that the plan saw. A look right before an act stays where it is. A
      question that one step asks twice can be answered one time, when no
      more time passes between the look and the act than today. What was
      measured, for each operation of a `pull-only` mirror of many small
      files:
      - Linux, over five minutes with changes on both sides: 178 `statx`
        calls, and 35 with the daemon of 2026-11-22.
      - macOS, while files change in the cloud: 353 questions of all
        kinds, and 343 with that daemon. So the step up is a matter of
        Linux only.
      - Of the 353 on macOS, 300 are about a path that the same step had
        asked about before. That is the most that the task can win.

      | Check, on macOS | Each operation | Of these, above the sync folders |
      |---|---|---|
      | `stored_spelling`, how the disk spells each name on the way | 186 | 126 |
      | `canonicalize` | 32 | 27 |
      | `first_that_is_no_folder`, a link or a file on the way | 20 | 7 |
      | `path_is_beyond`, another volume | 18 | 0 |
      | The op-id of a file | 14 | 0 |
      | `metadata_at` in the feed and in a listing | 13 | 0 |
      | The list of the mounts | 11 | 0 |
      | `scope_in`, without the checks above | 8 | 3 |

      By step: the feed reads its events (95), a job ends (58), a listing
      (50), a stat (37), a download starts (31), the tick thread (26), a
      poll is applied (20). The first idea: `stored_spelling` starts at
      `/` each time, and the folders above the sync folder are the same
      in every question. The figures are from one run on a runner of
      GitHub. Done when the questions that one step asks twice are asked
      once, and the CPU for 1 000 operations is measured before and after
      on macOS and on Linux. 2026-12-24.
- [ ] P-116 (speed) A budget of CPU and memory for each load of the soak.
      The one CPU budget, 5% of a core on average, was made for the
      `steady` load with about one operation each second. The `bulk` load
      makes about 20 each second, so its report says "over", and nobody
      can tell whether the daemon got slower. CPU seconds for 1 000
      operations compare such runs. The runners of GitHub have different
      processors, and one daemon differed by 28% between two of them, so a
      budget needs that room. Done when each cell of `soak.yml` has a
      budget for the CPU of 1 000 operations and for the highest memory,
      taken from three runs or more, and a run over one of them fails.
      2026-12-24.
- [ ] P-123 (speed) Leave a longer break between two scans of a folder
      that changes all the time. When such a scan takes longer than 30
      seconds, the folder is scanned again after each burst, one scan
      after the other, within the limits of the throttle state. A longer
      break would cost less, and a change would wait longer. Done when the
      break grows with the length of the last scan up to a stated limit, a
      test shows it, and a file that lands in such a folder still reaches
      the cloud within that limit. 2026-12-24.
- [ ] P-126 (speed) Linux: ask for one mount and not for the whole list,
      and end idle worker threads after a minute. What was measured in a
      `pull-only` mirror of many small files on Linux:
      - Each call to a cloud folder on a disk reads the list of all
        mounts, about 13 times for each operation. That is 28% of the
        CPU of the daemon. The question is about one path, and `openat2`
        with `RESOLVE_NO_XDEV` answers it in 1.6 µs. A kept list is no
        way out: the kernel tells a reader that a mount came or left, and
        not that a folder above a mount point got another name.
      - The pool of the transfers ends no worker. After the first burst
        the daemon keeps 58 threads, also with nothing to do. This counts
        on macOS too: 52 threads there.

      The code for both exists on a branch with its tests. Done when the
      CPU for 1 000 operations, the highest memory, and the threads of a
      daemon with nothing to do are measured before and after with the
      same load. 2026-12-24.
- [ ] P-129 (speed) Let a removed folder wait for the next try of a file
      that the cloud refuses for a while. The folder asks the cloud every
      few seconds in that time, and the answer cannot change before the
      file is tried again. With one such file the daemon made 353 requests
      in the first 15 minutes and 42 in the last of an hour. With a wait
      for the next try, a test made 57 and 5. Done when the folder asks
      once for each try of the first file under it, and goes in the
      minutes after the last refusal ends. 2026-12-24.
- [ ] P-137 (speed) Spare calls to the server of a network share. Three
      places ask more than they have to (`docs/architecture/data-flow.md`,
      "What another device changes on a network share"). A name that is
      listed and not there asks for each folder on its way again in each
      round. A look that is refused, because another device has the file
      open to write, reads the whole folder at each try. Each hash on SMB
      opens the file with a shared lock, and for about a millisecond a
      program on another device cannot open the file to write. In a small
      folder the listing gives the same proof with no lock. Done when the
      calls for one round, for one refused look, and for one hash are
      counted before and after, and a hash in a folder of up to 500
      entries takes no lock. 2026-12-24.
- [ ] P-143 (speed) Read the owed moves one time for a scan or for a page
      of the feed. `row_is_of_an_entry_elsewhere` reads all of them for
      each file, which is slow with many owed moves. Done when a test
      counts one read for a scan of many files. 2026-12-24.
- [ ] P-144 (speed) Move a renamed folder as one, also when one of its
      first rows has the mark of a name that left both sides. Today such a
      row ends the pairing, and the files go one by one. No file is lost.
      Done when a test with such a row moves the folder as one.
      2026-12-24.
- [ ] P-149 (speed) Forget a kept file when nothing waits for it. When the
      deletion of a single file is refused, Vapor notes the file until a
      removal above it ends, or until a restart. Done when the note goes
      with the deletion that nothing waits for. 2026-12-24.
- [ ] P-155 (speed) Find what brought 5 MB more memory to a sync of 10 000
      files. The daemon held 45.0 MB in that case of the latency suite on
      2026-12-24 (`sync-10k-rss` on a Mac runner of GitHub, one round),
      and 39.5 MB on 2026-12-06, where three rounds of another run gave
      38.1 to 39.9 MB. The budget is 49.9 MB, so one more such step turns
      the release gate red. Done when a comparison of commits names the
      change that brought it, and the memory is back near 40 MB or this
      row says what the memory is for. 2026-12-24.
- [ ] P-163 (speed) Let the read before a move wait for the throttle at no
      cost. When the throttle stops the read of the files that a pair of
      two folders rests on, the try costs an attempt, and the next one
      starts again at the first file. The read also holds the one place
      that the planner has at `Throttled`. A way: put the intent off as
      the planner does, and read under a hash permit
      (`the_files_of_the_pair_are_the_synced_ones` in
      `core/daemon/src/provider_jobs.rs`). The same function can answer
      before it reads a file when the cloud has nothing at the old place
      and the move goes by no id. Done when a test with such a stop counts
      no attempt and reads each file one time. 2026-12-24.
- [ ] P-169 (speed) Fewer looks while the cloud refuses to remove a file.
      A file has the name of a folder in the cloud, and the cloud refuses
      to remove a file in that folder. Each save of the file then costs
      one scan of the folder above and one refused removal, until the
      saves stop. Done when a save after a refusal that still stands costs
      neither. 2026-12-24.
- [ ] P-173 (speed) Ask the server one time for all files that land in one
      folder of a share in one tick. With the local folder on a network
      share, each rename that must replace nothing asks whether the name
      is free (`is_free_now` in `core/platform/src/fs_ops.rs`). It runs on
      the tick thread. In a guest, with no network between, one question
      took 43 ms on SMB in the median and 93 ms at most, and 0.3 ms on NFS
      (200 tries each). So about 20 files land in a second on SMB. One
      page of the changes feed can hold 256 files that the cloud moved,
      and one tick works the whole page
      (`core/daemon/src/remote_sync.rs`): about 11 s with no other work of
      that profile. Nobody measured the steps of the question one by one.
      Each file still needs a look of its own right before its rename, so
      that the gap stays one round trip. Done when 1,000 small files come
      down to a folder on an SMB share with at most one question for the
      folder in a tick, S283 is green, and its ten names stay. 2026-12-24.
- [ ] P-207 (speed) Read the hash of a cloud file for a `pull-only`
      profile before a download that only a new tag asks for. The object
      has the size and the time of its index row, and the tag of another
      write: another device gave the same bytes, or a scan found a change
      of only the capitals. The planner (`mirror_holds_the_cloud_file` in
      `core/daemon/src/executor.rs`) sends the whole download, because the
      `stat` of a cloud folder on a disk has no hash. `two-way` reads the
      hash there and downloads nothing. The download lands one time, puts
      the same bytes, and the row takes the tag. On a full disk it takes
      the oldest days of Vapor's trash first, and then waits with "no
      room", although the file is in sync. Done when such a file costs a
      read of the cloud object and no download. 2026-12-24.
- [ ] P-223 (speed) Go on with the read of a large file after a throttle
      stop. After the download of a large file, a worker reads the file here
      in steps of 8 MiB, and asks the throttle state before each one
      (`DisplacedFileCheck::run` in `core/daemon/src/local_hash.rs`). When
      the throttle says stop, the new version stays staged, and the next
      read starts at the first byte of the file. On a device that stops
      often, a large file is read again and again before its download lands.
      Done when a test stops the read after some steps, and the next one
      reads only the rest of a file that did not change. 2026-12-24.
- [ ] P-220 (speed) Do not fetch a file back from iCloud because the system
      took its content off the disk. The local folder is in iCloud Drive,
      and macOS takes the content of a file away to save room. When the
      watcher reports that as a change of the file, Vapor plans an upload
      and reads the file, so iCloud downloads it again. A scan leaves such a
      file alone already (`fs_ops::content_is_away`); a report that comes
      while Vapor runs does not. The content of the file is not at risk, but
      the room on the disk is used again, and on a full disk iCloud can take
      the file away once more. Found by reading, not measured: no program
      can set the flag of the system, and no test used a real folder of
      iCloud. Done when a report for a file whose content is away, with the
      size and the date of its row, reads nothing, a test with the hook of
      the flag proves it, and an edit that iCloud brings from another Mac
      still goes up. 2026-12-24.
- [ ] P-261 Look one time at a folder whose move waits, and not at each file
      in it. The user moves a folder while a large file in it goes up, and
      many other files of it wait. The move waits for that upload, which is
      right. In that time Vapor looks at each waiting file again each second.
      Each look also writes the row of that file in the queue. Seen in a soak
      on Google Drive: 230 files for 90 seconds, so about 230 small writes to
      the disk each second, and no request to the cloud. One look for the
      folder is enough. Done when a test counts the looks of such a wait, and
      they do not grow with the number of files. 2026-12-25.
- [ ] P-270 (fault) Let one row of the queue try a file again, and not two.
      A change that comes while a try of the same file runs makes a second row
      in the queue, because the work in flight may have read an older file.
      When that try then fails for now, as with no connection, its row waits
      for its own next try, and the second row does the same. So one file has
      two rows that each try on their own, until one of them ends well. In the
      test of an hour with no look at one file on a Google Drive in memory, the
      two rows had 12 and 13 tries, where one row has about 12. That test had
      two downloads. From reading the code it is the same for each kind of
      transfer. No file is lost, and the other row ends with nothing to do. A
      user sees nothing of it but a file that counts two times as waiting. A
      transfer that waits for room has the answer already: it hands its work
      to the second row and ends (`hand_over_leased_to_queued` in
      `core/daemon/src/state_db.rs`). After the first release. Done when a test
      fails a try with a second row in the queue, for an upload and for a
      download, and one row is left, with the longer wait. 2026-12-25.
- [ ] P-267 Ask again soon which program has an old file open, also on a busy
      device. The old version of a file that the cloud replaced waits under a
      hidden name of Vapor in its folder until Vapor has asked that question.
      The next question waits 50 times as long as the last one took
      (`Passes::is_due` in `core/daemon/src/files_aside.rs`), so that the
      questions stay below 2% of one core. But Vapor measures the time by the
      clock, and not the CPU time. On a busy device one question of 4.6 s was
      seen, where 0.1 s of CPU is usual, and then the next one waits for almost
      4 minutes. In that time the old version stays and takes its room on the
      disk. Nothing is lost. V84 of Tier VM waits 90 seconds for such an end,
      so a question of more than 1.8 s could make it red (from reading). Done
      when the wait counts the CPU time of the question, and a test with a slow
      question shows the short wait. 2026-12-25.

### Tests, and what no user should meet

- [ ] P-117 (fault) Take a failed look at a folder for a failed look in
      three more places. Each one takes every error for "not there" and
      goes on to the folder above, so a share that does not answer for a
      moment is read as the disk above it: the room for a download
      (`core/daemon/src/device_room.rs`), the restore from the trash of a
      cloud folder (`core/providers/src/filesystem/cloud_trash.rs`), and
      `vapor trash` (`core/cli/src/commands/trash.rs`). Checks after them
      stop a loss. Done when only "not found" goes on to the folder above,
      as in `fs_ops::volume_of`, with a test for each place. 2026-12-24.
- [ ] P-121 (test) Test that the WARNING about a volume that refuses a
      trash folder comes one time for old versions and one time for copies
      (`first_refusal_on_the_volume_of` in `core/daemon/src/trash.rs`).
      With one memory for both, no test fails today. Done when one does.
      2026-12-24.
- [ ] P-125 (test) Let the test that draws orders around an ignore rule
      (`core/daemon/src/runtime_rule_order_tests.rs`) find each known
      fault by itself. With the repair taken away, 1 600 orders do not
      find three of them: a folder that the cloud moves under a rule, a
      row that is written under a rule, and an upload that outlives its
      rule. A fixed test holds each of the three. Draw a part of the kinds
      of steps for each order, and the time after a step. At the end,
      remove each ignore file, also one that moved with its folder, and
      compare the files of both sides. Done when 4 000 orders find each of
      the five faults with its repair taken away, and 4 000 orders find
      nothing in the code as it is. 2026-12-24.
- [ ] P-138 (test) Test two ways of a look at a file on SMB that no test
      reaches. A server can refuse the shared lock, and then the listing
      of the folder decides (`look_at` in
      `core/platform/src/fs_ops/open_folder.rs`). No server in the tests
      refuses it. The second way is a look while a program on this device
      has the file open. It was measured by hand and was right 60 of 60
      times. Done when a test gives each way the version that is on the
      server, and fails when the comparison with the listing is taken out.
      2026-12-24.
- [ ] P-152 (test) Let S290 prove for the cloud folder that nobody is
      asked. It allows each warning that holds "cloud root", and the line
      "Sync root replaced" for the cloud folder holds that text. Only the
      unit test proves it today. Done when the scenario is red for that
      line. 2026-12-24.
- [ ] P-156 (test) Give the soak a step "twins", in which one folder can
      be taken for another one. Each file of the soak has a size and a
      time of its own, so no run could meet two folders with files of the
      same names, sizes, and time, as npm packages have. The step makes
      two such folders with other content and one fixed time. Then it does
      one of three things: it removes `a` and gives `b` the name `a`, it
      swaps the two, or it moves `a` away and makes a new folder in its
      place. It does that in one burst, and also with a crash in between.
      The model needs no change: it compares content by SHA-256. The
      `steady` load does not get the step, because a Tier 1 test holds its
      stream for the budgets. An old seed gives another run in each load
      that gets it. Done when a run on a commit from before the repair
      stops with `wrong-content`, and the same seed is green after it.
      2026-12-24.
- [ ] P-218 (test) Let the random test of real tools on Google Drive ask if
      each file is at its place
      (`core/daemon/src/runtime_drive_model_tests.rs`). It checks that no
      content is lost and that both sides hold the same. So a move that
      takes the wrong cloud object is silent as long as each content is
      still somewhere. The place of a file is where the last act of a
      person put it. When both sides gave it another place at the same
      time, the rule for names decides. Done when a wrong move that loses
      no content is red, each forced order is as before, and 10 000 seeds
      show no place that is right and counts as wrong. 2026-12-24.
- [ ] P-168 (fault) Check an id of a folder on a volume that was set back
      to an older snapshot. The volume can then give a new folder the
      number that a later folder had, and the index can still know that
      one. Suspected, not seen. Done when a test sets an APFS volume back
      to a snapshot in a guest, and either no number comes back or the
      scan compares the content before it moves a folder. 2026-12-24.
- [ ] P-170 (fault) Stop the work that runs when the check of the cloud
      root finds another kind of disk. The check drops the sync index, and
      a transfer or a walk in progress goes on, where the `reattach`
      answer stops both. Nothing is lost: the provider refuses each call
      on that disk until the index went, a download that lands reads its
      row again and keeps both versions when there is none, and a removal
      on either side needs the row. The cost is work that ends with a
      refusal. From reading the code. Done when no work that started
      before the drop goes on after it. 2026-12-24.
- [ ] P-171 (fault) Ask for the rule about capitals again when another
      disk takes the path of the cloud folder. The filesystem provider
      asks for it only when the path is new, so it keeps the rule of the
      first disk. It uses the rule for a disk that is mounted inside the
      cloud folder. From reading the code. Done when a mount inside the
      folder is found by the rule of the disk that is there now.
      2026-12-24.
- [ ] P-182 (fault) Give the check of the cloud root a pause when it finds
      the root in order and the first look refuses it. The next tick asks
      again, with no end, and nothing syncs. Three inputs do that, all on
      a disk where the answer about capitals is "joined": the disk always
      fails for `.VAPOR-ROOT` alone; that name is a file made by hand with
      the size and the time of the marker and another content; or it is a
      link to the marker, which the check does not follow and the look
      does. No file is lost, and no such disk or program is known. From
      reading the code. Done when each of the three is asked at the pace
      of the other retries, and the status names the cause. 2026-12-24.
- [ ] P-210 (system) Read the time of the last change of a file on
      Windows. A tool that writes into a file in the seconds after it came
      down, and gives it its old size and date, looks like Vapor's own
      write there: `fs_ops::change_time` gives the later one of the two
      times that Windows has in its metadata, and a program can set both.
      So the edit stays on this device until the file changes again. macOS
      and Linux are right. Done when `change_time` asks Windows for
      `ChangeTime` (`FILE_BASIC_INFO`), and
      `a_write_between_any_two_steps_of_a_change_of_the_cloud_stays` in
      `core/daemon/src/runtime_file_moved_over_tests.rs` has no exception
      for Windows. 2026-12-24.
- [ ] P-214 (system) Find what made the folder test red on Windows, two times.
      `the_first_move_and_the_work_in_the_folder_do_not_wait_for_each_other`
      (`core/daemon/src/runtime_folder_into_itself_tests.rs`), the case
      `ADownloadThatFails`.
      - The first end, the same on both sides: `in/a~conflict-….txt` and
        `in/x~conflict-….raw` (the files of pics), `in/in/a.txt` and
        `in/in/x.raw` (of in), and `pics/in/` with `a.txt`, `x.raw` (the same
        two again), and `large.bin`. No content was lost.
      - The second end: the same, but only `a.txt` is a conflict copy.
        `in/x.raw` is right, and `pics/in/` holds `a.txt` and `large.bin`.
        So the files that became a conflict copy are the files that are at two
        places. This fits a plan for them that was made before the first move
        of the folder landed.
      - Forced on a Mac, each request of the cloud: one of them late by up to 45
        ticks, all of them late at random with moves that the cloud refuses for a
        moment (316 runs), one folder move that the cloud refuses for up to 140
        ticks, and the time between a move on the disk and its ids held open. All
        green, the long refusal also with no file numbers.
      - A move that the cloud makes and answers with an error, when the test
        cloud keeps the old ids: `pics/in/` stays with the three files, as in the
        first end, but with no conflict copy.
      - **A weak spot in the code for Windows, forced too.** The move of a folder
        makes an empty folder at the new name, removes it, and renames
        (`folder_noclobber` in `core/platform/src/fs_ops.rs`). When Windows does not
        let that empty folder go at once, the next try finds the name taken, and
        Vapor goes file by file. With the empty folder there for two seconds of
        the test clock or more, the files of pics become conflict copies: nearly
        each run is red. The rest of the end is another one than on the runner, so
        it is not shown to be the cause. The repair of P-109 for Windows
        (`MoveFileExW`, one call) makes no empty folder, so it ends this too.
      - The case does not run on Windows until then. The two other cases do.
      - The third end, on Linux: only `in/a.txt` is a conflict copy. `in/x.raw` and
        the files of `in/in/` are right, and no `pics/in/` is left. One time in 44
        jobs, 2026-12-26. So the cause is not only the empty folder of the move on
        Windows.
      - Done when a forced order gives the end of the Windows run, the product or
        the test is repaired, and the case runs on Windows again. 2026-12-24.
- [ ] P-215 (system) Ask for a report also for a file with no row at the
      landing of a download. A new file comes down, and the same content
      is here with no row. A worker reads the file here. Another file with
      its size and date takes the path before the landing.
      `take_a_report_that_waits` in `core/daemon/src/executor.rs` gives
      `false` with no row, so the hash of the first file counts for the
      second one, and it goes with no copy. It needs a system that gives a
      file no number (Windows, a Linux volume with no creation time).
      Found by reading, not reproduced. Done when a forced order is red
      without the repair and green with it. 2026-12-24.
- [ ] P-224 (fault) Leave no second object when Google Drive makes the first
      save of a new file late. The connection drops in the moment of that
      save, Vapor gives the upload up and sends the file again, and Drive
      still makes the first object seconds later. The cloud folder then has
      two files of one name, and Vapor asks the user about the name. When
      the user removed the new file in between, the file comes back on this
      device. No content is lost: this device, the same device with a new
      state database, a new device, and a device that had the newer save
      each keep the newer text, and the older one stays in the cloud. Seen
      with a Google Drive in memory: with 12 and 30 seconds there are two
      objects, and with 3 seconds there is one. The removed file comes back
      with each of the three times. Seen one time with the real Google Drive
      too, in a round of two people (seed 48, round 4, at `9adf73678`).
      There the first save was not late: the connection dropped while it was
      out, the save landed, and only its answer was lost. When the network
      was back, the log said "The cloud holds an earlier upload of this
      device that the index did not record; the local file goes up instead
      of a download", and Vapor sent the file with a new request for a new
      object. The other device deleted the file 22 s later. The log then
      said "Skipping Drive deletion of an unmapped file id", and the file
      was there again on both sides. Read from the log, the account was not
      looked at. Done when a test holds each of the three times: one object
      with the newest text, and no file again that the user removed. Done
      also when such a file goes up into the object that landed. 2026-12-24.
- [ ] P-5 (decision) Decide the Google verification path again before
      other people use Vapor. The owner decided on 2026-11-29 (D16 of
      `docs/specs/2026-11-29-core-cli-round-four.md`): Vapor keeps the
      full `drive` scope, the Google client stays in Testing with the
      owner as a tester, and no verification is asked from Google for now.
      A sign-in then ends after 7 days
      (`docs/operations/provider-auth-operations.md`). The scope is
      restricted: Google requires app verification and a yearly security
      assessment before more than 100 users can sign in. The choice then
      is verification, or a narrower scope with what it costs. It gates
      general availability of the Drive provider. Done when the owner
      chose one of the two, and people other than the owner can sign in
      for longer than 7 days, or the scope is the narrower one.
- [ ] P-73 (system) `AppInstall` on Linux and on Windows
      (`core/platform/src/app_install`), so `vapor uninstall` removes a
      whole install there. Both answer `unsupported` today, because Vapor
      has no package on either, and the command removes one runtime
      directory that is not the default one. It is work of the packages
      (C7-10, C6-11), and it opens with a question: those systems remove a
      package with a tool of their own (`apt`, `dnf`, Installed apps),
      which leaves the jobs, the sign-ins, and `~/.vapor` of each account.
      Done when the native one keeps the contract of the trait on each
      system that ships a package.
- [ ] P-242 (fault) Find why a file has its other name again on Windows.
      The user gives it another name and takes the old one back before
      the answer of the move in the cloud, and only a scan saw the first
      step. At the end the file has the other name again on this device.
      No text is lost. Red one time, in CI, and no Windows app ships yet.
      The case is left out on Windows in
      `core/daemon/src/runtime_put_back_tests.rs`. Three forced orders are
      green on a Mac, with the numbers of files and folders on and off:
      the feed tells of the move before the user takes the name back, it
      tells of it after that and before the answer, and both with the tag
      of the move in the feed. The same case is red on a Mac when the answer
      of the feed comes 2 to 5 ms late: 15 of 36 runs, and 0 of 36 with the
      test helper that waits for the feed (`rest_with_workers`). The end is
      another one there ("a scan still found work"), so the cause on Windows
      is likely the same and not proved. Done when the case runs on Windows
      again with that helper, and stays green there. 2026-12-25.
- [ ] P-259 Let the Google Drive in memory of the random search refuse calls
      as the real one does. It refuses a call only with 503. Let some calls
      get 429, and 403 with `userRateLimitExceeded`: the provider reads these
      as a rate limit and slows the account down, so the order of the calls
      changes. Let a few get a 403 for one file too, which is a permanent
      refusal. A review found a gap that only a refusal of a move shows, and
      no search had seen it. Done when a search with these answers ran and
      each red run is read. 2026-12-25.
- [ ] P-277 Make each story of a person strict again after the first
      release. Until then a round of the soak is red only when a text is
      missing or wrong after the scan, a hidden file goes out, work never
      ends, or the daemon fails. A file at two places, or one that needs a
      scan to come to its place, is named and counted, and more than 1 in 10
      such rounds makes the run red. The faults behind them wait for the
      time after the first release (owner, 2026-12-24), and without the rule
      the soak of the tag would be red by chance in most runs. In 565 rounds
      none lost a text. Done when the faults behind the eight rounds of
      2026-12-25 are repaired (P-234, P-247, P-263, P-266, P-274, P-275),
      and each such round is red again. 2026-12-25.
- [ ] P-288 (test) Let the cloud with ids of the daemon tests answer as Google
      Drive does in three more orders. It is `IdCloud` in
      `core/daemon/src/runtime_cloud_rename_tests.rs`, a folder on the disk with
      a list of ids. The random orders around an ignore rule run on it, and so do
      many tests of renames. The three differences are from reading the code. No
      red run came from one of them.
      1. A folder that the daemon moves gets its tag only when the held answer
         comes. Google Drive writes the tag together with the move. A scan during
         the hold sees the folder with no tag. When another device moves the
         folder on in that time, the tag is written nowhere.
      2. An upload whose folder left answers with a new id for that folder. The
         folder took its real id along. The index can record the new one when it
         knows none.
      3. On Windows, another device cannot move a folder while a worker has a
         part of an upload open in it, and that worker can wait for the same lock.
         The test tries for about 4 seconds and ends with "stays open". Google
         Drive has no such limit.
      After the first release. Done when the tag moves with the folder, when an
      upload takes the ids of its folders at its begin, and when a move by
      another device on Windows waits for no worker that waits for it. A test
      covers each of the first two. 2026-12-25.
- [ ] P-272 Keep a manual guest up after the session of the agent that
      started it. The owner tried the installer in a guest with a window
      (`./scripts/vm.sh --guest --window`), and the window disappeared after
      10 minutes. The system log shows the end of the agent's process, and
      the end of `tart` half a second later, with no crash report. The
      harness gives `tart` its own process group, but the program that runs
      the agent ends everything that its session started. The link is from
      the times, and nobody forced it. `docs/development/vm-verification.md`
      says that the end of the session does not close a guest. Done when a
      guest that an agent started lives through the end of its session, or
      when the document says how to start one that does. 2026-12-25.
- [ ] P-278 (fault) Leave no login item behind when the user removes Vapor
      and restarts the Mac within seconds. macOS says at once that the login
      item of the app is off, and writes that to its disk some seconds later
      (2.8 s in one guest). A restart before that reads the old record, and the
      item is on again with no app behind it. Nothing starts: in a guest no
      process of Vapor ran in the 20 s after such a restart. What System
      Settings shows then is not known. A restart directly after
      `vapor uninstall` forces it. The command could wait until the database
      of macOS on the disk has the item as off, as V90 and V110 of Tier VM do
      (`login_item_saved_as_off` in `tools/vm/src/scenario.rs`). Done when a
      removal with a restart at once leaves no login item that is on, or when
      `docs/product/install.md` names the limit. 2026-12-25.
- [ ] TR-8 Adopt the Drive budgets from three rounds on the daemon of
      the release. The budgets of the class `maintainer-mac-gdrive`
      came from a daemon before small files moved through Google Drive
      with fewer requests and before a rename in Google Drive came down
      as one rename, so they hold figures but not those of the release.
      The three rounds run again on `main` once the core and CLI work
      before the release is merged, on the maintainer's Mac with no
      other build or test on it, and `vapor-soak perf-adopt` replaces
      the class with them.
      It comes after the first prerelease (owner, 2026-12-26). The latency
      cases of the release gate wait for it too: they need a link of 60
      Mbit/s in each direction, and the Wi-Fi of that Mac gave less at each
      look. A network cable to the router is the first thing to try. Eight
      of the ten figures do not depend on the link, and they were inside the
      budgets of now in three rounds on 2026-12-26. An edit was 0.5 s and a
      deletion 0.3 s slower on the way up than on 2026-12-07: look if that
      is the link or the code.
- [ ] TR-12 The Google Drive leg of the release gate has not run
      inside the gate yet. Its scenarios are there and ran by
      themselves (`./scripts/e2e.sh --provider gdrive`); the first
      release after 2026-11-29 runs `./scripts/release.sh` with the
      leg for real. The gate stops at its start when the sign-in of
      the test account is missing or over.
- [ ] P-429 (ci) Compare the random search of a release in a way that is fair to a new
      version. The search takes the programs that are red on the new version and plays them
      on the last release too. A program that is red only on the last release is never in
      the list, so each new version looks worse. Three searches of one commit of
      `1.0.0-alpha.3` named 7 programs as `NEW`, and none was a loss by Vapor. The other way
      round, 14 programs that an older version had found were red in 12 of 4 200 orders on
      `1.0.0-alpha.3` and in 82 on `1.0.0-alpha.2`. Repairs since then can be a part of that.
      Two ways, and nobody has built one: take programs from both versions, or compare the
      share of red programs. Two others do not work: the test of the last release on both
      sides (the programs stay `NEW`), and how often a text is gone at the end (a faster
      sync lets a person meet the text sooner, and remove it).
      Until then a `NEW` loss stops each release but `1.0.0-alpha.3` (the exception in
      `scripts/search.sh`, owner, 2026-12-31), which goes with this task.
      Done when a fault on purpose is `NEW`, when the programs above are not, and when the
      exception is gone. 2026-12-31.
- [ ] P-414 (ci) Make a full run of `prove.yml` shorter with no check less. The first
      one took 78 minutes (2026-12-30, run 52816688192), and that was the job `perf`
      alone: 36 minutes for the model tests before its first measurement, 19 of them
      to compile with no cache, 17 for its soak cell, and 24 for the speed suite. The
      model tests measure nothing. Three steps, in this order:
      1. They go to a Linux job of their own, compiled as `search.yml` does it (no link
         time optimization). `perf` then takes about 42 minutes.
      2. The short soak of the Mac waits for `lint` of the Mac. Six jobs want the five
         Macs of GitHub, and a long one can start late.
      3. The long soak takes 41 minutes in place of 45. The check of the memory judges
         from 40 minutes on, and the slowest load needs up to 35 for one cycle.
      The long soak is the longest job then, with about 50 minutes, so the whole run
      takes about that. These are estimates. Below that a check has to change. Done when
      a run on `main` shows it, and `scripts/proof.sh` knows the new job. After the first
      release. 2026-12-30.
- [ ] TR-35 (ci) Let `./scripts/version.sh tag` refuse a tree that no run of `prove.yml`
      tested. The answer of `scripts/proof.sh` counts at the tag. A person still has to
      ask it before the push of the tag, and nothing holds the push when nobody does: the
      tag then runs every test, and a fault that shows only there costs the version,
      because a pushed tag does not move. Done when the script asks, with a test for a no.
      2026-12-27.
- [ ] TR-40 (speed) Let the release gate leave the latency leg out for a prerelease,
      and run legs next to each other. `./scripts/release.sh` starts with the latency cases
      of Google Drive. They need a link of 60 Mbit/s in each direction, and their budgets
      are from 2026-12-07 (TR-8). A prerelease does not need this leg (owner, 2026-12-26),
      but the script has no way to leave it out, so it stops at once on a slower link. The
      gates of the two prereleases ran by hand with other scripts for that reason. Two parts:
      1. An option that leaves this leg out. It works only when `VERSION` is a prerelease,
         a stable version refuses it, one line of the output names the leg and the reason,
         and `--resume` stays right. Tests for both in `scripts/tests/release.sh`.
      2. The e2e suite with Google Drive runs next to the app suite. It waits for the
         network and uses little of the processor.
      The times of the legs on the maintainer's Mac, 2026-12-30 (measured: m, calculated: c;
      the ones with a star are from 2026-12-26 and 27):

      | Leg | Minutes |
      |---|---|
      | Latency cases with Google Drive | 15 c |
      | e2e with Google Drive | 26 c |
      | The app with Google Drive, in a guest | 14 m |
      | Soak with Google Drive and faults | 33 m* |
      | Stories of a person with Google Drive | 17 m* |
      | Format, lint, Tier 1 | 7 m* |
      | e2e with a cloud folder on the disk | 7 c |
      | e2e in a guest | 4 m |
      | The app suite in guests | 60 c |

      In all about 3 hours, 2 hours 50 minutes without the latency leg, and about 2 hours
      25 minutes with part 2. Format, lint, Tier 1, and both e2e legs with no Google Drive
      run in `prove.yml` too, so a later step can take them out of the gate (18 minutes).
      Done when `./scripts/release.sh` runs a prerelease from start to end with no other
      script, and a stable version still runs each leg. 2026-12-30.

- [ ] P-420 (fault) Write no warning when a file that just came down is gone before its tag.
      After a download lands, Vapor puts its tag on the file (`env.tags.write_op_id` in
      `core/daemon/src/executor.rs`). When another program removes the file in that instant,
      the log has a WARNING, "Applied downloaded payload but could not record its op-id
      tag", with "No such file or directory". `git gc` does that to an object that came down
      while it runs. Nothing is lost: the removal is what the program wanted, and it goes to
      the cloud like each other one. A warning is for what a user may need to act on, so
      this case is an INFO line, or none. Each other error of the tag stays a warning.
      Seen one time in S350 next to an old copy, on a Mac (`main` c5a8cab9d, seed 198739936).
      Done when a test removes the file between the landing and the tag, and the log has no
      warning. The hook `AFTER_THE_LANDING` is at that place. 2026-12-30.
- [ ] P-423 (test) Count right what the random Drive test still counts wrong. Its ledger is in
      `core/daemon/src/runtime_drive_model_tests.rs`. No text is lost in the first three, and
      each one can make the verdict of a release red.
      1. The other device moves its file away from a name of which Vapor has a conflict copy.
         The user puts an equal file at the name, and Vapor takes that one with the move. The
         words: 3169001291530010103, 20 of 700 orders. Five rules for it were tried, and each
         one hid a real loss. So the way is a change in Vapor, or none.
      2. One file stands at two places here for some minutes, and the user removes one of them
         (P-418). An idea, not tried: the user removed the file when it went at the place
         where its cloud object is.
      3. The other device puts a backup of a folder in its place, with a conflict copy in it.
         The test says `LOST`, and the text is on both sides. The cause is not known.
      In these three a loss would stay hidden:
      4. A person gives the conflict copy another name, the other device saves over its version
         or removes it, and Vapor then loses the renamed file.
      5. The user renames a folder, copies it back to its old name, and removes the renamed one.
         Vapor then loses the conflict copy in it, first on this device.
      6. Vapor loses the conflict copy, and then the other device removes its version.
      Done when each of the six has a test that forces it and the count is right there, or when
      `docs/architecture/testing-strategy.md` states the limit. 2026-12-31.
- [ ] P-430 (fault) Send a new file to the cloud when another device removed its folder at that
      moment. The user removes a synced file and saves a new one under its name. Before that one
      is in the cloud, another device gives the folder another name and removes it. Here the
      folder takes the new name, and what was synced in it goes to the trash, as it should. The
      new file stays in the folder on this device, and it does not go to the cloud. Its work
      waits with `CLOUD_NAME_WAIT_REASON` ("two entries there have one name, …"), and that is
      not the cause: the folder is gone there. Vapor asks again after 1, 2, 4, 8, and 16
      minutes, and then each 30 minutes. Nothing is lost on this device.
      The wait comes from `stays_in_the_shadow` in `core/daemon/src/executor.rs`. The place that
      calls it decides: the probe says that no path stands for the cloud object of the old file
      (`is_shadowed`), or its new place is taken here (`its_new_place_is_taken`). Which of the
      two holds in this order is not known.
      Seen in the random Drive test, program 3176886892629019863 (its words are in
      `core/daemon/tests/drive_model_red_runs.txt`): 4 of 2 000 orders do not come to rest on
      `1.0.0-alpha.3`, and 2 of 2 000 on `1.0.0-alpha.2`.
      Not checked: if a restart or the daily scan ends the wait, and what the app shows.
      Done when a test forces this order, the new file is in the cloud at its end, and each
      reason that Vapor writes on the way fits. 2026-12-31.

## Backlog

Ideas that may be done: an entry here never holds work back, and it
is not counted as open work (`README.md`).

- [ ] P-62 Follow the kinds of proxy and the proxy sign-ins that the
      HTTP transport does not: an NTLM, Kerberos, or Digest sign-in; a
      password that the keychain holds; a SOCKS proxy; and a proxy that
      is itself reached over TLS. Today a request goes directly when its
      proxy is of such a kind, and a proxy that asks for such a sign-in
      refuses it (`docs/product/configuration.md`, Network).
- [ ] P-365 Let a scan of one folder go on next to a long scan of everything.
      The queue runs one scan at a time. A commit of more than 200 objects is a
      burst, which a scan of its folder finds. During the scan of each day in a
      large folder on a cloud API these objects, and their branch with them, sync
      only after it. The scan that runs could take such a folder in at the front
      of its list (`docs/architecture/data-flow.md` §The order in a git
      repository). 2026-12-29.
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
      stand-in that answers as a daemon of another version. A state database of another version has its scenario (S84).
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
- [ ] P-65 The commit of an upload on a disk works through the open
      folder. Today it works by path: the exchange of the two files,
      the removal of the replaced one, and the tag file next to the
      target. It matters when the folder gets another name between two
      of these calls. The replaced version or the tag file then stays
      in the renamed folder, under a hidden name or with no object,
      and when another writer landed a version in the same moment,
      that version is the hidden one. P-60 is the same idea for the
      root. Found by the review of the pull request that cleans up
      after an upload that does not land, 2026-12-11.
- [ ] P-63 A cloud root that a merge left in Google Drive. Two
      devices made the same cloud root at one moment, and a file whose
      name is taken came into the later folder while that folder went
      to the trash. The folder comes back and the merge ends. When the
      profile adopted the folder made first, the common case, the
      later one then stays in Drive outside every sync root. No file
      is lost. What it holds does not sync, and nothing tells the
      user. The idea: name that folder once in the log, the timeline,
      and the status. Found by the build of that merge, 2026-12-11.
- [ ] P-64 A cloud folder on a disk: a link to a folder inside the
      cloud folder is followed. The documents say that links are
      invisible to sync. The filesystem provider refuses a link in a
      folder above a path only when it leads out of the cloud folder
      (`scope_in`), so one that leads to another place inside it goes
      through, for a look at one path too. No listing shows a path
      under such a link, so only a local file at that path brings the
      engine there. Found by the build of the fix for a folder that
      is renamed during a download into it, 2026-12-11.
- [ ] P-61 Check the count of the Google Drive cache by path. A walk
      or a listing keeps nothing that it found when any trust of a
      folder was dropped while one of its requests ran, wherever that
      was. So while deletions, removals of the feed, or moves run next
      to writes, a write walks from the root (up to 3 lists in place of
      1), and a read by path walks in place of one read by id. The
      idea: keep a short list of the paths that changed after the
      count that the walk noted, and refuse only a write at or under
      such a path, or every write when the list ran over. The count
      also moves for objects outside the cloud folder (a removal of an
      id that was never mapped, a new folder anywhere in the account),
      because the feed is for the whole account and the count comes
      before the place is known. In one burst, the download phase of
      the receiving device sent 0.77 lists for each file against 0.44
      before the count covered new objects and listings: one run, and
      the cause is not proven. Found by the review of the pull request
      for small files, 2026-12-07.
- [ ] P-66 Run the script tests of `version.sh` on Windows again. Until
      then nothing checks under Git for Windows that it bumps, checks,
      and refuses correctly; macOS and Linux check it. CI runs
      `scope.sh` on Ubuntu only, so its tests need no Windows.
      - Proven: the bash of Git for Windows ran the body of one `$( )`
        of `scope-test` twice at the same time, and both runs failed
        on a pipe that nobody read. In the source of its runtime,
        `fork()` gives the parent 0, as it does the child, when the
        runtime does not find the `winpid.<n>` link of the child.
      - Not proven: that a missing link is what happened, and why one
        is missing. `scope-test` was red in 2 of 203 real jobs, and in
        0 of 1001 runs on the same runner with no cargo run before
        them. So the first thing to try is the script tests before
        cargo.
      - The test comes back with a fix of the runtime, or with a
        way around that is proven. Found by a red `test` job on
        Windows, 2026-12-11.
- [ ] P-67 Forget the rows under a file that took the name of a synced
      folder at once, in each case.
      - Today they stay until a later walk of the folder that holds
        the file when a cloud removal under that name arrives while a
        change of this device is not in the queue yet, or while the
        rows can belong to a folder that this device moved. They do
        harm only when another device also removes the file and puts
        the folder back with the same bytes before that walk.
      - The result: the cloud file that came back reads as removed
        here, and it goes to the trash of the provider.
      - A stricter rule does not work: the write that records a file as
        synced would remove every row under its name. It also removes
        the rows that pair a file or a folder that both devices moved,
        and that entry then arrives a second time, under the cloud's
        name. Found by the review of the pull request for a file over a
        synced folder, 2026-12-11.
- [ ] P-68 Keep a record on the disk of a folder rename on this device
      while it runs. When the cloud gave a folder another name, the tick
      renames it here and then writes its new paths to the state
      database. A kill between the two leaves the new name on the disk
      and the old paths in the database. The start repairs the rows of
      the files, but a save that waited goes up with no row to compare
      with and ends in a conflict copy, and a deletion that waited is
      undone: the file comes back from the cloud. No data is lost. With
      no row, keeping data wins, so the fix is a record and not another
      rule. The window is one tick of one folder rename. Found by the
      review of the pull request for work under a folder that the cloud
      renames, 2026-12-11.
- [ ] P-71 End a crash-loop pause also when `vapor config set
      autoLaunch false` is killed before its end. The command removes
      the jobs, writes the key, and clears the crash history last. A
      kill between the last two steps leaves the pause. The user sees
      it later: `vapor config set autoLaunch true` refuses, and says
      that a crash-loop pause holds the daemon. `vapor service
      acknowledge` or a second `false` ends it. It is rare: the daemon
      must be in a pause already, and the kill must come between two
      writes of small files. Found by the work on the pull request that
      says why a folder that the user ordered waits, 2026-12-11.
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
- [ ] E-139 Pair a cloud move into a new cloud folder in a `push-only`
      scan. A `push-only` scan removes a folder that only the cloud
      holds as a whole, and does not look into it. When the cloud moved
      a synced folder into a new folder while no daemon ran, the scan
      removes the new folder with what it holds, and sends the folder
      of this device again. Nothing is lost: the provider keeps the
      cloud copy in its trash, and this device keeps its files. The
      cost is a second upload of each file. Idea from the review of
      the scan that holds names for a second look, 2026-12-06.
- [ ] E-148 Know a folder on this device by the identity that its
      volume gives it. When the cloud renames a synced folder, the
      folder at the old path on this device is the synced one when one
      of its first 16 indexed files is still at its place. Those files
      often lie in the first subfolder in path order, so a removal or
      a rename of that subfolder here makes the device work file by
      file: a removal can come back, or the folder can end as two. A
      folder under which the index holds no file takes the cloud's
      name, also one made new here. The full answer is the device and
      the inode of the folder, kept with its index row and compared at
      the rename. Idea from the review of the cloud folder rename,
      2026-12-06.
- [ ] E-149 Give no place in the Google Drive cache under a folder
      name that another object took. The cache keeps the paths under
      a folder by name. When the cloud renames a folder and another
      object then takes its old name (a save of this device under
      that name makes a new folder), an entry for a file under the
      renamed folder reads at its old path until the walk of the
      folder sets it right. A place that a look kept two folders or
      more below the renamed one stays the same way: the look forgets
      the folder between, so it cannot judge the place. Nothing is
      lost: a download through that path finds nothing, and the entry
      of the folder makes the engine walk it. Two ways: keep the
      folder above each object in the cache, so that a place holds
      only while its chain does, or forget the cache under a path when
      a new object takes it. Found by the review of the cloud folder
      rename, 2026-12-06. The review of the kept place found more
      cases of the same kind, 2026-12-07. A place that a look kept,
      that another object then took, and that this object left
      again, is the place of the first object again: two objects
      have one place, and the second move from it goes file by file,
      because the index holds another id there. A look keeps the
      place of an object in a folder that the cache does not know.
      When the cache forgot that folder first (the same look found it
      in the trash, or its entry came first while another object held
      its path), no entry ends the place.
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
- [ ] E-147 An answer to a conflict that is killed between its two
      renames, on a volume with no exchange and while a daemon runs,
      leaves the name empty. The watcher can then send the cloud file
      to the trash of the provider. About a minute later the daemon
      opens the question again and walks its folder, which puts the
      set-aside file back at its name and uploads it again. Nothing is
      lost. APFS and ext4 have the exchange, so the answer there never
      leaves the name empty. Found by the review of the pull request
      that keeps a name from being empty while both versions are
      kept, 2026-12-06.
- [ ] E-151 Keep a record of each trash folder that this install
      made on another volume, so the purge and `vapor trash` reach it
      after its profile left `vapor.json`. Today they find the trash
      folder of a volume through the local folders of the profiles,
      so a profile that left `vapor.json`, on a volume that no other
      profile uses, keeps its entries there past the retention until
      the user removes the folder by hand. The idea: one small file
      under `state/` for each such folder. Idea from the scope of the
      trash folder of a volume for each install, 2026-12-07.
- [ ] E-153 A folder that the cloud removed can stay on this device
      with one file of Vapor in it. On a volume with no extended
      attributes, a download keeps the tag of a file in a side file
      next to it, `<name>.vapor-meta.json`. When another program moves
      the file, the side file stays behind. When the cloud then
      removes the folder, the folder stays on this device with only
      that side file in it: a removal on this device keeps a folder
      that holds a file with no index row. The removal reads a folder
      in the order of its volume, so the side file of a synced file
      that comes before the file keeps the folder too, and the folder
      stays empty when the file goes with its side file. The fix: the
      device gets the rule that a cloud folder has, and a side file of
      Vapor is no content of the user: it goes with its file or with
      its folder. On Windows, extended attributes on NTFS remove the
      cause. Found by a read of the side files that a cloud folder
      keeps, 2026-12-07.
- [ ] E-155 On Google Drive, a compared deletion whose answer was
      lost opens no question for the files that do not sync; the next
      removal asks. A poll ends the lost comparison and can put the
      folder back with a Google Docs file or a shortcut in it, and a
      poll has no way to ask the user. A warning says so, and the
      folder and its files stay in the cloud. The idea: a channel from
      the end of a deletion check to a question. Found by the review
      of the pull request that keeps a removed folder in the cloud for
      files that do not sync, 2026-12-07.
- [ ] E-156 A move of a cloud folder names the folder by its path.
      Another folder that takes the path between the check and the
      move is the one that moves. A move by the id of the folder
      closes this, and that is a change of the `Provider` trait. Found
      by the review of the pull request that checks the id before an
      owed cloud move, 2026-12-07.
- [ ] E-157 Two folders of one name in one folder of Google Drive
      leave two compares to the next whole-scope walk. Nothing is
      removed in either case.
      - When the provider trusted the old path, or a request failed,
        the walk of a new folder in the second folder can follow a
        rename of the first one in the same page. That walk lists a
        place in the renamed folder.
      - When the first folder leaves the name, the second one takes
        the name and gets no walk: no entry of the feed names it.

      A fix needs the provider to say which object a walk is under,
      or to look at the old path before it sends a move. Found by the
      review of the pull request that walks the folder that the cloud
      names, 2026-12-07.
- [ ] E-158 A cause that stays, and that only the read of the changes
      meets (the cloud folder answers, the changes call is refused),
      shows nothing in `vapor status`; the log has one WARNING. The
      status reason could name it. Found by the work on the pull
      request that shows a lasting cloud cause as an error,
      2026-12-07.
- [ ] E-159 The waits for a move that the changes feed has not
      reported do not check that a read of the feed answered: the
      wait of an upload whose cloud object is not under the old name,
      and the wait of a folder move whose cloud folder is not there.
      A read that fails in a wait leaves the next look without what
      the feed said, and the move becomes file-by-file work. That
      costs transfers and loses no data. The second look at the files
      of a folder already waits for an answered read. Found by the
      review of the pull request that keeps renames as moves after
      edits and behind slow uploads, 2026-12-07.
- [ ] E-162 Keep the name of this install's trash folders on another
      disk in a file under `state/`, made from the `deviceId` at the
      first use, so that a later change of `deviceId` does not leave
      the folders behind. Today the name follows `deviceId`: after a
      change, the trash of the old id on another disk and its
      comparing area in a cloud folder on a disk stay, and nothing
      lists or purges them. `vapor config set deviceId` says so. Found
      by the review of the pull request that gives each install its
      own trash folder on another disk, 2026-12-07.
- [ ] E-163 Let two users of one device each keep a trash folder on
      one disk. `<volume root>/.vapor` and `volume-trash` are made for
      their maker only, so the second user gets no folder there, and
      what Vapor removes for that user is copied to the trash of the
      runtime directory. The idea: give the two shared folders a mode
      that lets each user make a folder and keeps it closed to the
      others, as a temporary directory does. Found by the review of
      the pull request that gives each install its own trash folder on
      another disk, 2026-12-07.
- [ ] P-75 The list of synced files survives a restart of the daemon.
      The list is in memory, so it is empty after a restart, and a file
      that is the same on both sides gives no row at the start scan.
      The sync index has `updated_at_ms` for each file, so a later stage
      could fill the list at the start, with no direction and no
      removals.
- [ ] P-80 Keep the timeline cut for memory while any profile needs
      it. The cut is one flag that each profile sets from its own
      share of memory (on over the share, off under half of it), so
      two profiles whose shares are more than twice apart can cut and
      restore every list in turn, and each cut drops rows. Found by the
      report on the pull request that gives each synced file a row,
      2026-12-13.
- [ ] P-82 Show the shared drives in the folder list of Google Drive.
      The list shows My Drive only, so a folder of a shared drive
      cannot be chosen as the cloud folder of a profile, and the
      provider syncs My Drive only. Found while the folder list was
      built, 2026-12-13.
- [ ] P-83 Mark in `vapor ignored` each hidden file that this device
      sent to the cloud before a rule hid it, from the row that the
      sync index keeps for the file, so that the user sees which
      hidden files have a copy in the cloud and can remove it there.
      Vapor never removes such a copy on the word of a rule
      (`docs/product/ignore-rules.md`). Found by the fix that makes a
      file wait for the ignore rules of its folder, 2026-12-13.
- [ ] P-86 The `--json` commands that ask the daemon say with an exit
      code that the daemon does not run, so that a surface can tell a
      stopped daemon from a fault. Today each failure exits 1, so the
      Mac app logs a WARNING when the daemon stops during a read of the
      Diagnostics pane. Found by the review of the pull request that
      builds the Diagnostics pane, 2026-12-14.
- [ ] P-88 The CLI and the daemon ask the capability of a provider,
      and not its kind, whether the cloud folder is on this device.
      Today seven places compare the provider with `filesystem`: the
      checks of the two folders in `core/cli` (`profiles.rs`,
      `browse.rs`, `folders.rs`), and the guard against an overlap of
      the two roots in the daemon (`core/daemon/src/profiles.rs`,
      `multi_runtime.rs`). `ProviderCapabilities::cloud_on_device`
      gives the answer. The next provider with a cloud folder on the
      device takes it. Found while the setup of the Mac app was built,
      2026-12-14.
- [ ] P-89 In `pull-only`, compare a file larger than one hash step
      (8 MiB) before the download that a local event asks for, when the
      file has the size of its index row and a new time. Today a worker
      reads such a file up to that size only, so a larger one downloads
      in full, also when its bytes are the ones of the cloud. The idea:
      hash it in the streaming hash stage of uploads, which reads any
      size. Found by the fix that compares a file before such a
      download, 2026-12-14.
- [ ] P-93 Let the settings store of `core/lifecycle` put back an
      absent `autoLaunch` key. To turn start at login off, `vapor`
      first writes the value that it read, to test that `vapor.json`
      can be written, and that value is `true` when the key is absent.
      When the removal of the jobs then fails, `autoLaunch: true`
      stays in the file. It has the effect of no key, so nothing
      behaves in another way. The fix is a store call that removes the
      key. Found in the review of the setup of the Mac app, 2026-12-14.
- [ ] P-101 Close three gaps of the Linux service
      (`core/platform/src/service/linux.rs`), which no surface ships
      yet. `vapor service status` says that the service runs while
      systemd waits to start it again after an end, which is up to 5
      seconds. A line break in a path or in a value breaks the unit
      file. No case of the contract has a path with a `%` or a `$` in
      it. Done when the status names the wait, the unit file refuses or
      escapes a line break, and the contract has both paths. Added
      2026-12-23.
- [ ] P-102 Run the e2e scenarios with a plain disk on Linux too. S96
      and others ask for a macOS disk image (`Need::DiskImage`), and a
      loop device (`Need::Disk`) is enough where the scenario does not
      test a filesystem that only macOS makes. Done when each scenario
      with a disk runs in the Ubuntu job or says why it cannot. Added
      2026-12-23.
- [ ] P-103 Cut the work for a disk that leaves or comes back inside a
      sync folder into slices. The first scan that sees it marks all the
      index rows under the disk in one statement. With more than 100 000
      rows that took 0.4 to 0.8 seconds of one tick, measured in one run
      of the change that built it. Done when the marks are made in
      slices, as the other scans work, and a test counts the rows of one
      tick. Added 2026-12-23.
- [ ] P-106 Look into the folder at a `reattach`. When the user attaches
      another folder to a mirror, and nothing in it syncs, the question
      about the mirror does not say so. The first yes only gives it that
      text, so the user answers two times. The idea: the worker that
      adopts the folder for the answer looks into it, as at a first
      contact, and the question gives the reason at once. The answers for
      the cloud root and for the local root carry no look today
      (`CloudRootOutcome::Answered`, `LocalRootTask::Reattach`). Found
      while the yes to a mirror got its table
      (`docs/architecture/sync-modes.md` §Safety), 2026-12-23.
- [ ] P-107 End a secret program with the look that started it. A look
      into the cloud from a command runs `vapord cloud` and stops it after
      10 or 60 seconds. A program that `VAPOR_SECRETS_COMMAND` names, and
      that waits for a person, stays until the person answers or closes
      it; nobody reads its answer then. A fix must keep that a program
      which asks on the terminal still gets its answer: the time limit of
      the daemon (`limit_secret_commands`) puts the program into a process
      group of its own, and a terminal stops a program in the background
      that reads from it. Its 30 seconds are also longer than the shorter
      look. This is from reading the code, not from a test, 2026-12-24.
- [ ] P-108 Prove that a cloud folder on a disk was there during a whole
      look for what a stopped deletion took out. The look checks the
      marker of the folder before it sweeps and after it lists what is
      left. A disk that leaves and is back between the two, within a few
      system calls, reads as a folder with nothing in it: the note of
      the folder ends, and nobody looks there again. The file stays in
      `.vapor/cloud-trash/comparing` of that folder. The idea: an open
      handle of the folder from the first check to the last one. Done
      when a test in which the disk leaves between the two keeps the
      note. Found by the review of the pull request that makes the look
      come again. From reading the code, 2026-12-24.
- [ ] P-310 (core) Read a flood of removals in the feed of Google Drive
      faster. A user who empties a large trash of Google Drive gives Vapor
      one entry for each object. On 2026-12-26 904 of them came on 26 polls
      in 118 s, at most 50 on a page, although Vapor asks for up to 256.
      With more left to read, the next page came after 1.25 s. By that rate
      10 000 objects take about 4 minutes and 100 000 about 40. In that time
      a change that the user makes in the cloud waits behind the entries
      before it. Nothing is lost, and an entry costs no request of its own.
      The idea: a shorter pause between two full pages. From the log of one
      run, 2026-12-26.
- [ ] P-354 (speed) Keep each id of Google Drive one time in memory. The
      provider has a map from the path to the id and one from the id to
      the path, and both hold the two texts: about 450 bytes for each file
      and folder. Counted with a fake server on 2026-12-29: 65 MiB for
      120 000 files in 27 000 folders. With the rest of the daemon, the
      memory budget ends at about 600 000 files, which is a calculation
      and no measurement.
- [ ] P-367 (speed) Read the list of the mounted disks less often with a
      cloud folder on a disk. The provider reads it again before each of
      its steps, so that it never works on another disk
      (`mounts_inside` in `core/providers/src/filesystem/mod.rs`).
      On Linux that is a file which the kernel writes anew at each read.
      A sync of 10 000 files of 1 KB on a Linux machine, 2026-12-30: 21
      percent of all the work of the daemon went into this list. For each
      file it made 99 `statx` calls, 91 `readlink` calls, 66 reads, and 15
      opens. The idea: the kernel marks an open copy of the list when a
      mount comes or leaves, and the watcher waits for that already. A Mac
      was not measured. The provider for Google Drive has no such list.
- [ ] P-377 (fault) Keep the bandwidth ceiling for files that go in one
      step. An upload to Google Drive of 5 MB or less is one request, and so
      is a download from there of 8 MiB or less. To and from a cloud folder,
      a file of 8 MiB or less goes in one step. That step also ends the
      transfer: its time holds the answer of Google Drive, or the write to
      the disk. So its rate is only a lower bound of the link. After a start
      the daemon takes the speed of the network interface as the number,
      often 1 Gbit/s, and it drops each lower bound below that
      (`record_step` in `core/daemon/src/bandwidth.rs`). When only such
      files go, no other number ever comes. A quarter of 1 Gbit/s is no
      limit on most links: in a model of the rules, photos of 2 to 5 MB took
      97 percent of a link of 2.5 MB each second. A larger file ends it, but
      not at once: a small one can take the check before it, and with one
      large file in 20 or 100 photos the number came after 2 to 12 minutes.
      Nothing is lost. Possible rules, each with its price: (1) the first
      lower bound of 128 KiB or more is the number until a better one comes.
      Files of 200 KB then go far too slowly, because most of their time is
      the answer. (2) What all steps next to each other move in a second or
      two is the number, whatever their size. It holds the ceiling, and
      small files go at a share of their own speed. (3) Take the time of the
      answer out of the rate: a request that carries no content shows it.
      Done when photos alone keep to the ceiling after a start, and files of
      200 KB are not slower than the ceiling asks. 2026-12-30.
- [ ] P-397 (speed) Count a phase of refusals of Google Drive as one moment.
      After its first refusal Google refuses nearly every upload for 1 to 4
      seconds, until it gives new quota, and then it takes them all. An
      upload that begins in this phase is refused too and counts as the next
      moment today. So one phase can halve the lanes of small work two or
      three times, down to the slots, and a pause of 15 seconds and more can
      follow. That was so in 1 of 11 phases of the measured first syncs. The
      first upload that Google takes again is the sign that the phase is
      over: only a refusal after it would be another moment. Until then few
      requests should go, and a cloud that refuses for long still needs the
      pause. An estimate from the measured runs: 2 to 3 % less time for a
      first sync of small files. Done when a phase of 4 seconds halves the
      lanes one time and starts no pause, and a cloud that refuses for a
      minute gets no more requests than today. 2026-12-30.
- [ ] P-400 (speed) Measure what thousands of small refs of coding agents cost. Such tools keep
      checkpoints as refs in a repository (`refs/t3/`, `refs/conductor-*/`), one small file
      each, and they sync like every other ref. When the old ones go, or when `git pack-refs`
      takes them into one file, Vapor scans `.git/refs`. Nobody measured it. First measure the
      time and the processor time of a scan with 10,000 such refs in one repository, and of the
      same scan without them, with a cloud folder on a disk and with Google Drive, and count the
      requests. No ignore rule is the answer: when the refs are hidden and their objects sync,
      a `git gc` on another device removes the objects, and Vapor carries that here. Done when
      the figures are in the task, and it says whether anything has to change. 2026-12-30.
- [ ] P-401 (improvement) Cut the lists of the daemon that grow and that nothing cuts. A look at
      every list of the daemon, the providers, and the platform layer found seven places. With
      Google Drive: the files it named one time in the log (`reported_duplicates`), the files
      that Drive did not let this device remove (`refused` in `gdrive/twins.rs`), and the names
      of which Drive kept a file that the user chose to remove (`twins_kept_by_the_cloud`). With
      each cloud: the names that collide here (`reported_collisions`), and the git branches whose
      commit did not come (`refs_with_no_commit`, `refs_that_stayed`). With a cloud folder on a
      disk: the names that cannot sync (`reported_names`) and the folders that the feed knows
      (`FolderPrints`). They grow
      with rare events, and never with each event. Estimated, not measured: under 0.3 MB for
      each in a week of heavy use, and at most 8.6 MB for `FolderPrints`, which stops at 200,000
      folders. A restart empties them all. Three of them hold back a line of the log that would
      come again at each scan or report, so an entry goes when its file is gone, and not after a
      time. A branch goes from its list when it is deleted, and not before its commit can come.
      Done when a test for each place fills it, takes the files away, and finds nothing of them
      in the list. 2026-12-30.
- [ ] P-402 (speed) Pass no old object of a repository one by one. While a branch waits, the
      query that puts off the waiting work of its repository leaves out what was queued before
      the longest wait. The index of these rows (`idx_queue_intents_repository`) has the path
      before that time, so SQLite passes each such row, with 7 steps for each: 35,322 steps with
      5,000 old objects, and about 210,000 by calculation with 30,000. The look for a branch
      that waited for long passes each newer object the same way. It is some milliseconds, by
      estimate and not measured, and only while thousands of objects wait for long, as in the
      first sync of a large repository. Nothing waits longer or is lost. The way out is an
      index with the time before the path. The daemon makes a missing index when it opens the
      state database, so a new one needs no new schema. Done when a wait takes the same number
      of steps with 300 and with 5,000 old objects in
      `thousands_of_objects_on_their_way_make_no_wait_slow`. 2026-12-30.
