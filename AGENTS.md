# AGENTS.md

Operating rules for contributors, human and AI, working on `vapor`. This
file holds the durable rules: what the product is, where the boundaries
are, which invariants never move, and what "done" means. Step-by-step
procedures live in skills under `.agents/skills/` (index in §13); each
section below that used to spell out a procedure now points at its skill.

## 0) Start here

Reading order for a new session:

1. §1 to §6 of this file: intent, boundaries, invariants.
2. `docs/product/status-and-goals.md`, then `docs/architecture/README.md`
   and `docs/architecture/data-flow.md` for how the runtime works.
3. `docs/tasks/README.md` for what is next; the surface task file
   (`docs/tasks/{core,macos,cli}.md`) for the item you are touching;
   `docs/specs/` for the decisions behind the part you are changing.
4. The skill for the job (§13). `vapor-design` before building a
   feature; `vapor-validate` before every commit; `unslop` for every
   sentence you write.
5. `docs/development/runbook.md` for the scripts and the local loop.

Reports and replies to the project owner use Simplified Technical
English (§8.11). What an agent does without asking, and what waits for
the owner: §10.1.

## 1) Product intent and non-negotiables

- `vapor` is an invisible-first background sync product. The shipping surfaces today are the macOS app and the `vapor` CLI; Windows and Linux apps follow and consume the same portable Rust runtime.
- A user installs one thing and updates one thing. Each platform ships install packages that hold the app, the `vapor` CLI, and the `vapord` daemon, and the installer puts `vapor` on the `PATH`. Vapor ships no standalone CLI and no standalone runtime (owner, 2026-11-21; `docs/specs/2026-11-21-platform-release-assets.md`).
- The Rust core (`core/*`) is the single portable runtime that powers every surface. Apps under `apps/*` and the `vapor` CLI are UI + OS-integration shims over that runtime; no business logic lives in them.
- Platform-specific code is allowed and encouraged inside `core/platform` when it unlocks native performance; the engine consumes traits, not OS APIs directly.
- Primary priority is user device impact, not strict real-time sync.
- Vapor sync scope is a user-selected local directory replicated bidirectionally with a user-selected cloud directory.
- Vapor is not a full-device backup product and must never broaden scope beyond configured sync roots.
- A profile exists only when the user set its two roots. With no usable configuration (no `vapor.json`, a file that does not parse, no valid profile) the daemon stays up, syncs nothing, and creates no folder (owner, 2026-11-14).
- On a profile's first contact with its sync roots, Vapor creates the local root on-device, ensures the cloud root exists provider-side, and adopts both (`docs/architecture/data-flow.md` §Root identity). After that a missing root is waited for and never re-created on Vapor's own, and a root that is present without the adopted identity is put to the user as a decision, except where two devices made the same new cloud root at the same moment and the device of the later folder merges it into the first one (owner, 2026-12-06); neither is ever mirrored as deletions. A local folder that takes no marker, and that nothing else tells from another one, holds its profile until it takes the marker one time (owner, 2026-12-23).
- Vapor never makes the folder that a mirror copies from, at a first contact or later: the local folder of a `push-only` profile and the cloud folder of a `pull-only` one. An empty one would empty the other side. The profile waits and asks, as for a root that is missing. The setup refuses such a path before the start (owner, 2026-12-23). The confirmation of a mirror is for the folder that was there when the user gave it, with a file that syncs in it. When that same folder comes back, the mirror runs with no question. At the first contact with another folder, or with one that is empty or in which nothing syncs, the mirror asks one more time (owner, 2026-12-23), with one exception: when the question that the user confirmed said that nothing in the folder syncs, that yes is enough for that same folder, also when it is still empty then (owner, 2026-12-26).
- A cloud folder path that the user sets for a profile later, and that names no folder, is a first contact too: Vapor makes the folder, adopts it, and fills it from the device, with no question about the folder and no deletion on either side. A path that names a folder that exists asks, as a replaced root does. A `pull-only` profile makes no such folder: it waits and asks, as for a root that is missing. A one-way profile still asks for its confirmation, because another pair of roots is another mirror (§4). A command and an edit of `vapor.json` follow the same rule (owner, 2026-11-29).
- Every answer to a question about a sync root starts the profile from an empty sync index: the index describes the folders that the profile had, and with no index row nothing is deleted on either side. A profile whose local folder is at another path drops its queue too, at the moment the user answers; a path that is set back before the answer loses nothing (owner, 2026-11-29).
- Core guarantees:
  - Never lose intent state.
  - Recover safely after crash/restart.
  - Defer under pressure and converge eventually.
- Bidirectional behavior is in MVP for Google Drive and must be safety-first.
- Feature parity is mandatory for the invariants above on every OS that currently ships a surface. Autolaunch, crash-loop protection, durable queue, throttle discipline, secret storage, and resource budgets must be delivered via the matching `core/platform` trait implementation; "skip it on the shipping OS" is never acceptable. An OS that is not yet a shipping surface (currently Windows; Linux has its native implementations but no app or release lane yet) may have `unimplemented!()` stubs behind the trait, provided the engine continues to compile on that OS so the door stays open.

## 1.1) Project maturity and compatibility policy

- Vapor is pre-GA, and it has real users: from `1.0.0-alpha.2` on, people sync real files with it. "There are no users yet" is no reason for anything any more (owner, 2026-12-29; `docs/specs/2026-12-29-updates-keep-state.md`).
- A user can install a newer version over an older one at any moment, also in the middle of a sync, and loses nothing: no file, no setting, no profile, no trash, no waiting work, and no sync index. An update never turns the next sync into a first contact, never makes a conflict copy or a deletion of its own, and needs no step by hand to keep what is there (owner, 2026-12-29). A prerelease with no signature still asks for one new sign-in to Google Drive, and the release notes say so.
- The rule covers everything that Vapor stores: `vapor.json`, each file under `state/`, the trash, the marker of a sync root, the tags and names that it writes in a cloud, the names of the secrets, and the launch labels. A change of one of them carries the old form over in the same change set, with a test that starts from what a published version wrote. The oldest version to update from is `1.0.0-alpha.2`; an older one, or a build that was never published, needs no migration (coordinator, 2026-12-29).
- What ships together may change together with no shim: the messages between the app, the CLI, and the daemon, and developer tools. Document a breaking change of a command or of its `--json` in the changelog file of the same change set.

## 1.2) Features and decisions

- A feature, a change to sync semantics, a redesign, or any change with
  more than one reasonable answer is designed with the project owner
  before it is built: facts first, then rounds of numbered questions
  with a recommendation each, until the owner agrees. Procedure: the
  `vapor-design` skill.
- Every answer is recorded as a numbered decision (D1, D2, ...) in the
  feature's spec, `docs/specs/YYYY-MM-DD-<slug>.md`. The spec outlives
  the build: it is how a later session learns why Vapor works this way.
- Recorded decisions hold until the owner changes them. A change that
  would contradict one goes back to the owner as a question. When the
  owner changes it, the spec gets a new decision that replaces the old
  one; the old one is marked, never rewritten.
- A fix with one obvious answer needs no spec. A runtime failure goes
  through `vapor-debug`, which ends in a fix plan the owner approves.
- An owner ruling written into this file or a skill carries who made it
  and when, as "(owner, 2026-11-14)", so a later session can tell a
  ruling from an agent's inference. When the owner told a coordinator to
  decide, a decision that it takes is marked in the spec with who took
  it, as "(coordinator, 2026-12-11)", and the next report names it to
  the owner. It never contradicts a recorded decision, and no other
  agent decides for the owner.

## 2) System boundaries

- Rust daemon (`core/daemon`)
  - Fs-watch ingest, debounce/coalescing, scheduler, throttle controller.
  - Durable queue/state, retry/backoff, reconcile, provider execution, live configuration reload.
- Providers (`core/providers`)
  - Cloud API integration via provider trait/capabilities.
  - No provider-specific assumptions in core engine.
- Shared contracts (`core/shared`)
  - Constants source of truth, configuration model, error taxonomies, runtime paths, logging.
- IPC channel (`core/ipc`)
  - Length-prefixed frames carrying Vapor's own tagged JSON envelopes
    (`{kind, payload}` requests, `{outcome, value}` responses; not
    JSON-RPC) between the daemon and every surface. Unix domain socket
    today; named pipe on Windows when that surface ships. Contract:
    `docs/architecture/ipc-contracts.md`.
- Platform layer (`core/platform`)
  - Traits + per-OS native implementations for fs-watch, service install,
    secret store, metrics sampling, idle detection, filesystem capabilities,
    and process supervision. Engine code consumes traits, not OS APIs.
- Daemon lifecycle (`core/lifecycle`)
  - `CrashLoopGuard`, `DaemonLifecycleManager`, `AutoLaunchSettingStore`.
    Every surface (macOS app, Windows app, Linux app, `vapor` CLI) consumes
    this layer; nothing reimplements it.
- `vapor` CLI (`core/cli`)
  - Headless-first binary that exposes the full runtime on every OS.
  - `vapor init` is the first run from a terminal. It and the
    onboarding of an app are the same onboarding: the same steps in
    the same order. A change to the steps of one changes the other in
    the same change set (owner, 2026-11-21).
- SwiftUI app (`apps/macos`)
  - UX, onboarding, settings, diagnostics, menubar state.
  - Delegates autolaunch, crash-loop, daemon control, and live status to
    `core/lifecycle` and the daemon by invoking the bundled `vapor` CLI
    (`Contents/Helpers/vapor`) as a subprocess with `--json` output; no
    lifecycle policy is implemented in Swift. The daemon also sends the
    app a message when something changed (`core/platform` `AppMessages`).
    It has no content and is only the reason to read: every answer still
    comes from the CLI, and the 30-second timer of the app stays for a
    message that is lost and a daemon that crashed (owner, 2026-12-29).
    A text that a user typed
    goes to the CLI on standard input (`--stdin`), never as an argument:
    macOS changes the Unicode form of the accents in an argument.
  - Restarts nothing. The supervisor job that every install registers
    is the one thing that restarts a crashed daemon, with the app open
    or closed; a surface only reads the state (`vapor service status`)
    (owner, 2026-11-21). The one exception: after an update replaced
    its bundle, the app starts itself again, and only itself. It still
    restarts no daemon (owner, 2026-12-23).
- Future apps (`apps/windows`, `apps/linux`) consume the same `core/*`
  stack; no business logic in UI code.

Do not move heavy compute into an app process or the fs-watch callback path.

## 2.1) macOS app component model and lifecycle semantics

- Treat the app window, menubar surface, and daemon as distinct runtime components.
- Login/startup flow should initialize Vapor as menubar-first (no automatic main-window presentation) while keeping daemon lifecycle bootstrap active.
- Closing the main window is a UI action only:
  - close the window
  - remove Dock presence for the UI app surface, when no other window of
    Vapor (the setup) is open: an app that leaves the Dock goes
    behind the other apps with each window that it still has. The rule is
    the same for the close of each window
  - keep menubar surface active
  - keep daemon runtime active
- Reopen flow (`Open Vapor` from menubar) must focus the existing main window when already open, or restore it when closed, without restarting the daemon.
- Full shutdown (`Quit Vapor` from menubar) must execute daemon stop/shutdown path and then terminate the app process.
- After an update the app that runs starts the installed app, menubar-first, and then ends (owner, 2026-12-23). That end is not Quit: it stops no daemon, and the new app starts none. It waits while a window of Vapor is open.
- Never couple window-close behavior to daemon termination.

## 2.2) Naming conventions

- The macOS app/program name must be `Vapor`.
- The CLI binary name must be `vapor` (crate `core/cli`).
- The daemon binary name must be `vapord`.
- The supervisor binary name must be `vapors` (owner, 2026-12-29). It is
  what a list of processes shows. No job file names it: the job of the
  supervisor starts the CLI, which becomes `vapors`
  (`docs/operations/macos/launchagent-policy.md`).
- The daemon package/crate name should remain `vapor-daemon` for naming consistency.
- Brand/domain identifiers are fixed: brand `ARN`, domain `arn.sh`, bundle ID `sh.arn.vapor`.
- The macOS app bundle identifier must remain `sh.arn.vapor` unless the project owner explicitly changes it.
- Reverse-DNS identifiers used by Vapor (bundle IDs, helper IDs, launch labels, and related service identifiers) must be scoped under `sh.arn.vapor.*`.
- New binaries, CLIs, apps, and libraries must use consistent vapor naming (`vapor*`/`vapor-*`) and avoid unrelated names.

## 3) Performance and throttle invariants

- The fs-watch callback (FSEvents on macOS, ReadDirectoryChangesW on Windows, inotify on Linux) may only normalize/filter/record event metadata.
- No DB/hash/network work in callback.
- No provider I/O and no file hashing on the tick thread: transfers, probes, deletes, hashes, the changes poll and its re-baseline, reconcile directory listings, and the cloud-root checks all run on worker threads and are harvested by a later tick. The tick thread reads no file content: a worker reads the file, and the tick thread uses the answer only while the file has the size, the modification time, the number, and, where the volume keeps it, the time of the last change the worker saw. A discard whose volume refuses a trash folder is copied to the trash of the runtime directory by a worker too.
- All expensive work must be throttle-state gated.
- Throttle states: `Idle`, `Light`, `Throttled`, `Suspended`.
- A throttle state makes sync slower. Only `Suspended` stops it, and a condition that can last never gives `Suspended`: a device on battery, a user at the device, and Low Power Mode slow sync down and never stop it. Critical thermal pressure is what suspends (owner, 2026-11-14).
- Under `Suspended`, uploads/hashing stop; only lightweight intent coalescing continues.
- Reconcile scans are interruptible and start in every state but `Suspended`, at the caps of that state. A whole-scope scan runs at start, once each 24 hours, and on the user's request (`vapor reconcile`, the app's Sync Now).
- The resource ceilings are measured limits. The daemon reads its own CPU and memory and measures what the link carries; it never assumes a number, and more capacity means a higher rate (owner, 2026-11-14).
- Throttle inputs come from the host on macOS (CPU, power source, thermal state, Low Power Mode, memory, keyboard presence). Test harnesses pin neutral inputs with `VAPOR_THROTTLE_INPUTS=static`; never make that the production default.

## 4) Bidirectional sync safety requirements

- Implement loop prevention (`self_write_cache`, operation IDs, TTL discipline).
- Handle local/remote races deterministically.
- Default conflict policy: keep both (never silent overwrite).
- A deletion propagates on the evidence of the sync index only: the index has a row for the path, and the surviving copy is exactly what that row last saw. With no row, or a changed survivor, keeping data wins over honouring a deletion, and Vapor never deletes a cloud object that it did not compare. A modification time never decides that a deletion wins (owner, 2026-11-14). The record that a device writes before an upload counts as that evidence too, when the outcome of the upload was never recorded and the cloud object is exactly what the record says (owner, 2026-12-05).
- Code that removes, ends, or withdraws something acts on positive evidence ("this folder was listed with no error"), never on the absence of a reason against it ("this folder was not left out"), and an unknown value is no evidence. A tag on a cloud object alone does not prove who wrote it, because a rename, a restore, and a copied runtime directory carry the tag too. The proof is the object compared with a record that this device keeps.
- On a volume that folds case, a change in only the spelling of a name is a rename, carried to the other side as a move (owner, 2026-11-14). When both sides changed the spelling, the priority rule for names decides: in `two-way` the spelling of this device stays (owner, 2026-11-25).
- A file or a folder that gets another name or another place in the cloud becomes one rename of the same entry on this device, where the provider has an id for it. Where it cannot be paired, or the new name is taken on this device, the device works file by file, and nothing is ever replaced. When both sides gave one entry another name or place before either synced, no time is compared: in `two-way` the name and the place on this device stay and go to the cloud, in `pull-only` the cloud's stay, and in `push-only` this device's stay. The rule covers names and places only: content keeps both versions, a deletion follows the sync index, and a file against a folder asks (owner, 2026-11-25).
- An ignore file that Vapor cannot read holds its folder. Nothing in the
  folder syncs, in any direction or mode, until Vapor can read the file
  or it is gone, and every surface names the file: an upload of a file
  that the user hid cannot be undone, and a wait can (owner,
  2026-12-23).
- A file Vapor removes on this device goes to the trash (`core/daemon/src/trash.rs`, the `TrashBin` platform trait), never straight to an unlink, unless the user turned the trash off.
- Remote poll/apply pipeline must obey throttle and retry constraints.
- Each new wait or hold has an end that a test proves and a reason that the status shows, and it costs no attempt. It does nothing while its cause is absent, and it ends when the cause goes. The code asks it again at the last step before a change (an upload, a move, a deletion), not only when it plans the work.
- Equality checks in the reconcile walk are the rsync quick check on both sides (size plus the local mtime and the remote mtime the sync index recorded, and the time of the last change, where the volume keeps it), never a whole-tree hash; a pair the index has no row for is verified once, not assumed converged; where the volume keeps the number of a file, another file with the size and the time of the synced one is read here, and goes to the cloud when its content differs (coordinator, 2026-12-24); so is the same file after something changed it, one time (coordinator, 2026-12-24); the upload planner hashes and converges identical content silently, and a change on one side only while the other side still equals the last synced hash is a transfer in that direction, never a conflict copy.
- Sync direction is selected by `syncMode` (`two-way` default; one-way
  `pull-only` / `push-only`), resolved per profile with the top-level value as
  the default. Vapor's "never lose data" / keep-both guarantee applies **only
  to `two-way`**. The one-way modes are an explicit, opt-in, per-profile
  exception: they are **strict mirror** (the non-authoritative side is driven
  to exactly match the declared source of truth, permanently overwriting
  divergent edits and removing extra content). They must never be enabled
  silently or inferred. The daemon holds a one-way profile until its
  data-loss warning is acknowledged for that profile, that mode, and that
  pair of roots; the warning is a decision, so every surface shows the same
  question and a hand-edited file cannot enable a mirror (owner,
  2026-11-14). The local trash keeps what a mirror removes on this device
  for the retention window, and each provider keeps what a mirror
  removes in the cloud in a trash (the one of Google Drive, the one of
  a cloud folder on a disk); an overwrite has no undo, so the warning
  is the safeguard. The retention window is the longest stay: a
  transfer that finds a volume full first takes the oldest days of
  Vapor's own trash on that volume, the fewest that make it fit, and
  never the trash of the OS (owner, 2026-11-29).
  A surface offers no action that the mode forbids or that the mirror
  undoes: a `pull-only` device has no rights over the content, so it
  restores nothing (owner, 2026-12-11).
  Full design: `docs/architecture/sync-modes.md`.

## 5) Data durability and migrations

- Queue/state storage must provide at-least-once intent semantics.
- Schema versions are explicit.
- The state database has migrations from schema 18 (`1.0.0-alpha.2`) on. A schema change ships with its forward migration, which keeps every row that still has a meaning, and with a test that opens a database of each published version since then, also one with waiting work and one where the migration was killed in the middle (owner, 2026-12-29; it replaces the rule of 2026-11-14).
- Only a damaged database, or one that a newer version wrote, is set aside next to itself. A whole-scope reconcile then rebuilds the index, and with no index row nothing is deleted on either side. Setting aside is never the way of an update.
- Corruption recovery path must be documented and observable (`docs/architecture/state-schema-migrations.md`).
- No exception for pre-GA: a format that a user has on the disk or in a cloud changes only together with its migration (§1.1).

## 6) Security and privacy

- Secrets/tokens only via `core/platform/secrets::SecretStore`: the login keychain on macOS (one generic-password item per secret under the `sh.arn.vapor` service, created by `vapord`, so the daemon reads it with no dialog), Credential Manager on Windows, Secret Service on desktop Linux, never a plaintext file. On macOS and Linux, `VAPOR_SECRETS_COMMAND` names an external program that keeps the secrets in place of the store of the OS; the daemon log and `vapor doctor` name the store in use, and a program that fails is never replaced by the store of the OS (owner, 2026-11-29). Tests use the in-memory fake; the fake and the native store run the same contract test.
- A runtime directory other than the default one has its own scope in the store, so a dev checkout or a test sandbox never reads or removes the secrets of the real install. The daemon reads secrets without a prompt and holds for a sign-in when it cannot. A token never goes on a command line.
- Logs must redact secrets, tokens, auth headers, and sensitive identifiers. What a library or a server says about a failed request (the text of the error, the body of the answer) never goes into a message, a log, or the status: it can hold an address, a file id, or a header. Name the kind of the error, the method, and the status code.
- One bad ignore rule never turns the others off. A rule that Vapor cannot parse or build costs that rule only, and a log line names it. With no rules at all, an ignored `.env` would go to the cloud.
- Telemetry is local-only unless explicitly designed otherwise.
- Any permissioned feature must degrade safely when denied.

## 6.1) Public repository

The repository is public on GitHub. Everything committed or pushed is
public and stays public: files, history, commit messages, branch names,
PR descriptions with their edit history, and comments.

- Never commit personal information: private email addresses, phone
  numbers, home addresses, account or resource IDs, tokens, secrets,
  environment variable values, paths copied from a real machine (a
  working directory, a real folder layout), the contents of private
  conversations or private repositories, and
  details of the owner's accounts, plans, or billing. What the
  repository already publishes (the maintainer's name and GitHub
  handle, the `arn.sh` domain, project names) is fine. So is an
  invented example path in a fixture or a document, with a common
  first name in it (owner, 2026-11-14).
- Raw output from any account (GitHub settings, Google Cloud, Apple
  Developer) and real logs, reports, or state from a `~/.vapor` go to
  `.context/` (gitignored), never into the tree. Record a setting by
  what it does, and a failure by a redacted excerpt.
- Test fixtures use values that are obviously fake (`ya29.test`), never
  a realistic credential or a real file name from someone's sync root.
- Before every commit and push, read the diff, the message, and the
  branch name for the above. The pre-push hook looks for the words of a
  private list too, and so does `./scripts/words.sh file` for the text of
  a pull request (owner, 2026-12-29). The list stays on the contributor's
  machine: never commit it, and never print a word of it. If something private is already pushed,
  tell the owner at once; rewrite history only with the owner's
  approval.

## 7) Distribution and trust chain

Each platform owns its own trust chain. Cross-platform principles live here;
concrete per-platform policy lives under `docs/operations/<platform>/`.
The release procedure itself is the `vapor-release` skill and
`docs/operations/release-process.md`.

### 7.1) Shared principles

- Release artifacts are produced from a script-first pipeline, not an IDE
  archive flow. Every platform packaging script is CI-runnable.
- Each shipping platform gets an isolated GitHub Environment holding
  its release secrets (`release-macos`, `release-windows`, and
  `release-linux` all exist and carry the same protection; a
  platform's secrets go in when its surface ships), never
  repository-wide secrets. Secrets never cross-leak between platform
  release jobs.
  The `vapor` CLI has no environment of its own (§7.5).
- Signing follows the tag, on every platform. A stable tag ships only
  signed artifacts: the platform's `package` job refuses to run when its
  signing material is missing (the two Developer ID certificates and
  notarization on macOS, the EV certificate on Windows, the GPG key on
  Linux). A signature is inside the file that it signs; a release holds
  no detached signature file. A prerelease tag
  (`-alpha`, `-beta`, `-rc`) needs no signing material on any platform
  and ships unsigned when none is configured; when it is, the artifacts
  are signed all the same. The pre-GA tags are all prereleases, which is
  why no environment holds signing material yet.
- The Google Drive OAuth client is compiled into `vapor` and `vapord`
  from the platform environment's `VAPOR_GDRIVE_CLIENT_ID` and
  `VAPOR_GDRIVE_CLIENT_SECRET`, under the same tag rule: a stable tag
  refuses to package without the pair, a prerelease ships without Drive
  sign-in. The pair never enters the repository; local builds read it
  from the gitignored `.env`, and test builds leave it out
  (`docs/operations/provider-auth-operations.md`).
- GitHub tests a release one time, before its tag: `prove.yml`, by hand on
  the release branch. The tag takes that run only when it tested exactly
  the tree of the tag (`scripts/proof.sh`), and runs every test in each
  other case (owner, 2026-12-27).
- `release.yml` packages through one `package (<platform>)` matrix
  entry per shipping platform, under that platform's environment, and
  one shared `publish` job. A platform joins by adding its entry and
  its steps in the same shape as the macOS ones; the recipe is
  `docs/operations/release-process.md` ("Adding a platform to the
  package matrix").
- Every platform release environment must be protected **before** its
  secrets are added: deployments restricted to one `v*` tag rule with no
  branch rule, a required reviewer, and `can_admins_bypass` set to
  `false` as soon as a second admin exists. These live in repository
  settings on purpose; the equivalent checks in workflow YAML are
  defence in depth, because that YAML is part of the ref being released.
- GitHub Actions are allowlisted in repository settings
  (`allowed_actions: selected`). Add a new third-party action to the
  allowlist **before** a workflow references it (nested actions inside
  a composite action included), then SHA-pin it. Current list and the
  commands: `docs/ci/overview.md`.
- A published release does not change: the repository setting
  "immutable releases" locks its files and its tag. A release with a
  wrong file gets a new version (owner, 2026-12-11).
- App/daemon version compatibility rules must be maintained and tested
  per OS.
- Product release version source-of-truth is the repository root `VERSION`
  file; `scripts/version.sh` is the only entrypoint for bumps and sync;
  release tags must equal `v$(cat VERSION)`.
- Build provenance must keep semantic version and git commit SHA separate.
- AI contributors must never open a packaged app on their host (for
  example `open dist/Vapor.app`). A packaged app starts only where §9.9
  permits it, in a guest of Tier VM, where an agent verifies how it behaves; the
  project owner judges how it looks (owner, 2026-11-21).

### 7.2) macOS distribution

Full policy: `docs/operations/macos/distribution-trust-chain.md`.

- Distribution model must include: code signing, hardened runtime,
  notarization, entitlement review.
- The Mac app is built for Apple silicon. There is no Intel Mac build
  (owner, 2026-11-14).
- The release asset is an installer, `Vapor-macos-arm64.pkg`. It puts
  `Vapor.app` in `/Applications` and links `/usr/local/bin/vapor` to
  the CLI inside the app, so the app is the one thing that is installed
  and updated (owner, 2026-11-21). The Developer ID Application
  certificate signs the app and the Developer ID Installer certificate
  signs the installer; both are notarized and stapled.
- `Vapor.app` must contain the four executables:
  - `Contents/MacOS/Vapor`
  - `Contents/MacOS/vapord`
  - `Contents/Helpers/vapor` (the CLI the app shim drives; it lives in
    `Helpers/` because the default macOS filesystem is case-insensitive
    and `vapor` would collide with `Vapor` inside `MacOS/`)
  - `Contents/Helpers/vapors` (the supervisor)
- The raw `.app` bundle directory remains a local packaging/validation
  artifact; the installer is the release asset.
- Runtime daemon launch must target only the bundled sibling binary
  (`Contents/MacOS/vapord`) and must not rely on global install paths.
- Xcode project/workspace support is optional convenience for debugging and
  must not become the release source of truth.
- LaunchAgent and login item behavior must be stable across upgrades.
- Apple bundle metadata (`CFBundleShortVersionString`, `CFBundleVersion`)
  uses Apple-valid version fields; commit SHA is stored in dedicated
  `VaporVersion` / `VaporGitCommit` app/daemon build-info fields for logs,
  UI, and `--version` output.

### 7.3) Windows distribution (future)

Lands with `apps/windows`, under the isolated `release-windows` GitHub
Environment: one installer for x64 and one for ARM64. Expected
controls: `docs/plans/core.md` §6.

### 7.4) Linux distribution (future)

Under the isolated `release-linux` GitHub Environment: a `.deb` and an
`.rpm` for x64 and for ARM64. A package installs on a host with no
desktop, where the CLI and the daemon work, and it may ship before the
Linux app window exists (owner, 2026-11-21). Expected controls:
`docs/plans/core.md` §6.

### 7.5) Release assets and the CLI

- An asset is named `Vapor-<os>-<arch>.<ext>`, so the name says which
  device it is for: `<os>` is `macos`, `windows`, or `linux`, and
  `<arch>` is `arm64` or `x64`. Every build is 64-bit (owner,
  2026-11-21).
- The CLI has no asset and no release job of its own. It ships inside
  each platform's install package, and the installer puts it on the
  `PATH`.
- Vapor has no automatic update and no update check for now. An update
  is the install of the newer file, which updates the app, the CLI, and
  the daemon together (owner, 2026-11-21).

## 8) Engineering standards

- Every change
  - Make the smallest complete change. No speculative abstraction, no
    dead code, no unrelated cleanup, and no placeholder other than the
    platform stubs that §9.7 allows. An abstraction needs a second use
    today or a boundary to enforce.
  - Never hide an error, weaken a type, loosen an assertion, or add a
    suppression to make a check pass.
  - Precedent is not a defence. Existing code that breaks an invariant
    in §3 to §6 does not license more of it: fix it in the same change
    when it is related to that change, otherwise report it and add a
    TODO task under `docs/tasks/`.
  - A finding is fixed where it is found. A bug or an improvement
    that a change finds, and that is related to that change, is fixed
    in the same change, with no task of its own. In a coordinated
    build, a finding outside the functions that a stage changes is
    fixed in a small pull request of its own right after, so that an
    open pull request does not grow (owner, 2026-12-05). A finding
    that the change cannot hold goes under `docs/tasks/` in that
    change set and into the report: a TODO task when it must be done,
    a BACKLOG entry when it is an idea (owner, 2026-12-05). Until the
    first release, `docs/tasks/README.md` says which fault is a TODO and
    which one waits for the time after that release (owner, 2026-12-24).
  - A rare gap that a change leaves on purpose is a stated limit, not a
    task: the owning document and the PR text say what a user can see
    of it, and when. A gap that can lose a file, or send a hidden one to
    the cloud, is a stated limit only when the owner accepts it.
- Swift (macOS app only)
  - Prefer structured concurrency and explicit actor boundaries.
  - Keep UI/state surfaces deterministic and reason-first.
  - macOS UI must follow Apple Human Interface Guidelines and platform
    conventions.
  - Visual direction should be minimalist, sleek, and polished; prefer
    native controls, spacing, typography, and motion over heavy custom
    chrome.
  - Swift code is macOS-only by policy. Do not attempt to make Swift code
    cross-platform; reach for Rust in `core/*` when logic needs to be
    shared across surfaces.
- Rust (runtime + CLI + platform layer)
  - Use explicit error enums and classify transient vs permanent failures.
  - Canonicalize paths only through `vapor_shared::paths::canonicalize`
    (clippy's `disallowed-methods` enforces it, tests included). On
    Windows `std::fs::canonicalize` returns verbatim `\\?\` spellings;
    one helper keeps every component and every test on the same
    spelling, so path comparisons never fail on prefix alone.
  - Code that moves, copies, or removes files of a user uses the
    helpers of `core/platform/src/fs_ops.rs`. It never looks for a free
    name and then renames (`atomic_noclobber_rename`). It never copies
    into a folder that exists, and after a copy it removes only what is
    still as the copy read it (`copy_on_volume`, `remove_as_copied`). It
    never enters another volume (`remove_on_one_volume`). A purge of the
    trash in a cloud folder acts only when that folder is the adopted
    root. An empty folder goes only through `remove_empty_folder`
    (clippy's `disallowed-methods` enforces it, tests included), and one
    that is held open through `remove_empty_at`. On macOS
    `std::fs::remove_dir` also removes a folder that holds only files
    named `._*`, with these files, and a user can have one.
  - Unlock a file lock before its file is closed. A child process that
    starts at that moment holds a copy of the open file, and the lock
    with it.
  - Keep async/task lifetimes bounded and cancellation-aware.
  - Platform-sensitive code lives under `core/platform/<trait>/<os>.rs`
    behind a trait the engine consumes. Do not sprinkle `#[cfg(target_os)]`
    through engine code. `unsafe` is allowed only in `core/platform` FFI,
    one `SAFETY:` comment per block.
  - Native-optimal per OS is encouraged; portable-but-slow is not an
    acceptable final state.
- Future app shells (Windows, Linux)
  - UI frameworks are per-app discretion (see `docs/plans/core.md §8` for
    recommendations). Each app shell is a thin client over `core/*`.
- API/contracts
  - Version IPC payloads. The app, the CLI, and the daemon ship together,
    so a payload can change with all of them in one change set. For the
    moment of an update a new app can meet the daemon of the version
    before: it talks to it, or the handshake refuses it until the
    supervisor starts the new one.
  - Provider trait changes require capability and behavior review
    (`vapor-provider` skill).
  - Platform-trait changes require a parity review so every supported OS
    either adopts the change or has a tracked task to do so.

## 8.1) Observability and diagnostics

- Contributors may add structured file logging when needed to diagnose reliability or lifecycle issues.
- Logging favours actionable context (state, reason, identifiers) and never contains secrets or tokens.
- Log levels mean something: routine transitions are INFO, WARNING is reserved for conditions a user may need to act on, ERROR for failures. A healthy run should not accumulate warnings.
- A state that lasts writes one line when it begins and one INFO line when it ends, never one for each retry. A cause that passes by itself, such as a lost network, is never the run state `error`.
- Temporary debug-heavy logging should be easy to dial down via log levels and should not violate low-impact goals.

## 8.2) Toolchain and platform version policy

- Target latest stable versions by default for every supported host:
  - macOS runner/image in CI + Xcode and Swift toolchain (macOS app).
  - Ubuntu (`ubuntu-latest`) and Windows (`windows-latest`) runners in CI
    for every `core/*` Rust crate.
  - Rust toolchain and required components on every runner.
- Avoid pinning old versions unless there is a documented blocker.
- If temporary pinning/downgrade is required, document the reason, owner,
  and removal criteria.

## 8.3) Known-good local baseline (reference)

The verified contributor baseline is in
`docs/development/toolchain-baseline.md`. It is informational, it is
updated when the baseline shifts materially, and it does not override
the "latest stable" policy above.

## 8.4) Script-first validation

Contributors run the repository wrapper scripts under `scripts/`, never
raw tool commands. The wrappers set the project environment
(`VAPOR_DIR`, `VAPOR_ENV`, log routing). `lint` includes the dependency
check (`cargo deny`), which needs that tool installed and a network
connection. Which tier a change needs and
how to read a red run: the `vapor-validate` skill.

A commit checks and compiles what it changes, and runs no test (owner,
2026-12-29). The pre-commit hook runs the text checks, the format check,
clippy for the changed crates and for every crate that uses them, and the
compile of their tests or of the Mac app. `scripts/parts.sh` says what a
file belongs to, and a file that it cannot place checks everything.

GitHub runs the tests. No full local run of `lint`, `test`, or `e2e` comes
before a pull request (owner, 2026-12-29). A pull request opens as a draft
as soon as the change compiles, and Linux and Windows run all its tests
there while the review reads it. The Macs run theirs when it is "ready for
review", and nothing merges without all three (owner, 2026-12-29). A
contributor's machine runs, by name, the tests and the Tier E2E scenarios of
the change that only a Mac shows. CI runs every check and every
test before a merge. A test that starts to read a file outside its own
crate gets a rule in `scripts/parts.sh` in the same change.

Heavy jobs take turns on a contributor's machine, three at one time at
most: two build jobs run next to one guest run, and a script that takes
both lanes, the one of the builds and the one of the guests, runs alone
(owner, 2026-12-24). While no guest run waits or runs, and no job for
both lanes is before it, a third build job takes the lane of the guests.
A guest run that comes later waits for the end of that build (owner,
2026-12-23). A build that would be the third job starts only while the
machine has 8 GB of memory to give, on a Mac its free, inactive, and
speculative pages (owner, 2026-12-24). Two build jobs of one checkout
never run together, because they write the same files. A build job
compiles or tests on the machine: `lint`, `test`, `build`, `fuzz`, the
packaging, and the pre-commit hook. A guest run is a run of `vm`, which
builds first, as a build job, and then takes the lane of the guests.
`e2e`, `soak`, `perf`, and `release` take both lanes, with two exceptions.
A run of `e2e` against Google Drive (`--provider gdrive`) waits for the
network and uses little of the processor, so it is a build job
(coordinator, 2026-12-25). So is a run of at most ten scenarios by name
(`--only`), which waits for the timers of its daemons (coordinator,
2026-12-29). `perf` and `soak` against Google Drive measure,
and stay alone. The rule counts the whole machine: every checkout, every
agent, and the person. The scripts hold it: each takes the lock of its
lanes (`scripts/heavy.sh`), and a job whose lane is taken waits and says
for which job. So a heavy job always goes through a script: a raw
`cargo build` or `swift test` takes no lock. A new script that compiles
takes the lock too, and a Tier 1 test fails when one does not. No
variable turns the rule off, and none is to be added.

## 8.5) Runtime data directory policy

- Runtime artifacts must live under a single vapor directory root (`vapor_dir`): config, logs, and durable state.
- Configuration file path is `vapor_dir/vapor.json`.
- Logs are written under `vapor_dir/logs/`.
- Durable queue/state DB paths live under `vapor_dir/state/` (`vapor.sqlite` for the implicit profile, `profiles/<id>/vapor.sqlite` per configured profile, `removals/<id>.json` for a removal of a profile that is not over, `pause.json` for what the user paused, until they resume, `pictures/` for the picture of the account of each profile, which goes with the sign-in, `lifecycle.json` for crash-loop state, `service.lock` for one change of the login jobs at a time, `statistics.sqlite` for what Vapor counted about its own work, `app.json` for the profile that the user selected last in the Mac app and for how that app looks).
- Runtime directory selection is code-defined and env-overridable only; it is not a user-configurable `vapor.json` field.
- Runtime directory resolution order is:
  1. `VAPOR_DIR` environment variable (explicit override)
  2. local dev/test/CI default `./.vapor` when `VAPOR_ENV=dev` (the repository scripts set it; nothing else, a `CI` variable included, moves the directory)
  3. normal runtime default `~/.vapor`
- A debug build never falls back to `~/.vapor`: in step 3 it uses the
  `.vapor` of the checkout that built it, and `.cargo/config.toml` sets
  `VAPOR_DIR` and `VAPOR_ENV` for a cargo run in the checkout. The path
  of the checkout is compiled into debug builds only.
- Repository scripts must default `VAPOR_DIR` to `./.vapor` so local and CI behavior are consistent.
- Repository scripts should default `VAPOR_ENV` to `dev` (and `prod` for package flow).

## 8.6) Shared constants policy

- Runtime/config/environment constants are centralized and treated as source of truth: `core/shared/src/constants.rs` for the portable runtime and every Rust consumer, mirrored for the macOS app in `apps/macos/Sources/VaporCore/VaporConstants.swift`.
- Product version source of truth is the root `VERSION` file; the Cargo workspace version is synced from it via `./scripts/version.sh`.
- No duplicated literals for `VAPOR_*` keys or shared defaults outside the constants modules.
- Every config key is classified as live-reload or restart-required in `constants::config`; the daemon and the CLI read that classification.
- Adding or changing a key, variable, default, path name, or launch label follows the `vapor-config` skill (constants, mirror, call sites, CLI typing, reload, docs, tests).

## 8.7) Localization and user-facing copy policy

- User-facing UI copy source-of-truth catalogs must live under `assets/locales/*.json`.
- Swift workflow scripts must sync locale catalogs into `apps/macos/Sources/VaporCore/Resources/locales/*.json` before build/test/package.
- Logs and internal diagnostics text may remain English-only.
- Language selection behavior must preserve safe fallback order:
  1. user `language` selection (default `en`),
  2. English (`en`) fallback if that catalog is unavailable.
- When adding or changing user-facing UI text, contributors must update `en.json` (and any other available catalogs) in the same change set.
- In the Mac app, the title of a button, a menu item, a tab, a section,
  or a notification takes title case, as Apple's guidelines ask, and so does
  the title of a window or a sheet that repeats the button that opens
  it: "Sync Now", "Sign In to Google Drive…", "Use Two-Way", "Vapor
  Needs You". The rule for each word is the entry "capitalization" of
  the Apple Style Guide. A label, a checkbox, a radio choice, and a
  sentence stay in sentence case (owner, 2026-12-23). The answers to a
  question are buttons of the app too. The daemon words them, so they
  follow the same rule there and in `vapor decisions`. A file name or a
  device name in an answer stays as it is (owner, 2026-12-23).
  The directions of a profile are values: "Two-way", "Pull only", and
  "Push only" stay in sentence case in a pop-up too, and only the title
  of a button has "Pull Only" (owner, 2026-12-26).
  `./scripts/lint.sh` checks the titles of the app, and a test of the
  daemon checks the answers. Lint does not see a label or a sentence in
  title case, the title of a sheet, a control that is made in a new way,
  or a text that the catalog does not hold.
- In the Mac app a text of one sentence has no "." at its end: the line
  under a title, on a card, in a row, in the window of the menu bar, and
  a hint. "Still finding files", not "Still finding files." An
  explanation of two or more sentences keeps its punctuation, and a short
  one is worded as one phrase where that reads well (owner, 2026-12-29).
  So the catalog has no full stop at the end of one sentence, and the app
  puts it between sentences that it joins (`asParagraph`).
  `./scripts/lint.sh` checks the catalog.
- If a translation key is missing in a non-English catalog, fallback behavior must remain deterministic and resolve to English.

## 8.8) Brand assets policy

- Brand artwork (the app icons for macOS, Windows, and Linux, the menu
  bar mark, README banners, social previews, favicons, the landing-site
  metadata) lives under `assets/`, one directory per surface, with
  `assets/README.md` as the guide. App surfaces consume it through the
  resource sync (`scripts/resources.sh`) and the packaging scripts; no
  surface keeps a private copy, and the generated mirrors under `apps/*`
  stay gitignored.
- Every desktop icon derives from the masters under `assets/source/`
  through the rebuild tool there; a change to the sculpture goes into
  the master and through the tool, never into one platform's export by
  hand. A new raster joins the set with its generation prompt in
  `assets/source/GENERATION-NOTES.md`.
- Artwork for a glyph or a status sign that Vapor ships takes an icon
  of an existing icon set as its base. One set is in use, with its
  files and its licence: Phosphor in its filled form, for the icons of
  the interface and for the signs of the menu bar
  (`assets/icons/phosphor/`). A contributor draws no glyph, and one set
  of signs takes all its glyphs this way (owner, 2026-12-11). A line of
  a glyph that is too thin at its size may be thicker than in the file,
  and the README of the set says so (owner, 2026-12-26). The interface of the Mac app uses no SF Symbol,
  and its icons are filled (owner, 2026-12-25). The logo of a provider
  and the sign on the button of its sign-in are its own files, unchanged,
  under `assets/providers/` (owner, 2026-12-25). The button itself is the
  glass of the app with the words of the app: "Continue with Google"
  (owner, 2026-12-29). The notice of each set goes
  with each copy of the app.

## 8.9) Code comment policy

- Code comments must never reference internal task-list or roadmap
  identifiers: no task ids (`C8-12`, `M2-1`, `L3-7`, …), no wave or phase
  numbers, and no pointers to `docs/tasks/*`. Task tracking lives in
  `docs/tasks/`; a code comment must stand on its own for a reader who has
  never seen the task lists. The same applies to strings that surface to
  users or logs (e.g. `unimplemented!()` messages).
- Prose in architecture, operations, development, and CI docs, and in
  the READMEs next to the code, carries no task id and no wave or
  phase number either. It may point at a task file
  (`docs/tasks/core.md`) for open work (owner, 2026-11-14).
- The same holds for spec decision numbers (`D7`): none in code
  comments, in strings, or in system docs. A code comment does not
  point at `docs/specs/*` either; a system doc may link the spec that
  records why. Both must make sense to a reader who has never seen the
  spec.
- Referencing stable documentation (`docs/architecture/*`, `docs/plans/*`,
  `AGENTS.md` sections) is fine; those documents describe the system, not
  the work schedule.
- Keep comments short and direct. A comment earns its place by stating a
  constraint, invariant, or non-obvious "why" that the code cannot express;
  it should not restate what the code does.
- Do not leave useless comments. Delete comments that narrate history
  ("replaces the old X", "retired with Y"), describe the change instead of
  the code, or restate a default/constant defined elsewhere. If a
  historical fact matters (e.g. "this is the only implementation"), keep
  the fact and drop the archaeology.
- A stale comment is a bug: when a change makes a nearby comment wrong or
  obsolete, update or delete it in the same change set.

## 8.10) Agent knowledge files and skills

Vapor keeps the vendor-neutral filename as the real file and gives each
agent tool its expected name as a symlink, so one source of truth serves
every agent. Layout and the add-a-skill checklist: `.agents/README.md`.

- Contributor rules live in `AGENTS.md`. `CLAUDE.md` is a symlink to it.
  Edit `AGENTS.md` and `.agents/` only; never the symlinks.
- Project skills live in `.agents/skills/<skill-name>/SKILL.md`.
  `.claude/skills/<skill-name>` is a symlink to the matching
  `.agents/skills/<skill-name>` directory, which is how Claude Code
  discovers them. **Adding a skill means adding its mirror symlink in the
  same change set**, otherwise the skill is invisible to Claude Code.
  `.gitignore` keeps the rest of `.claude/` (machine-local agent state)
  untracked while tracking `.claude/skills`.
- Vapor's own skills are named `vapor-<word>`: one word after the
  prefix, naming an entity (`config`, `provider`, `docs`, `e2e`) or an
  action (`validate`, `commit`, `release`, `debug`). A general-purpose
  skill brought in from outside the project (`unslop`) keeps its
  original name.
- `SKILL.md` front matter must stay within the fields every supported
  agent understands: `name` (required, identical to the directory name),
  `description` (required), and optionally `license`, `version`,
  `allowed-tools`, `user-invocable`. Do not add tool-specific keys.
  `license` matches the repository (`GPL-3.0-only`).
- The `description` is the only part an agent reads when deciding whether
  to invoke a skill; the body is loaded afterwards. Write it in the
  third person and state both what the skill does **and** when to use it.
- A skill change is verified as loadable before commit: the symlink
  resolves to a `SKILL.md`, the front matter parses, and the skill shows
  up in the agent's skill list and can be invoked.
- Writing rules for every document, comment, and message: the `unslop`
  skill. It always applies. Which style goes with which reader: §8.11.
- `.context/` is scratch space for agents: notes, raw command output,
  PR bodies, handoffs between sessions. It is gitignored and never
  shipped.

## 8.11) Writing styles

Two styles, chosen by the reader (owner, 2026-11-14). The `unslop`
pattern list applies to both: no em dashes, no AI vocabulary, no
puffery, no chatbot phrases.

**Simplified Technical English** for text the owner or an agent reads
to act on: reports and replies to the owner, design rounds, specs, PR
descriptions, and review findings. A misread costs work, so clarity
beats voice. Rules, adapted from ASD-STE100:

- One idea per sentence. An instruction has 20 words or fewer; a
  description has 25 words or fewer.
- Active voice. Simple present, simple past, or simple future tense.
- One word for one thing: the same term every time, and one meaning
  for each word.
- Common words. A single verb over a phrasal verb ("remove", not "take
  out").
- Keep the articles ("the", "a"). No telegraph style.
- Steps go in a numbered list, one action per step.
- A paragraph has one topic and six sentences or fewer.
- State evidence, uncertainty, and blockers directly: what was checked,
  what was not checked, and what stops the work.

Where these rules and `unslop` disagree (sentence length, rhythm),
these rules win.

**Unslop with voice** for prose a user reads: the root `README.md`.
Follow all of `unslop`, including its advice on rhythm and opinion.
The one emoji per Features bullet that §10 asks for stays.

Commit messages, code comments, `CHANGELOG.md`, the documents under
`docs/`, this file, and the skills follow `unslop` and stay short and
plain. Per-document rules: the `vapor-docs` skill.

## 8.12) Agent providers and models

Vapor is a personal project of its owner. A coordinator uses the
owner's personal provider accounts only, for itself and for everything
that it starts (owner, 2026-11-26). Every other agent follows the same
rule when it chooses a provider or a model for a delegated task or a
reviewer.

- In T3 Code, use only a provider instance that the owner enabled.
  The name of an instance does not say whose account it is (owner,
  2026-12-22). When no enabled instance can run the work, say so and
  stop.
- Implementation runs on the latest Claude Fable or Claude Opus model.
  When a model has no usage left, the work can move to the same
  Claude model on another enabled instance that lists it, to the
  other one of the two Claude models, or to the latest Gemini Neon
  model (owner, 2026-11-26). An agent tries them in that order.
- The adversarial review of a pull request (§10) runs on the latest
  Gemini Neon model for now. Claude writes the changes, and a review
  by the same model family shares its blind spots. A change that
  Gemini wrote gets its review from Claude. Where an agent cannot
  start a reviewer of the other family, its own subagents review, and
  the report names the model that reviewed (owner, 2026-11-26).
- A worker thread or a reviewer that an agent starts gets its thinking
  level in the call: `xhigh`, or the highest level that its model
  lists on that instance when it has no `xhigh` (owner, 2026-11-26).
  With no level in the call, it starts at the default of the model,
  which is lower. A Gemini Neon reviewer gets `high`, not `xhigh`: at
  `high` it reviews about as well, with fewer tokens and in less time
  (owner, 2026-12-05).
- "Latest" is the highest version of the family that the provider
  lists at that time. Model ids change, so an agent reads them from
  that list and never from memory.

How a coordinator applies this to its workers: the `vapor-coordinate`
skill. How a pull request gets its reviewers: the `vapor-pr` skill.

## 9) Required test matrix

Testing is a non-negotiable part of every change. Vapor is coded
autonomously, so the coding agent's feedback loop is whatever
`./scripts/test.sh` tells it. The full taxonomy, per-module
expectations, and adding-a-test checklist live in
`docs/architecture/testing-strategy.md`. This section is the contract;
the procedure is the `vapor-validate` skill.

### 9.1) Testing philosophy

- **Cover real behavior, not trivial restatements of code.** A
  thousand trivial tests are worse than a hundred well-chosen ones. A
  failing test must catch a real bug.
- **Fast.** `./scripts/test.sh` (Tier 1) must finish in under 2 minutes
  on a contemporary dev machine and under 5 minutes on CI, where
  `VAPOR_TEST_MAX_SECONDS` enforces it. The script builds first and
  times the run only. If a change pushes the suite past the budget,
  split slow tests out to Tier 2.
- **Deterministic.** No `thread::sleep` for timing-dependent
  assertions; use test-injectable clocks. No retry decorators.
- **Independent.** Tests run in any order and in parallel. Each
  integration test uses its own `tempfile::TempDir`. No shared mutable
  state.
- **No network, no `~/.vapor`.** Never contact the real Internet;
  never touch the user's runtime dir. The macOS keychain contract test
  uses a throwaway service name and cleans up after itself.

### 9.2) What must be tested

Every non-trivial logic change in `core/*` must ship with one or more
of the following:

- **Unit tests** for pure logic (debounce, scheduler, throttle,
  workgate, retry, storm, state_db, reconcile, executor, path_filter,
  event_intents, fs_events, runtime_paths, logging, config reload).
- **Integration tests** composed through the `DaemonRuntime` and
  `MultiProfileRuntime` tick harnesses for multi-module behavior
  (local→remote / remote→local propagation, restart recovery, offline
  edits found by the startup reconcile, throttle transitions during real
  work, storm bursts, the resource ceilings under each budget, workload,
  and idle-boost setting, self-write-cache suppression, multi-profile
  isolation, config reload mid-work).
- **Property tests** for well-defined invariants where random inputs add
  value (path normalization, scheduler superseding, throttle
  monotonicity, retry backoff monotonicity, conflict-suffix determinism,
  durable-queue FIFO, ignore-rule precedence, IPC handshake skew
  matrix). `proptest` covers each of them
  (`core/daemon/tests/properties.rs`), 256 cases each in Tier 1 and
  4 000 in the release gate.
- **Fuzz targets** for each parser that reads input Vapor did not
  write (`tools/fuzz`). Tier 1 replays each corpus, and the release
  gate runs the targets under `cargo-fuzz`. An input that found a
  fault stays in its corpus.
- **Platform-trait contract tests.** Each trait's test body runs against
  the in-memory fake and the native impl on the shipping OS. The native
  `ServiceInstaller` registers real jobs, so its body runs against the
  real launchd in a Tier VM guest and never on a contributor's Mac
  (owner, 2026-11-29), and against the systemd of a CI runner on Linux
  (`./scripts/service-contract.sh`). The native `AppInstall` removes the
  installed app, so its body runs in a guest too. Catches fake-vs-native
  drift.
- **Bidirectional race tests**: simultaneous local/remote edits,
  rename+modify, delete/restore, loop-prevention verification.
- **Update tests**: a build that starts from what each published version
  since `1.0.0-alpha.2` wrote, at rest and in the middle of a sync: the
  settings, the profiles, the sync index, and the queue are as before,
  with no conflict copy, no deletion, and no first contact (§1.1, §5).
- **Crash / restart / recovery tests**: pre/post-restart durable
  intent count delta = 0 (excluding completed), retry slowdown
  restored, leases recovered.
- **Performance guard-rails** (Tier 1): cheap "someone accidentally
  made the callback 100× slower" checks. Distinct from the SLO perf
  suite (Tier 2).
- **`--json` shape locks** for every `vapor … --json` command: explicit
  assertion tests. `insta` snapshots are an idea in the backlog of
  `docs/tasks/core.md`.

### 9.3) What must NOT be tested

As important as §9.2. Refuse tests for:

- Trivial getters / setters that return an inner field.
- `Default` impls whose values are constants mirrored 1:1 from the
  struct definition.
- `Debug` / `Display` impls unless the output is a wire format.
- `serde` derive round-trips of trivial structs.
- Generated code from `build.rs`.
- **UI rendering on any app surface**: SwiftUI views, menubar layout,
  Dock transitions, and the equivalent on future Windows/Linux apps.
  No unit test covers them. On macOS, Tier VM (§9.9) proves how the
  installed app behaves, and the project owner judges how it looks
  from the screenshots of a run (owner, 2026-11-21).
- **Interactive TTY behavior** on the `vapor` CLI: color codes, cursor
  positioning, terminal resize, ncurses interactions.
- Third-party crate internals.
- Code that just restates a policy from `constants.rs`.

If a test's failure mode is "I typo'd a default value", skip it.

### 9.4) Per-surface scope

- `core/*` (Rust runtime, CLI, platform layer): heavy testing. No UI,
  so nothing is carved out.
- `apps/macos` (Swift): logic tests only (configuration, lifecycle
  coordinator state transitions, view-model state mapping, localization
  fallback, logger redaction). **No UI tests in Tier 1.** What the
  installed app does on the screen is Tier VM's (§9.9).
- `core/cli` (`vapor` binary): logic + shape-lock + integration tests.
  `vapor service install` / `run` / `status` round-trip in CI. **No
  interactive TTY tests.**
- Future GUI apps (Windows, Linux): same rule: logic yes, UI no.

### 9.5) Test tiers

- **Tier 1**: `./scripts/test.sh` via `test.yml` (and `workflow_call`
  in a release). Runs on every PR that changes what it covers;
  required check on `main` (`docs/ci/required-checks.md`). A draft
  runs it on Linux and Windows only (owner, 2026-12-29). Budget:
  under 5 minutes per OS on CI. Its script tests run in the jobs of
  `lint.yml` there. No commit runs it, and no pull request waits for
  a local run of it (§8.4; owner, 2026-12-29).
- **Tier 2**: `scripts/perf.sh` via `perf.yml`, a release gate and on
  demand.
  The property tests at 4 000 cases each, then one bounded soak cell
  against the release profile with the SLO checks asserted on its
  report, then the latency suite: what a user waits for, each figure
  against the budget that runs on the same class of host measured;
  next to them, each fuzz target under `cargo-fuzz`
  (`scripts/fuzz.sh`). Not a PR gate.
- **Tier S**: `./scripts/soak.sh` (the `tools/soak` driver), a
  release gate in `soak.yml` and on demand. Hours of seeded file churn on
  both sides of a real daemon, fault injection, and a model-checked
  oracle after every phase (nothing lost, nothing invented, both trees
  converged, one-way reverts honoured). The first violation freezes the
  run with the sandbox intact. Contract in
  `docs/development/soak-testing.md`; procedure in the `vapor-soak`
  skill. Never a PR gate; the workload and the model are never edited
  to make a run green.
- **Tier E2E**: `./scripts/e2e.sh` (the `tools/e2e` harness), in
  every `test.yml` OS job that runs for a PR (macOS adds `--full`, which
  installs a real LaunchAgent and is for disposable runners only;
  scenarios whose needs the host cannot meet skip by name). Locally the
  contributor runs, by name, the scenarios of the change that only a Mac
  shows (§8.4). Contract in §9.8; procedure
  in the `vapor-e2e` skill.
- **Tier VM**: `./scripts/vm.sh` (the `tools/vm` harness), run by the
  contributor: required for a change to the Mac app or its install,
  and a leg of `./scripts/release.sh`. The installer of the build,
  installed in a macOS virtual machine, with the app driven as a user
  does. Never a PR gate: a GitHub-hosted runner cannot run a macOS
  guest. `vm.yml` runs a few of its scenarios on the runner itself, for
  the macOS 26 that no guest has, by hand and never as a gate
  (coordinator, 2026-12-30). Contract in §9.9; procedure in the
  `vapor-vm` skill.

A CI job runs only what a change touches (owner, 2026-11-26). A change
to documents runs the text checks of lint. A change to the app of one
system runs the jobs of that system: macOS, Windows, or Linux. A
change to the core, the CLI, or anything that the systems share runs
everything, and so does a release. Each required check still reports
on every PR that is ready for review; a draft waits with the three of
macOS (`scripts/scope.sh`, `docs/ci/overview.md`).
A push that keeps the code of a green run of the same PR, on a `main`
that changed none of its files of code, does not repeat `test` and
`build`: `lint` and the macOS `test` job compile the rebased tree, and
`main` tests and builds it at the merge (owner, 2026-12-05). A merge that
gives `main` the very tree that the last run of the PR tested in full
repeats nothing there (owner, 2026-12-27). A release runs everything.

### 9.6) Flaky-test policy

- A test that fails intermittently on the same input is flaky.
- A scenario that fails now and then is first a suspect for a race in
  the product. Read its log and name the side that races. When that is
  the product, the product is fixed and the scenario stays as it is.
- Flaky tests block merges until fixed or removed. Retry decorators
  are banned.
- A test flagged flaky twice in two weeks is either fixed or removed.
- Removing a flaky test requires an issue describing the invariant
  that is no longer covered.

### 9.7) Platform matrix specifics

- Every trait in `core/platform` must have (a) an in-memory fake used
  by cross-OS unit tests, and (b) a native implementation on every OS
  that currently ships a surface, exercised by the trait's contract
  test in the matching OS-specific CI job (`macos-latest` today).
  `ServiceInstaller` runs its native contract in a Tier VM guest
  instead, because its jobs are real (owner, 2026-11-29), and so does
  `AppInstall`, because it removes the installed app.
- For OSes that do not currently ship a surface, a trait may be
  `unimplemented!()` or return neutral defaults on that OS. The stub
  must compile (so `cargo build --workspace` keeps succeeding on every
  OS in the CI matrix) and must be tracked in `docs/tasks/core.md`.
- `vapor service install` + `vapor run` + `vapor status` round-trip
  must pass on every OS that currently ships a surface before that OS
  is considered shipped.

### 9.8) End-to-end verification (Tier E2E)

Unit and integration tests are not the whole feedback loop. An agent
that ships a runtime-affecting change must also watch the real product
work once, end to end. Procedure: the `vapor-e2e` skill and
`docs/development/e2e-verification.md`. The invariants:

- `./scripts/e2e.sh` builds the harness (`tools/e2e`, crate
  `vapor-e2e`, a dev tool that never ships) and the shipping binaries
  (`vapor`, `vapord`), then drives the daemon black-box through the
  CLI only, never the macOS app, asserting via the `--json` commands,
  exit codes, daemon logs, the two trees on disk, and read-only
  durable-DB queries. It runs on the host it is built on; there is no
  container target.
- On a contributor's Mac only the easy scenarios run: the daemon and
  the CLI in their sandbox. A scenario or a soak cell that attaches a
  disk image or changes a volume runs in a virtual machine: a macOS
  guest (`./scripts/vm.sh --e2e`) or a GitHub-hosted runner (owner,
  2026-12-23). The harnesses ask the kernel whether the Mac is a
  virtual one, skip by name when it is not, and take no option or
  variable that changes the answer. The same check refuses `--full`.
- Every scenario runs in its own sandbox and ends with the tree
  oracle (the local root and the cloud root hold the same files) and
  log hygiene (no ERROR line, no warning it did not declare, no failed
  intent). A scenario opts out of the oracle only with a stated reason.
- Sandbox discipline is absolute: everything runs under the repo-local
  `.vapor/e2e/` directory (removed by `./scripts/clean.sh`). Tier E2E
  must never touch `~/.vapor`, install host services (LaunchAgents,
  login items), launch packaged apps, or use the network. The harness
  points `HOME` at the sandbox for every process it starts, so a
  default path cannot reach the real home.
- Required for features or fixes in `core/*` that change
  daemon/CLI-observable behavior, startup/shutdown/IPC/schema changes,
  and build changes to the shipping binaries. The pull request runs the
  whole suite, and the contributor runs, by name, the scenarios of the
  change that only a Mac shows (§8.4; owner, 2026-12-29). Not required for doc-only, UI-only, or
  test-only changes.
- When a change adds e2e-observable behavior, add a scenario for it
  under `tools/e2e/src/scenarios/` in the same change set, and run it
  once against the base commit: it must fail before the change and
  pass after. The red run counts only when it fails for the fault, and
  not for another reason. No such run switches off a guard on a
  contributor's machine: when the old code can reach the keychain,
  launchd, or a volume, it runs in a guest (§9.9). A green run of old
  scenarios proves non-regression, not the new feature.
- A scenario that asserts behavior the product does not have yet is a
  known gap: it stays in the suite marked as such, with the gap named
  in words and a task in `docs/tasks/core.md`. Weakening an assertion
  to make a run green is never acceptable. A known-gap scenario that
  passes makes the run red until its marker is removed.
- UI-affecting changes go through Tier VM (§9.9), which is where an
  agent sees the app.
- The filesystem provider is the default. Google Drive is an opt-in
  mode (`--provider gdrive`) that needs real credentials for a
  dedicated test account: never part of the default run, never in CI,
  never against the project owner's account. It runs as a leg of
  `./scripts/release.sh`, which runs the suite for every provider
  the harness knows on the release commit, before its branch is
  pushed. The scenarios with a disk image are a leg of their own
  there, in a guest.
- The dedicated test account is there to be used. An agent runs
  whatever a Drive check needs in it (the e2e leg, a Tier VM guest
  with the Internet, files made, moved, and removed in that account)
  with no question to the owner, and a change to the Google Drive
  provider, or to how the engine uses a provider's listing or feed, is
  checked with the account before it is reported as done (owner,
  2026-11-25). The sign-in of the account reaches a command on its
  stdin and never an argument, a tracked file, or a log.

### 9.9) Virtual machine verification (Tier VM)

Tier E2E never starts the Mac app, and the app cannot run on a
contributor's Mac without replacing the launchd jobs and the login item
of a real install. Tier VM tests the installed product on a Mac that is
not the contributor's: a macOS virtual machine. Procedure: the
`vapor-vm` skill and `docs/development/vm-verification.md`. The
invariants:

- `./scripts/vm.sh` builds the installer, the harness (`tools/vm`,
  crate `vapor-vm`) and its driver (`tools/vm/driver`), dev tools that
  never ship. It installs the installer, unchanged, in a macOS guest
  made with Tart from an image pinned by digest, and acts on the app
  through the accessibility API of macOS and the installed `vapor`
  CLI. The app carries no test hook (owner, 2026-11-21).
- Isolation is absolute (owner, 2026-11-21). The packaged app and the
  installer start only inside a guest. The one exception is a
  GitHub-hosted runner, a virtual Mac that is thrown away after its job
  (`vm.yml`; coordinator, 2026-12-30). A guest sees two host
  directories (the staged build, read-only, and the run's directory),
  and has no window, no sound, and no shared clipboard. A manual guest
  shows a window only when a person asked to use it by hand
  (`./scripts/vm.sh --guest --window`). A guest has no route to the
  Internet by default, and that is a default, not a ban. A run that
  tests what needs the Internet, such as sync with Google Drive,
  starts its guest with it, as a manual guest (`./scripts/vm.sh
  --guest --internet`) or as a run of the harness (owner, 2026-11-29).
  Such a test uses the dedicated test account of §9.8, never the
  owner's own, and an agent starts it without asking (owner,
  2026-11-25). The run of the harness is `./scripts/vm.sh --drive`: the
  app against Google Drive, also a leg of `./scripts/release.sh`. The
  harness changes only VMs named `vapor-vm-*`, and a checkout only its
  own.
- A run deletes every guest it made; only `--keep` leaves one, on
  request. What stays on the host is the evidence under the repo-local
  `.vapor/vm/` (removed by `./scripts/clean.sh`), one empty lock file
  and one list of who holds a place for a guest in the user's
  temporary directory, next to the lock files of the rule for heavy
  jobs (§8.4), and in Tart's store the image and
  the prepared guests that every run clones (removed by
  `./scripts/vm.sh --clean` and `tart delete`).
- The tier also runs what no contributor's Mac runs: the scenarios of
  Tier E2E that attach a disk image or install a real job
  (`./scripts/vm.sh --e2e`), the tests named `in_a_guest`, and the contracts of `ServiceInstaller`
  and `AppInstall` (owner, 2026-12-23). A test that changes the
  machine outside its sandbox goes to a guest.
- A run never downloads. `./scripts/vm.sh --setup` is the one command
  that uses the network (the guest image, 36 GB on disk). No script of
  the repository runs Homebrew: the contributor installs Tart by hand
  (owner, 2026-11-21).
- A scenario declares the guest it needs, by what it tests: a fresh
  guest for the install, a first start, a start at login, or a
  removal; the shared guest for the screens and states of the
  installed app (owner, 2026-11-21). The scenarios that share a guest
  do not depend on their order.
- Required before an agent reports as done a change under `apps/macos`
  or a change to how the app is packaged or installed, and as a leg of
  `./scripts/release.sh` (owner, 2026-11-21). For a change of the look
  and of nothing else, `./scripts/vm.sh --look` is enough: it runs the
  few scenarios that show each page, the menu with the marks of its item,
  the setup, and the questions. The whole suite then runs one time, before the release
  (owner, 2026-12-26).
- When a change adds behaviour that a user sees in the app or in the
  install, add a scenario under `tools/vm/src/scenarios/` in the same
  change set: it must fail for the fault before the change (§9.8) and
  pass after. Weakening an assertion to make a run green is never
  acceptable.
- A scenario finds a control in a window by its accessibility
  identifier (`apps/macos/Sources/VaporCore/AccessibilityID.swift`),
  and compares a text with the English catalog. A new control gets its
  identifier in the same change set.
- An agent verifies behaviour and never the look. The report of a UI
  change gives the owner the screenshots of the run and a list of what
  to judge (owner, 2026-11-21).

## 10) Pull requests, commits, and documentation

- Commit shape, message convention, and labels: the `vapor-commit`
  skill.
- The pull request from branch to merge-ready (squash, rebase on
  `main`, push, description template, CI watch, adversarial review,
  report): the `vapor-pr` skill.
- Documentation duties for every change (changelog file, root README
  Features and Configuration, the owning `docs/` file, group READMEs,
  plans, tasks, and specs, this file when a rule changes): the
  `vapor-docs` skill.

The invariants behind them:

- Do not push commits to GitHub unless the project owner explicitly asks.
  A request to open a PR covers the pushes of that PR's branch (the
  first push, the fix commits, a rebase onto a moved `main`) and
  nothing else. An explicit release request counts as asking for the
  pushes of the release flow: the release branch and, after its
  merge, the tag. It does not authorize any other push. The owner's
  approval of a coordinator's plan (`vapor-coordinate`) asks for one
  PR for each stage of that project, the stages that the coordinator
  adds later included, and for nothing else (owner, 2026-11-26), with one
  addition: an agent that may push a branch may also push `<branch>-try`,
  a second branch of the same change, only for a run of `./scripts/try.sh`.
  It opens no pull request, and the agent removes it after the run (owner,
  2026-12-29).
- Never commit, rebase, or push on `main`. Every commit reaches `main`
  through a pull request, the release-prep commit too: it goes on a
  release branch, and its tag follows the merge (owner, 2026-12-05).
  GitHub refuses a direct push to `main`. A fix that the release gate
  finds goes through a pull request like any other change (owner,
  2026-11-14). A branch that was rewritten on purpose is pushed with
  `--force-with-lease --force-if-includes`, never a bare `--force`
  (the exact command is in the `vapor-pr` skill).
- A PR has two states (owner, 2026-12-29). It opens as a draft as soon
  as the change compiles, and the review, Linux, and Windows start at
  once. When every finding is closed and both systems are green, it goes
  to "ready for review", which starts the Macs. A Mac job that waits has
  another name and is no pass, so nothing merges without the nine checks.
- A branch is one commit when its PR opens, and the PR title is that
  commit's subject. A PR merges as a squash, the only method the
  repository allows, so that subject is the commit on `main`. The
  owner merges.
- One agent can merge: the coordinator of a project
  (`vapor-coordinate`). It has the context of the whole project and
  manages the other agents, so the decision is its own. By default it
  does not merge. It can ask the owner for the permission. The
  permission holds until the session of the coordinator ends, or until
  the owner tells it to stop. No other agent ever merges (owner,
  2026-12-05).
- A PR that changes what a user sees shows it. Its description
  carries the screenshots of the change, from a Tier VM run (§9.9),
  and a video when the change moves on the screen, so the reviewer
  sees what changed. Both are optional, and a picture shows a guest
  only, never a contributor's machine (owner, 2026-11-21).
- Every PR gets one full adversarial review by reviewers that the
  agent starts and briefs (owner, 2026-11-14). It starts the moment
  the draft opens, not before, and runs while Linux and Windows test
  it, so it adds no time to the wait. The agent verifies the fixes
  itself. For now the
  reviewers run on the latest Gemini Neon model, so that a review is
  not always biased towards Claude, which implements (owner,
  2026-11-26). The other cases are in §8.12.
- A review is as deep as the change needs, and no deeper (owner,
  2026-11-26). The agent sizes it from the diff: how many reviewers,
  what each one reads, and what each one checks. A change of one line
  gets a short review of that line and of what depends on it. A large
  or risky change gets depth.
- After the review at the opening, a PR gets another review only when
  later commits change it a lot: a new area, new behaviour, or a
  rewrite of what was reviewed. That review covers only what changed
  since the first one, and repeats none of it. A small fix gets none
  (owner, 2026-11-26), with one exception: a fix on code that deletes,
  moves, or overwrites files gets one short review of only that fix
  (owner, 2026-12-23).
- No external AI reviewer runs on this repository, and none is to be
  added (owner, 2026-11-14). Such a reviewer sees the diff without the
  task or the decisions. A reviewer that the agent starts with a brief
  is the agent's own, on any model. If an external one comments on a
  PR anyway, it gets no answer and no fix. Human comments get an
  answer.
- Non-trivial feature/logic changes update the required documentation
  in the same change set, and add one line for each pull request, in
  words a user can notice (owner, 2026-11-14). The line goes into a file
  of its own under `.changelogs/`, named after the branch, and never into
  `CHANGELOG.md`. The pull request of a release puts these files into the
  section of the version there and removes them (owner, 2026-12-29). The
  release body is that section, and GitHub refuses a long one.
- In a coordinated build the coordinator takes the finished tasks out of
  `docs/tasks/`, one time a day, in one change. A stage names the tasks
  that it closes in its pull request (owner, 2026-12-29).
- Root `README.md` is product-facing and concise; detailed content
  belongs under `docs/`. Its **Features** and **Providers** sections list
  only what is available, with no heading over the list, and planned work
  stands in `docs/product/status-and-goals.md` (owner, 2026-12-31). It has
  one picture of the app (owner, 2026-12-31). **Features** stays complete
  and honest, one emoji per bullet, user outcomes over internals,
  provider-agnostic wording, "device" not "laptop", no duplicated section
  content. Its
  **Configuration** section stays current for every key, default, and
  `VAPOR_*` variable. Shortened README content moves to `docs/`, never
  disappears.
- Every `docs/<group>/` and per-platform subdirectory has a `README.md`
  entrypoint kept current in the same change set as any file added,
  removed, or renamed there. `docs/tasks/README.md` is also the
  cross-surface roadmap orchestrator.
- Non-trivial macOS UI/UX changes document the intended experience and
  its alignment with Apple design conventions; Windows follows Fluent /
  WinUI, Linux follows GNOME HIG or KDE HIG per the chosen toolkit.
- If docs are intentionally not updated, the PR description says why.
- A change that builds a spec sets the spec's status in the same change
  set.

## 10.1) Standing permissions

Collected from the rules in this file, so an agent neither stops to ask
for what is already granted nor acts on what is not.

- Without asking: run the wrapper scripts the validation ladder calls
  for (§8.4), the e2e manual sandbox, and the Tier VM manual guest;
  test with the dedicated Google Drive test account (e2e against
  Google Drive, a Tier VM guest with the Internet, as a manual guest
  by `./scripts/vm.sh --guest --internet` or as a run of the harness
  (owner, 2026-11-29), and anything in that account that a Drive check
  needs) (owner, 2026-11-25);
  read repository and PR state
  with `git` and read-only `gh` calls; write scratch files under
  `.context/` and the repo-local `.vapor/`; read `~/.vapor` to
  diagnose a failure the owner reported (`vapor-debug`); and, on a PR
  the owner asked for, push to its branch (the fix commits, a rebase
  onto a moved `main`), answer human comments, and run the adversarial
  review. A coordinator that the owner started (`vapor-coordinate`)
  also starts, steers, and stops the worker threads of its plan, after
  the owner approved the plan. A worker of that plan pushes the branch
  of its stage and opens its PR, also for a stage that the coordinator
  added later (owner, 2026-11-26). An agent that may push a branch also
  pushes and removes its `<branch>-try` for `./scripts/try.sh` (§10). The
  coordinator keeps its files under `~/.coordinator/`.
- Only when the owner asks for that specific action: push a branch,
  open a PR (the approval of a coordinator's plan asks for those of
  its stages, §10), cut or rehearse a release, use a cloud account
  other than the dedicated test account,
  install a toolchain or a tool on the contributor's machine
  (`cargo +<toolchain>` alone installs that toolchain),
  install or remove Tart (a removal with `HOMEBREW_NO_AUTOREMOVE=1`,
  so Homebrew removes nothing else), pull the guest image
  (`./scripts/vm.sh --setup`), change repository settings, release
  environments, or the action allowlist.
- Only with the owner's permission, which holds for one session: a
  coordinator merges a PR that it checked and judges ready (§10;
  owner, 2026-12-05).
- Never: merge a PR as any agent but that coordinator, push to `main`,
  launch a packaged app on the host (inside
  a Tier VM guest is that tier's job),
  run `./scripts/e2e.sh --full` on a contributor machine,
  run a `security` command or an experiment with the keychain outside a
  guest (another `HOME` does not stop the dialogs of macOS),
  run `vapor uninstall` outside a guest, except on a runtime directory
  of its own,
  attach a disk image or change a volume on a contributor's Mac for a
  test, a reproduction, or a measurement (owner, 2026-12-23; a guest
  is the place for it, §9.8),
  write to `~/.vapor` or run a test or a reproduction against it,
  use the network in a test (a Drive check with the dedicated test
  account, above, is the one exception), or run agent work on a
  provider account that is not one of the owner's personal ones
  (§8.12).
- Never go around the lanes for heavy jobs (§8.4; owner, 2026-12-23):
  no raw `cargo` or `swift` build or test, which takes no lock, and no
  end of the job of someone else to get its turn.
- Never change a setting of the contributor's machine (owner,
  2026-12-05). On a Mac: no `defaults write`, `defaults delete`, or
  `defaults import`, also not with the path of a private file, because
  `defaults` takes a path that ends in `.GlobalPreferences` as the
  global settings of the user; no `launchctl setenv`, `systemsetup`,
  `languagesetup`, `scutil --set`, `networksetup -set...`, `pmset`, or
  `tccutil`; and no script that drives System Settings. A command that
  reads a setting is fine. Work that must change a setting runs in a
  Tier VM guest (§9.9).
- Never stop a process of the contributor's machine by a pattern or
  by a name (`pkill`, `killall`), with any option. An agent stops only
  a job that its own session started, by its process id (owner,
  2026-12-23).

## 11) Definition of done

"Every shipping OS" below means the OSes currently shipping a surface.
macOS is the primary shipping OS today; Windows/Linux only count as
shipping OSes once their optional waves in `docs/tasks/README.md` have
landed.

A change is done when:

- Behavior works in happy and failure paths on every shipping OS.
- No regression of throttle/impact invariants on any shipping OS.
- Crash/restart recovery is preserved on every shipping OS.
- Observability is sufficient to explain current state/reason on every
  shipping OS.
- For changes that touch a `core/platform` trait: the native impl on
  every shipping OS passes its CI job; on non-shipping OSes the trait
  may be `unimplemented!()` but must compile and must be tracked in
  `docs/tasks/core.md`.
- Docs and contracts are updated (common docs at the top level,
  platform-specific docs under the matching `docs/<group>/<platform>/`).
- The validation ladder is green and quoted in the report
  (`vapor-validate`).

## 12) Incident playbooks (minimum)

Maintain runbooks under `docs/operations/` for:

- daemon crash loops
- auth/token refresh failures
- provider rate-limit storms
- a state database that was set aside (damage, a newer schema version)
- reconcile backlog non-convergence

Each runbook must include detection, mitigation, user-visible state, and recovery verification.

The five are in `docs/operations/incident-runbooks.md`. Release
failures have `docs/operations/release-incident-playbook.md`.

## 13) Skills index

Real files under `.agents/skills/<name>/SKILL.md`, mirrored at
`.claude/skills/<name>`. Invoke the one that matches the job; each
carries its own trigger conditions in its description.

| Skill | Invoke when |
|---|---|
| `unslop` | Writing anything a human reads: docs, comments, commit messages, replies. Always. |
| `vapor-design` | The owner asks for a feature, a change to sync semantics, or any change with more than one reasonable answer; before building one; when a change would contradict a recorded decision. |
| `vapor-validate` | Before committing a change under `core/*`, `apps/*`, or `scripts/*`; when a script run is red. |
| `vapor-e2e` | A change alters daemon- or CLI-observable behaviour; to watch a feature in the real product. |
| `vapor-vm` | A change touches the Mac app or its install; to see the installed app or reproduce a bug in it; to get screenshots of a UI change for the owner. |
| `vapor-soak` | Proving the product is safe for real data: hours of seeded churn with faults and a no-loss oracle, watched on a loop and triaged at the first violation. |
| `vapor-debug` | The daemon crashed, will not start, sync is stuck, or a status looks wrong; a bug or a failing test has no obvious cause. |
| `vapor-config` | Adding or changing a `vapor.json` key, `VAPOR_*` variable, default, path name, or launch label. |
| `vapor-provider` | Touching `core/providers` or adding a provider kind. |
| `vapor-docs` | Any non-trivial change; any file added, removed, or renamed under `docs/`. |
| `vapor-commit` | Creating commits. |
| `vapor-pr` | Opening, updating, or rebasing a pull request; watching its CI and conflicts; the adversarial review; answering a review comment; judging merge readiness. |
| `vapor-coordinate` | The owner asks to coordinate a project, to act as a coordinator, or to run work as parallel threads or stages in T3 Code. |
| `vapor-release` | The owner asks to cut or rehearse a release, or `release.yml` changes. |
