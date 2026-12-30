# Specs

One file per designed feature. A spec records what the project owner
asked for, the facts the design started from, and every decision made
on the way, numbered D1, D2, and so on. It is how a later session
learns why Vapor works the way it does.

## How to use this group

- **Changing something that is already built?** Read the specs that
  cover it first. A change that contradicts a recorded decision is a
  question for the owner, not an edit (`AGENTS.md` §1.2).
- **Designing a feature?** Follow the `vapor-design` skill. It holds
  the question format, the spec template, and the rules for recording
  a decision.
- **Looking for how the system works now?** Go to
  `docs/architecture/README.md`. A spec records decisions and their
  reasons. It is not rewritten to follow the code.

## How specs relate to the other groups

- `docs/plans/` holds the scope and the non-goals of each surface.
- `docs/tasks/` holds what is next and in which order.
- `docs/specs/` holds the decisions of one feature and the reasons
  behind them.
- `docs/architecture/` describes the system as built. It must make
  sense to a reader who has never seen a spec, so decision numbers
  stay out of it and out of code comments (`AGENTS.md` §8.9).

## File convention

- Name: `YYYY-MM-DD-<slug>.md`, dated the day the design starts, with a
  short kebab-case slug.
- Status line: `designing`, `agreed`, or `implemented YYYY-MM-DD`. The
  design sets `agreed` when the owner says to start, and the change
  that builds the feature sets `implemented`.
- Decisions are never rewritten. A later decision replaces an earlier
  one by number ("D9 replaces D4"), and the earlier one is marked. A
  change to a shipped feature is a new round in the same spec.
- Specs are public, like the rest of the repository
  (`AGENTS.md` §6.1).

## Documents

Each spec gets a row here in the change that adds it. The status lives
in the spec file only. A decision made before 2026-11-14 gets a spec
when its area is next changed; there is no backfill.

| Spec | What it decides |
|---|---|
| `2026-12-29-the-first-sync-ends-soon.md` | How a first sync gets through the night and does not wait for the person at the device: when Vapor keeps the device awake, what ends that, and which limits hold for a first sync. |
| `2026-12-29-git-repositories.md` | How a git repository stays whole while it syncs: what goes first, that Vapor writes nothing into a `.git` while git works there, which of two states is the later one, one question when two devices worked in one repository, and which version keeps the name at a first contact |
| `2026-12-29-message-from-the-daemon.md` | How the app learns of a change at once: what the daemon counts as a change, how often it says so, what the app reads then, and why the 30-second timer stays. |
| `2026-12-29-names-and-twins.md` | What Vapor does with a name that one side cannot hold, with two files or folders of one name in Google Drive, and with two names that differ only in capitals: the new names, one question for a folder, and what goes with no question. |
| `2026-12-29-numbers-of-a-long-sync.md` | What the numbers of a sync count (files done, files in all, bytes and time left), when they claim no total, when they say that nothing moves, and when a first sync is over. |
| `2026-12-29-updates-keep-state.md` | That Vapor has real users from `1.0.0-alpha.2` on, and that an update keeps their files, their settings, and their sync state: what the rule covers, the oldest version to update from, and what each release proves. |
| `2026-12-27-fast-tests.md` | How a change gets fast from a commit to a release, with the same tests and with no load on the Mac of a contributor: a commit checks and compiles and runs no test, no full local run comes before a pull request, each version is tested one time, the tag comes last, the app tests go to throwaway Macs after a trial, the Google Drive tests stay off GitHub, and a check looks for private words before each upload. Holds the measured times. |
| `2026-12-26-mac-app-redesign.md` | How the Mac app looks and which words it uses: a page as a rounded panel on one surface, the places Home, Review, Activity, Analytics, Trash, and Settings, tiles with a look of glass on one grid, matte greys with the brand colour as the only accent, filled icons of the Phosphor set, a switcher with an orb for each profile, a small window in place of the menu of the menu bar, "Main" as the shown name of the first profile, and a short sentence of the app for each state and each question. |
| `2026-12-25-statistics.md` | What the statistics of Vapor count and how they are kept: the six answers of the page, the ranges, where the time of a file begins and its six parts, one file with numbers only, one verdict with its rules in a fixed order, the text and the file to share, and that two rules wait for the first real week before they may judge. |
| `2026-11-29-mac-app-ux.md` | How each flow of the Mac app behaves: one profile switcher with no entry for all profiles, the states that the app shows and which one is the worst, one button for a sign-in, and when the app notifies. Also what is built of it and which points wait for the owner. |
| `2026-11-26-core-runtime-round-three.md` | The third round on the core and the CLI. The first build, with no design round: a wait of the planner has its own count, a scan that the user asks for holds no other work, and `vapor profiles set`. The decisions D1 to D7 of design round 1 and what they built: a disk mounted inside a sync folder syncs in no direction, a changed profile starts again with no restart, a start after a stop in order holds nothing behind its scan, two Drive profiles with nested cloud folders, the trash of a cloud folder on a disk, and `vapor run` as `vapord`. D8 and what it built: a cloud folder path that the user sets, and that names no folder, is made with no question. Also the choices that wait for the owner, and what the review of the pull request found. |
| `2026-11-29-core-cli-round-four.md` | The fourth round on the core and the CLI. What a profile drops when its local folder changes and at every answer about a sync root, that Vapor never makes the folder that a mirror copies from, and that an edit of `vapor.json` follows the rule of a command. Also the top-level `provider` and `syncMode` after the first profile moves into the list, the `userActivity` key, the trash that makes room on a full volume, where a late copy of a replaced Drive version goes, the `ServiceInstaller` contract in a guest, fuzz targets in the perf gate, folders of the `filesystem` provider paired by inode, the one effect of a disk that is almost full, the heavy-user workloads as one command, and the Internet for a Tier VM guest. |
| `2026-11-26-coordinator-threads.md` | How several agents build Vapor at the same time in T3 Code: one coordinator thread that starts one worker thread for each stage, the owner's personal providers only, Claude to implement with Gemini when the usage is out, and a review by the model family that did not write the change. Also that the owner approves a plan one time before a worker starts, the thinking level of a worker and a reviewer, that a review is sized to the change and runs again only after large changes, and that a CI job runs only what a change touches. Round 6: the rules that keep a stage short. A pull request opens after one green local run, the long runs start after it opens, a stage builds on the checked head of a pull request that it needs, nothing runs again after a rebase with no conflict, one reviewer, a finding outside the changed functions as a small pull request right after, and a limit on the stages that are open. Round 7: a Gemini Neon reviewer runs at `high`. Round 8: an agent uses the provider instances that the owner enabled, and the name of an instance decides nothing. Round 9: a fix on code that deletes, moves, or overwrites files gets a short review of its own. |
| `2026-11-21-isolated-macos-e2e.md` | Tier VM, the tier in which an agent tests the Mac app and the install as a user does: in a macOS virtual machine made with Tart, on the newest macOS that Tart has an image for, so that the contributor's Mac holds nothing from a test. It tests the unchanged installer, an agent acts on the app through accessibility, a scenario gets a fresh guest or a shared one by what it tests, and the owner judges the look from screenshots. Holds the measured results of the spike. |
| `2026-11-21-vapor-init.md` | `vapor init`, the one command for the first run from a terminal: its steps and their order, that it is the same onboarding as the apps', start at login and lingering asked with the answer yes by default, a later run that does only what is left, and flags for a run with no terminal. |
| `2026-11-21-platform-release-assets.md` | What a release holds on each platform: one install package that holds the app, the CLI, and the daemon, no standalone CLI, asset names that say the platform and the architecture, `vapor` on the `PATH` at install time, one update for all three, a `.pkg` on macOS, a `.deb` and an `.rpm` on Linux that install on a server with no desktop, and no update check for now. Round 4: a release goes through a pull request. The release commit goes on a branch of its own, the gate tests that commit, a step of the script tags the commit of the merge, and release preflight checks that the tag is on the release commit. |
| `2026-11-25-cloud-folder-rename.md` | That a folder or a file renamed or moved in the cloud is one rename on the device, that the Drive ids go into the sync index for it, whose name stays when both sides renamed (this device's in `two-way` and `push-only`, the cloud's in `pull-only`, with no time compared), and when a leftover folder may be removed. |
| `2026-11-24-mass-delete-guard-removal.md` | That the mass-delete guard and the `safeguards` settings are gone, why a count of deletions could not be tuned, what still protects a file, and the two gaps that are now tasks. |
| `2026-11-24-core-cli-strengthening.md` | What the second round on the core and the CLI built with no design round, the choices it made that wait for the owner (which changes of `vapor.json` need no restart, the lane of small transfers, one transaction for each tick, how long a sign-in waits, what a locked keychain means, the proxy), the first design round, whose answers are in the two specs above, and round 2: one version of the Drive API for every request, and a check after a Drive overwrite that outlives a stop of the daemon. |
| `2026-11-23-core-runtime-completion.md` | What the completion of the core runtime built with no design round, and the choices it made that wait for the owner: the name of a version that a second upload replaced, the durability of a transferred file, when an intent counts as blocked, the times of a burst and of the debounce, how often the cloud is asked, a file and a folder under one name, the sign-in on a build with no Developer ID, and when the supervisor ends a daemon. |
| `2026-11-14-full-review.md` | What the full review of the repository changed: when a deletion propagates, how a change of spelling syncs, that a throttle state slows sync and does not stop it, measured CPU and bandwidth ceilings, no folder before the user chose, the one-way warning as a decision, no state migrations before GA, ignore-rule semantics, the redacted report, and the release rules. Also the choices that still wait for the owner, and that the work in the queue follows the mode of now after a change of mode. |
