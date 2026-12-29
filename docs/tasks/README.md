# Tasks

Execution checklists mapped to the plans in `docs/plans/`. This directory
serves two purposes:

1. **Per-surface task lists**: one file per deliverable surface, each
   tracking concrete items with `[ ] / [~] / [x]` status.
2. **Cross-surface roadmap**: this README is the orchestrator. It tells
   you **what should be done next**, which tasks block which, and how
   the waves line up.

If you only have time to read one doc before picking up work, read this
one.

## File convention

Tasks are flat and platform-named: one file per deliverable surface.

- `core.md`: portable Rust runtime tasks. The biggest file; everything
  that powers every app surface lives here.
- `macos.md`: macOS app surface tasks.
- `cli.md`: `vapor` CLI tasks.
- `windows.md`: placeholder (only created if `apps/windows` is started).
- `linux.md`: placeholder (only created if `apps/linux` is started).

Every file mirrors its plan in `docs/plans/<surface>.md`. Plans are
*intent*; these files track *execution*.

Status legend (used in every task file):

- `[ ]` pending
- `[~]` in progress
- `[x]` complete

A task list has three states:

- **TODO**: a task that must be done. It sits in the sections of its
  file, and it counts as open work.
- **AFTER THE FIRST RELEASE**: a task that will be done, and that does
  not hold the first release. It sits under `## After the first release`,
  before the backlog, and says what it is, why, and when it is done.
  Until that release, a new fault is a TODO only when it loses or mixes
  files, sends a hidden file to the cloud, or makes Vapor work without
  end. Any other fault, and each improvement of the performance that
  somebody finds, is saved here (owner, 2026-12-24).
  The word after the id says what kind of task it is: a `fault`, a `gap`
  (something is missing), `speed`, a `test`, a `decision` of the owner, or
  work for another `system`. What a user can notice comes first.
- **BACKLOG**: an idea that may be done. It sits under `## Backlog` at
  the end of its file, in the same form as a task (a checkbox and an
  id). It never holds a release, a stage, or another task back, and
  it is not counted as open work.

A bug or an improvement that a change finds, and that is related to
that change, is fixed in that change and gets no task (`AGENTS.md`
§8). That holds before the first release too.

## Scope and prioritization

**The focus is a very good, performant, and polished core runtime, CLI,
and macOS app.** Everything else is deferred or optional.

- **Primary path**: the core runtime (`core/*`), the `vapor` CLI
  running on macOS, and the macOS app: shipped, polished, and
  maintained. The portable foundation stays part of it: `core/*`
  builds and passes its tests on every OS in CI, and OS-specific code
  sits behind the `core/platform` traits.
- **Deferred / optional**: Windows and Linux app surfaces, the Windows
  platform implementations, and the Linux and Windows install
  packages. Work in
  this bucket starts only when the project owner decides to ship a
  non-macOS surface.

The task files hold open work only. What already landed is in
`CHANGELOG.md` and the git history, and the decisions behind it are in
`docs/specs/`.

## What is next

A wave is a coherent set of tasks across surfaces that lands together.
Within a wave, tasks can be worked in parallel unless a dependency is
called out. The runtime, the CLI, and the first Mac app are in place;
the waves below are what remains, in order.

### Now: what the first real sync found, 2026-12-28

Status: open. The first sync of a large real folder with Google Drive on
`1.0.0-alpha.2`. Nothing was lost. The tasks are in
`core.md` and `macos.md` under "From the first real sync".

The next version, `1.0.0-alpha.3`, is repairs, improvements, and a faster way
to develop and to release. Updates from inside Vapor (`core.md` P-345) come in
`1.0.0-alpha.4` (owner, 2026-12-29).

0. The tests, the pull requests, and the releases take too long: `core.md`
   TR-38. The owner decided its first round on 2026-12-29.
1. Before the next release: `core.md` P-341 (an update keeps everything).
   With the same weight: git repositories stay whole, on the device and in
   the cloud (P-346, its proof TR-39, and P-337, which holds this version).
   Then a sync that moves: P-331 (fewer questions to Google Drive for
   each file), P-332 (uploads that wait behind scans), P-340 (the numbers of
   a long sync), P-339 (the built-in ignore rules).
2. The first sync ends soon: `core.md` P-333 (no sleep), P-334 with
   `macos.md` M3-43 (higher limits), P-344, P-338.
3. Fewer and better questions: `core.md` P-335, P-336, P-342, `macos.md`
   M3-37.
4. The app: `macos.md` M3-32 to M3-36, M3-38 to M3-42, M3-44, M3-45.
5. For the owner to decide before a build: `core.md` P-337.
6. For the owner to do: `core.md` D-3, the review of the root `README.md`.

P-343 and P-348 are small and go with any of them.
P-345 is the main work of the version after.

### Before the next wave: follow-ups of the 2026-11-14 review

Status: open. The review (`docs/specs/2026-11-14-full-review.md`)
fixed what it found, and left a short list that is not built and a
list of choices that wait for the owner.

- Providers: `core.md` P-5. The owner decided P-5 for now
  (2026-11-29): the Google client stays in Testing. The verification
  path is decided again after the first release, before other people use
  Vapor.
- The open points of the spec: each one is a question with the choice
  the build made in the meantime.

None of them blocks the Mac app work.

### Before the next wave: findings of the heavy-user session, 2026-11-22

Status: open. The installed product was used hard in a Mac guest for
one session, and what it did wrong is in the task files. The owner
decides the order; this is the order by what a user loses.

- Left by the cloud side of the volume boundary of a sync root
  (2026-11-29): `core.md` C6-15 (the mounts of a Windows host).
- Left by the review of the profile change with no restart
  (2026-11-29): `core.md` C6-14 (`vapor run` on Windows).

### Wave 10: macOS distribution hardening

Status: pending. The installer is in place: `Vapor-macos-arm64.pkg`
holds the app, the daemon, and the CLI, and links `vapor` onto the
`PATH`. Every package build checks that no executable has an
entitlement, and every release checks that the published releases
still hold their installers.

- `macos.md` M5-1, M5-7: signed + notarized end-to-end verification of
  the app and the installer on a clean macOS host every release cycle,
  and what a signed build shows for the background items. Both wait for
  the Apple certificates and come after the first release.
  Tier VM `V143` checks the jobs and the login item across an update
  and a rollback (N-1 → N → N-1).
- `macos.md` MT-13: the owner's test by hand of what no guest can show.
  It comes last, when almost all of the other tasks of the app are
  done.

### Wave 11: Headless and server use

Status: pending.

- The Docker and deployment recipes (`cli.md` L5-2, L5-3) are in the
  backlog.

The CLI has no release of its own: it ships inside the installer of
each platform. After this wave, the primary deliverable is complete:
polished core + CLI + macOS app, in one installer.

## Deferred / optional: Windows and Linux (waves 12+)

**Start condition:** the project owner explicitly decides to ship a
non-macOS surface. Until then, these waves do not progress. Nothing in
the primary path is blocked by any of them.

Picking any of these up is a matter of filling in native
implementations behind a stable trait surface, not a rewrite.

### Wave 12: Windows platform implementations (optional)

- `core.md` C6-1 … C6-10, C6-12, C6-13, C6-15, C6-17: Windows native impls for every trait
  (ReadDirectoryChangesW, Task Scheduler, Credential Manager,
  power/thermal signals, `GetLastInputInfo`, NTFS ADS, console-ctrl),
  the Windows distribution trust chain doc, and the named-pipe IPC
  transport.
- `cli.md` L2-7: `vapor service install` round-trip automated on
  Windows CI.

### Wave 13: Linux as a shipping surface (optional)

The native traits are in: the daemon runs on Linux with inotify, a
systemd user unit, the freedesktop trash, `/proc` and `/sys` throttle
inputs, and a secret store that is either the `VAPOR_SECRETS_COMMAND`
shim or the desktop Secret Service. Left before Linux ships a surface:

- `core.md` C7-7: the Linux trust chain doc; then the
  `release-linux` environment's secrets (the environment itself exists,
  protected like `release-macos`).
- `cli.md` L2-6: the e2e scenario of the `vapor service` round-trip on
  Linux CI. The runner has a `systemctl --user` session, and the
  contract of the service runs in it.
- `core.md` PL-3: the interface speed on Linux, the starting figure of
  the bandwidth ceiling.
- `core.md` PL-10: a check of the Secret Service store against a real
  locked keyring.
- `core.md` PL-11: a mount that the device number does not show (a
  bind mount, whose unmount puts cloud files in the trash), and a
  btrfs subvolume that it takes for one.
- `core.md` PL-12: one message when the host has no inotify watch
  left, in place of a warning at each poll.
- `core.md` PL-13: the watches of a tree that arrives with a folder
  that may not be read in it.
- `core.md` PL-15: the idle time of the display server, and the
  pressure stall information of the kernel.
- `core.md` PL-16: the proxy of a Linux desktop, and a runner for
  its auto-configuration script.
- `core.md` TR-10: the rest of the Linux soak.

### Wave 14: Install packages for Linux and Windows (optional)

Depends on whichever of Waves 12, 13 has shipped. A platform ships
install packages that hold the app, the CLI, and the daemon; there is
no CLI download.

- `core.md` C7-10: the Linux `.deb` and `.rpm` for x64 and ARM64. They
  install on a server with no desktop, and they may ship before the
  Linux app window exists (Wave 16), with the CLI and the daemon only.
- `core.md` C6-11: the Windows installers for x64 and ARM64. They need
  the Windows app (Wave 15).

### Wave 15: `apps/windows` app shell (optional)

Only if the project owner decides to ship a Windows GUI. Creates
`docs/plans/windows.md` and `docs/tasks/windows.md` as new surfaces
with their own plan + task list; picks the UI tech (WinUI 3, WPF, or
Tauri, see `docs/plans/core.md §8`); the `release-windows` GitHub
Environment (already created and protected) loaded with EV cert secrets
and a `package` matrix entry in `release.yml` (`core.md` C6-11). The icon family is already
in place under `assets/windows/` (ICO, PNG, tray glyphs, the MSIX asset
set with its manifest fragment); see `assets/README.md`.

### Wave 16: `apps/linux` app shell (optional)

Only if the project owner decides to ship a Linux GUI. Creates
`docs/plans/linux.md` and `docs/tasks/linux.md` as new surfaces; picks
the UI tech (GTK4-rs, Qt, or Tauri); the `release-linux` GitHub
Environment (already created and protected) loaded with GPG key secrets;
the app window joins the `.deb` and the `.rpm` of Wave 14, as an
optional part that a server leaves out. Flatpak / Snap as demand
surfaces. The icon theme
tree, the desktop entry, and an icon install script are already in place
under `assets/linux/`; see `assets/README.md`.

## Runs continuously: tests, tools, operations

Not a wave. `core.md` "Tests and tools" holds work
that lands when its trigger comes. The Drive budgets from the daemon
of the release, and the first release gate with Google Drive (TR-8,
TR-12), come after the first prerelease: they need a faster link. The
standing invariants that every change must keep (crash and restart recovery, throttle
discipline, a light watcher callback, echo suppression, the conflict
policy, scope safety) are rules, not tasks: `AGENTS.md` §9.2 and §11
state them, and `docs/architecture/testing-strategy.md` says which
tier proves each one.

## How to pick up a task

1. Read `docs/plans/README.md` and the matching `docs/plans/<surface>.md`
   to understand intent, and the spec of the area under `docs/specs/`
   when one exists.
2. Consult the wave list above to see which waves are open and which
   tasks are unblocked.
3. Only touch Wave 12+ work if the project owner has explicitly
   opted into a non-macOS surface.
4. Move the task to `[~]` in its task file when you start. Remove it
   from the file in the change that completes it, with its
   `CHANGELOG.md` line.
5. Update this README when your work closes a wave or unblocks a new
   one.
