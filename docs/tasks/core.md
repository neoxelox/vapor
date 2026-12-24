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

- [ ] TR-8 Adopt the Drive budgets from three rounds on the daemon of
      the release. The budgets of the class `maintainer-mac-gdrive`
      came from a daemon before small files moved through Google Drive
      with fewer requests and before a rename in Google Drive came down
      as one rename, so they hold figures but not those of the release.
      The three rounds run again on `main` once the core and CLI work
      before the release is merged, on the maintainer's Mac with no
      other build or test on it, and `vapor-soak perf-adopt` replaces
      the class with them.
- [ ] TR-10 The rest of the Linux soak: a `tmpfs`-backed cloud volume
      for the disk-full fault (the only cell still macOS-only in
      `soak.yml`), cgroup CPU and memory limits, Linux budgets for
      `perf.yml`, and a run of the Google Drive soak mode on Linux,
      which has run on macOS only.
- [ ] TR-12 The Google Drive leg of the release gate has not run
      inside the gate yet. Its scenarios are there and ran by
      themselves (`./scripts/e2e.sh --provider gdrive`); the first
      release after 2026-11-29 runs `./scripts/release.sh` with the
      leg for real. The gate stops at its start when the sign-in of
      the test account is missing or over.

## After the first release

Tasks that will be done, and that do not hold the first release
(`README.md`).

- [ ] P-110 Remember between two looks at a removed cloud folder which of
      its folders hold only hidden files. Each round of a removal opens
      them all again today, so 10 000 of them are 10 000 requests in each
      round (`docs/architecture/data-flow.md`, "The list of a removed
      folder"). Nothing is lost and the removal ends. Done when a
      removal with 10 000 such folders opens each one time, also when a
      request fails between two rounds. 2026-12-24.
- [ ] P-114 Ask for the state of a path less often. Many of these
      questions protect files: they ask whether a path is still the one
      that the plan saw. A look right before an act stays where it is. A
      question that one step asks twice can be answered one time, when no
      more time passes between the look and the act than today.
      What was measured, for each operation of a `pull-only` mirror of
      many small files:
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
- [ ] P-115 Say in the status that a cloud folder stays in the cloud
      because of its name. Two cloud folders can have names that are one
      name on this device, such as `Photos` and `photos` on a Mac. The
      files of one come down, and the other one stays in the cloud
      (`docs/architecture/data-flow.md`). Only `vapor timeline` names it,
      and a restart empties the timeline. Done when `vapor status`, its
      `--json`, and the Diagnostics pane of the Mac app name each such
      folder and the one that has its name, also after a restart, until
      one of them gets another name. 2026-12-24.
- [ ] P-116 A budget of CPU and memory for each load of the soak. The
      one CPU budget, 5% of a core on average, was made for the `steady`
      load with about one operation each second. The `bulk` load makes
      about 20 each second, so its report says "over", and nobody can
      tell whether the daemon got slower. CPU seconds for 1 000
      operations compare such runs. The runners of GitHub have different
      processors, and one daemon differed by 28% between two of them, so
      a budget needs that room. Done when each cell of `soak.yml` has a
      budget for the CPU of 1 000 operations and for the highest memory,
      taken from three runs or more, and a run over one of them fails.
      2026-12-24.
- [ ] P-126 Linux: ask for one mount and not for the whole list, and end
      idle worker threads after a minute. What was measured in a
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
- [ ] P-128 With a used-up quota, take the oldest days of Vapor's trash in
      the cloud folder and try the upload again, as on a full volume. A
      quota of the user does not show in the free space of a volume, so
      the write is the first to find it. The upload waits then, and a
      file that the user deletes to make room still counts while it is
      in that trash. The status names the trash, and `vapor trash empty`
      gives the room (`docs/architecture/data-flow.md`). Done when a test
      with a quota error on the first write frees the oldest day and the
      upload ends. 2026-12-24.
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
      costs. It gates general availability of the Drive provider. Done
      when the owner chose one of the two, and people other than the
      owner can sign in for longer than 7 days, or the scope is the
      narrower one.
- [ ] P-73 `AppInstall` on Linux and on Windows
      (`core/platform/src/app_install`), so `vapor uninstall` removes a
      whole install there. Both answer `unsupported` today, because
      Vapor has no package on either, and the command removes one
      runtime directory that is not the default one. It is work of the
      packages (C7-10, C6-11), and it opens with a question: those
      systems remove a package with a tool of their own (`apt`, `dnf`,
      Installed apps), which leaves the jobs, the sign-ins, and
      `~/.vapor` of each account. Done when the native one keeps the
      contract of the trait on each system that ships a package.

## Backlog

Ideas that may be done: an entry here never holds work back, and it
is not counted as open work (`README.md`).

- [ ] P-62 Follow the kinds of proxy and the proxy sign-ins that the
      HTTP transport does not: an NTLM, Kerberos, or Digest sign-in; a
      password that the keychain holds; a SOCKS proxy; and a proxy that
      is itself reached over TLS. Today a request goes directly when its
      proxy is of such a kind, and a proxy that asks for such a sign-in
      refuses it (`docs/product/configuration.md`, Network).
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
