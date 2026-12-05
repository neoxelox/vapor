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

A task list has two states:

- **TODO**: a task that must be done. It sits in the sections of its
  file, and it counts as open work.
- **BACKLOG**: an idea that may be done. It sits under `## Backlog` at
  the end of its file, in the same form as a task (a checkbox and an
  id). It never holds a release, a stage, or another task back, and
  it is not counted as open work.

A bug or an improvement that a change finds, and that is related to
that change, is fixed in that change and gets no task (`AGENTS.md`
§8).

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

### Before the next wave: follow-ups of the 2026-11-14 review

Status: open. The review (`docs/specs/2026-11-14-full-review.md`)
fixed what it found, and left a short list that is not built and a
list of choices that wait for the owner.

- Engine: `core.md` E-7, E-9. The owner put E-7 off: no shipping
  setup reaches it.
- Providers: `core.md` P-3, P-5. The owner decided P-5 for now
  (2026-11-29): the Google client stays in Testing. The verification
  path is decided again before other people use Vapor.
- Platform: `core.md` PL-1, a check in Finder that needs the owner.
- The open points of the spec: each one is a question with the choice
  the build made in the meantime.

None of them blocks the Mac app work.

### Before the next wave: findings of the heavy-user session, 2026-11-22

Status: open. The installed product was used hard in a Mac guest for
one session, and what it did wrong is in the task files. The owner
decides the order; this is the order by what a user loses.

- Speed: `core.md` E-31, P-9.
  The perf gate measures E-31 since 2026-11-29, so a slower build
  fails it. Its cases for Google Drive (P-9) join with the Drive leg,
  `core.md` TR-8.
- The rest: `core.md` E-44, P-12, P-14, P-15, P-16, P-17,
  CT-12, `macos.md` O-5, M3-20, M3-21.
- Left by the volume boundary of a sync root (2026-11-26): `core.md`
  E-57 (status does not name a folder that is left out).
- Left by the cloud side of that boundary (2026-11-29): `core.md`
  E-73 (a scan fails each second without end when the listing of one
  cloud folder keeps failing), E-74 (nothing asks for a scan when a
  disk leaves), E-75 (on Linux the look for a disk still walks the
  folder, for a btrfs subvolume), E-76 (a disk mounted between the
  look and the removal), C6-15 (the mounts of a Windows host), P-26
  (the staged file of an upload that a disk covered stays behind),
  P-27 (two small gaps of the provider next to a disk in the cloud
  folder).
- Left by the profile change with no restart (2026-11-29): `core.md`
  P-23 (the trash of a cloud folder on a disk holds its room), E-62
  (a profile is composed one time before two nested cloud folders are
  known).
- Left by the review of that pull request (2026-11-29): `core.md`
  P-24 (the purge
  of the trash of a cloud folder runs only with the changes poll),
  C6-14 (`vapor run` on Windows).
- Left by the change of a profile's folders (2026-11-29): `core.md`
  E-70 (another spelling of the adopted cloud folder path reads as
  another place), E-71 (a local root that is a link and gets another
  target), E-72 (failed intents keep the paths of a folder that the
  profile left), P-25 (two devices that make one new Google Drive
  folder at the same moment).
- Left by the checks of the cloud root and the answers about it
  (2026-11-29): `core.md` E-105 (a provider call that takes the root
  and never makes it).
- Left by the review of the reads of the local root on a worker
  (2026-12-05): `core.md` E-117 (an answer whose try fails can turn
  into a second question).
- Left by the Drive check for a replaced version (2026-11-29): what
  stays of `core.md` P-12.
- Left by the Drive check after a create (2026-11-29): `core.md`
  P-42 (a create whose record a kill lost is never checked), CT-15 (no daemon test can
  script the Drive provider). P-25 says what the check changed for
  two cloud root folders.
- Real providers in a guest: `macos.md` MT-6.
- Left by the queue for the two guest places of Tier VM (2026-11-29):
  `macos.md` MT-9 (work with the lock of the tier that has no time
  limit), MT-10 (the cause of Tart's internal error). Found while the
  pace of the daemon was measured in a guest: `core.md` E-92 (a
  throttle state with the reason of another state), E-93 (an upload
  that waited for room stayed queued; seen one time).
- Found by the CI and the review of the contract of the service
  installer (2026-11-30): `core.md` E-111 (a cloud root that is
  removed with everything in it can send a file of this device to the
  trash before the root counts as missing; it closes before the Mac
  app).
- Left by the slow writer into a cloud folder (2026-11-30): `core.md`
  E-108 (nothing says that a file waits for its writer).

### Before the next wave: findings of the perf gate, 2026-11-29

Status: open. The first runs of the latency suite found these, by
what a user loses:

- A daemon that crashes again soon after a restart: `cli.md` L1-17
  (the supervisor sees it up to 30 s later).
- Waits: `core.md` E-85 (the first save next to a storm, 25 s), P-37
  (a rename made in a cloud folder on a disk, 4 s for some
  starts of the daemon).
- Figures that gate nothing yet: `core.md` PT-8 (ten figures that a
  change to the feed of a cloud folder moved).
- Loads that the soak does not make: `core.md` TR-22 (a rewrite that
  keeps the size of a file during a storm, which left an edit out of
  the cloud until 2026-11-29), TR-23 (a folder that gets another
  name).

### Before the next wave: left open by the rename in one step, 2026-11-25

Status: open. A file or a folder that gets another name or place in
the cloud is one rename on the device
(`docs/specs/2026-11-25-cloud-folder-rename.md`). What the change found
and did not build, by what a user loses:

- A name that both sides changed and that can still end as two
  folders: `core.md` E-48 (this device also moved the entry), P-20
  (the `filesystem` provider, which has no ids).
- Renames that still cost more than one step: `core.md` P-21 (a
  folder that this device made, until a scan), P-15 and P-16 (the
  file-by-file path that stays).
- The rest: `core.md` E-50, E-52, E-53.

### Before the next wave: left open by the folder rename as one move, 2026-11-29

Status: open. A folder that this device renames or moves is one move
of the cloud folder (`docs/architecture/data-flow.md` §A name or a
place that this device changed). What the change found and did not
build, by what a user loses:

- A renamed folder that still goes file by file, with no transfer:
  `core.md` E-63 (it moved into another folder and a new file went
  first), E-64 (one of its first sixteen files changed or left), E-68
  (a second try in one run of the daemon).
- Files that are removed in the cloud and sent again: `core.md` E-66
  (the deletion of an old name waits 9 seconds for its upload).
- An index row that stays for a path that is gone: `core.md` E-67.
- A comparison that a folder id would save: `core.md` E-65.
- Found by its review, in older code: `core.md` E-87 (a local folder
  is removed on an answer of the cloud that is out of date), E-88 (a
  copy of a folder is paired on a volume that folds case).

### Before the next wave: left open by one writer with no conflict copy, 2026-11-29

Status: open. A save that follows an upload with no recorded outcome
goes over it, and a `push-only` mirror sends only what the cloud does
not hold (`docs/architecture/data-flow.md` §Conflict handling). What
the change found and did not build:

- A deletion that acts on an old read: `core.md` E-119 (a writer
  between the probe and the cloud deletion loses its version to the
  trash of the provider).
- A count that says too much: `core.md` E-95 (a mirror revert is
  counted for an upload that sends nothing).
- One writer that still gets a copy: `core.md` P-46 (a file changed
  after its hash was read).

### Wave 9: macOS app UX

Status: pending and unblocked.

- `macos.md` M3-2 … M3-19: the menubar state model, the diagnostics
  panel, the per-item "why stuck" view, the live timeline tab, the
  decisions pane (conflicts included), the trash pane, the root-state
  display, notifications, the ignored-paths view, the state before
  the first read of the daemon, late answers to an action, and the
  two controls for auto-launch.
- `macos.md` M4-1 … M4-5: profiles UX: create, rename, select, enable,
  disable, and delete flows; profile-scoped settings (including the
  per-profile `syncMode` selector and its one-way question); safe
  disconnect; multi-provider fan-out. The commands underneath are in
  place: `vapor profiles list|add|enable|disable|rename|set|remove`.

### Wave 9.5: First run and onboarding

Status: pending. The runtime and the CLI side landed: an unconfigured
install creates nothing, and `vapor init` takes it to a running sync
from a terminal, with the steps and the order that the app onboarding
takes.

- `macos.md` O-1 … O-4: the first-run flow: provider for the first
  profile, sign-in, roots, sync mode, start at login; the gate that
  opens it while the install is unconfigured; re-entry from Settings
  for a second profile; copy, logic tests, Tier VM scenarios, and
  the list of what the owner judges.

The project owner's decision behind it: most real installs will use
Google Drive, so a pair of filesystem folders created before anyone
chose is the wrong first impression.

### Wave 10: macOS distribution hardening

Status: pending. The installer is in place: `Vapor-macos-arm64.pkg`
holds the app, the daemon, and the CLI, and links `vapor` onto the
`PATH`.

- `macos.md` M5-1 … M5-5: signed + notarized end-to-end verification
  of the app and the installer on a clean macOS host every release
  cycle, entitlements drift check, LaunchAgent/login-item stability
  across upgrades (N-1 → N), rollback artifact preservation, and what
  a removal leaves behind.

### Wave 11: Headless and server use

Status: pending.

- The Docker and deployment recipes (`cli.md` L5-2, L5-3) are in the
  backlog.
- `cli.md` L1-8: the menu of cloud folders in `vapor init`, shared
  with the app onboarding (`macos.md` O-1).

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

- `core.md` C6-1 … C6-10, C6-12, C6-13, C6-15: Windows native impls for every trait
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
- `cli.md` L2-6: `vapor service install` round-trip automated on
  Linux CI (a `systemctl --user` session on the runner).
- `core.md` PL-3: the interface speed on Linux, the starting figure of
  the bandwidth ceiling.
- `core.md` C3-11 (Linux part): display-server idle, PSI.
- `core.md` PL-10: a check of the Secret Service store against a real
  locked keyring.
- `core.md` PL-11: a mount that the device number does not show (a
  bind mount), and a btrfs subvolume that it takes for one.
- `core.md` E-75: a btrfs subvolume that the list of mounts does not
  show, so the look for a disk still walks the folder on Linux.
- `core.md` CT-16: the contract of `ServiceInstaller` against a user
  systemd, in a container or a Linux guest.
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
that lands when its trigger comes: the Drive leg of the soak and the
first release gate with Google Drive (TR-8, TR-12), fuzz targets in the
Tier 2 gate (CT-9). The standing invariants that
every change must keep (crash and restart recovery, throttle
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
