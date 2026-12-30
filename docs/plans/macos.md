# Vapor macOS app plan

Core runtime plan: `docs/plans/core.md`
CLI plan: `docs/plans/cli.md`
Execution checklist: `docs/tasks/macos.md`

## 0) Scope

This plan covers the macOS app surface only (`apps/macos`): the SwiftUI app
shell, menubar/Dock behavior, macOS-native lifecycle UX, and the macOS
distribution trust chain.

Runtime, engine, and cross-platform abstractions are owned by
`docs/plans/core.md`. The macOS app consumes the Rust-backed runtime and its
platform abstractions: it does not reimplement sync, scheduling, throttling,
or durable state in Swift.

## 1) Non-negotiables (macOS-specific)

- Native SwiftUI `.app` experience: Dock, menu bar, main window, no terminal
  dependency.
- Latest macOS target only (`26.0`).
- Distribution is script-first and CI-runnable; Xcode project/workspace is an
  optional debugging convenience, never the release source of truth.
- `Vapor.app` is the single distributable package and must embed four
  executables:
  - `Contents/MacOS/Vapor` (app)
  - `Contents/MacOS/vapord` (daemon)
  - `Contents/Helpers/vapor` (CLI: kept out of `Contents/MacOS/`
    because the default macOS filesystem is case-insensitive and
    `vapor` would collide with `Vapor`)
  - `Contents/Helpers/vapors` (supervisor)
- Runtime daemon launch targets the bundled binary only
  (`Contents/MacOS/vapord`; the bundled CLI resolves it first as a
  sibling, then at `../MacOS/vapord`), never a global install path.
- Autolaunch at login is on by default and restores Vapor as a menubar-only
  surface (no automatic main-window presentation).
- Closing the main window is a UI action only; `vapord` keeps running.

## 2) Product architecture (macOS surface)

1. **SwiftUI app (`apps/macos`)**
   - Onboarding, profile management, provider auth UI, root folder selection.
     The first run asks before it creates: the provider for the first
     profile, sign-in when the provider needs it, the two roots, the
     sync mode, start at login, and the speed of the first sync. Until
     the user presses Start, the install
     is unconfigured: no job and no login item is registered, and no
     folder is made.
     The filesystem provider is the CLI's and the test suite's default,
     never the app's assumption.
   - Settings UI (app-global + per-profile overrides).
   - Menubar status: the mark has a sign for the worst state of the
     profiles. The states and their order are in `apps/macos/README.md`
     ("The states").
   - Controls: `Pause`/`Resume`, `Sync Now`, the one action that the
     state needs, and Help for what went wrong.
   - Home: the state of the selected profile in a few words, its two
     folders, and what synced today.
   - Activity: the recent events of the selected profile, newest
     first, as the daemon holds them. The app writes none of them down,
     so a daemon that starts again starts an empty list.
   - Analytics: how Vapor does, in five questions. The core computes
     every number and every verdict; the app words and draws them.
   - Review: the questions of the selected profile, answered with
     a button. The CLI and the daemon decide what an answer does and say
     which one has no undo; the app confirms that one first.
   - Trash: what Vapor removed for the selected profile, with a
     Restore for each item and one Empty that asks first, once for each
     place, where the sync mode allows them. The CLI moves and deletes,
     and says what the mode allows; the app names the item and the
     place.
   - Consumes Keychain via macOS-native APIs (production `SecretStore`
     implementation in `core/platform/secrets/macos.rs`).
   - Invokes the Rust-backed lifecycle layer (`core/lifecycle`) for
     autolaunch install, daemon start/stop, supervision, and crash-loop
     state by running the bundled `vapor` CLI (`Contents/Helpers/vapor`)
     as a subprocess (`vapor service … --json`); no lifecycle policy in
     Swift.
2. **Rust daemon (`vapord`)**, see `docs/plans/core.md`.
3. **Shared runtime/platform layer**, see `docs/plans/core.md`.

## 3) Auto-launch and lifecycle

- Default ON. The jobs and the login item come with the first profile:
  Start of the setup in the app, or `vapor init`.
- Implemented via `core/platform/service::macos`:
  `~/Library/LaunchAgents/sh.arn.vapor.daemon.plist` + `launchctl bootstrap /
  kickstart / bootout`, with optional `SMAppService` registration surfaced
  through the Swift app for login-item UX.
- `RunAtLoad=true`, `KeepAlive=false`. Restart decisions are owned by
  `core/lifecycle::CrashLoopGuard`; `launchd` is intentionally passive.
- Full plist policy, backoff schedule, and validation scenarios live in
  `docs/operations/macos/launchagent-policy.md`.
- Toggle semantics:
  - ON: enable launch mechanism and ensure daemon running.
  - OFF: disable launch mechanism; optionally stop daemon now.

## 4) App component model and lifecycle semantics

- **Main window** (`Window` single-instance scene): the whole UI;
  Dock-visible while open. A sidebar with the places in a fixed order:
  Home, Review while a question waits, Activity, Analytics, Trash, and
  Settings, and at its bottom the profile switcher. Every place shows the
  selected profile. How it looks and why:
  `docs/specs/2026-12-26-mac-app-redesign.md`.
- **Menubar** (`NSStatusItem` with a small window of the app): always-on quick
  status and control surface while the app process is running; owns
  `Open` and `Quit`.
- **Daemon** (`vapord`): independent runtime; keeps running when the UI
  window is closed; ships at `Contents/MacOS/vapord`.

Behavior invariants:

- Auto-launch at login starts `vapord` and restores Vapor as menubar-only.
- Closing the main window closes UI + removes Dock presence; daemon and
  menubar stay alive.
- Reopening from menubar focuses the existing main window when present, or
  restores it when closed; never starts a duplicate window.
- Quitting from menubar performs full shutdown (stop daemon, then terminate
  app process). The daemon installs platform-native shutdown handlers so
  `launchctl kill TERM` exits the tick loop at the next tick boundary.
- Crash-loop protection is owned by `core/lifecycle` (not `launchd` and
  not Swift): the supervisor job that every install registers runs
  `vapor service check` every 30 seconds and within a second of a
  daemon exit, ends a daemon that gives no answer for 30 seconds, the app's
  `DaemonHealthMonitor` reads the result with `vapor service status`
  and restarts nothing, and crash counters/backoff/pause persist in
  `<vapor_dir>/state/lifecycle.json`. After 5 consecutive unclean exits
  within 10 minutes the guard enters `CrashLoopPaused` and the app
  surfaces a reasoned menubar diagnostic; the user must acknowledge (the
  menubar action invokes `vapor service acknowledge`) to resume.

## 5) Native app bundle and distribution foundation

Script-first packaging that produces `Vapor.app` and its installer without
Xcode archive flow.

### 5.1 SwiftUI app entry

- `@main struct VaporApp: App` is the executable entry; no CLI-style
  `main.swift` conflict.
- Starter UI is native by default (window structure + toolbar/menu command).
- Startup orchestration lives in callable app-core functions invoked from app
  lifecycle hooks so the app window launches fast and daemon bootstrap stays
  asynchronous.

### 5.2 Deterministic packaging (`apps/macos/scripts/package.sh`)

Ordered steps:

1. Build release binary via SwiftPM.
2. Build the `vapord`, `vapor`, and `vapors` release binaries via `cargo`.
3. Create `dist/Vapor.app/Contents/{MacOS,Helpers,Resources}`.
4. Copy `Vapor` and `vapord` into `Contents/MacOS/`, and `vapor` and
   `vapors` into `Contents/Helpers/`; set execute permissions; assert all
   four exist and are executable.
5. Generate `Info.plist` with bundle metadata (`CFBundleShortVersionString`
   from root `VERSION`; `CFBundleVersion` from an Apple-valid mapping;
   `VaporVersion` + `VaporGitCommit` for provenance;
   `LSMinimumSystemVersion=26.0`).
6. Compile the Icon Composer document `assets/macos/Vapor.icon/` with
   `actool` into `Contents/Resources/Assets.car` (macOS 26 renders it;
   `CFBundleIconName` names it), and pack `assets/macos/Vapor.iconset/`
   into `Vapor.icns` with `iconutil` as the flat fallback behind
   `CFBundleIconFile`, after checking every slot is present at its pixel
   size.
7. Sign (ad-hoc default; Developer ID + hardened runtime when
   `VAPOR_SIGN_IDENTITY` is set), with no entitlement on any
   executable.
8. Validate (`plutil`, `codesign --verify`, and
   `verify-entitlements.sh`, which fails on an entitlement).
9. When `VAPOR_NOTARY_PROFILE` is set: notarize the app, read Apple's
   answer, staple, and check the stapled app (`stapler validate`,
   `spctl`).
10. Build the installer `dist/Vapor-macos-arm64.pkg`: `pkgbuild` puts
    the app under `/Applications`, not relocatable and with no version
    check, with the `postinstall` script that links
    `/usr/local/bin/vapor` to the CLI in the app; `productbuild` wraps
    it in a distribution that refuses an Intel Mac and a macOS below
    `MIN_MACOS`, and signs it when `VAPOR_INSTALLER_SIGN_IDENTITY` is
    set.
11. When `VAPOR_NOTARY_PROFILE` is set: notarize the installer, staple
    it, and check it (`stapler validate`, `spctl -t install`).

`apps/macos/scripts/verify-package.sh` checks what is in the installer.
With `--install`, on a CI runner only, it installs it and checks the
app, the link, and that the CLI finds the daemon through the link, then
that it replaces a newer app.

The app name, the executable name, and the bundle identifier are fixed
in the script (`AGENTS.md` §2.2). Environment inputs:

- `MIN_MACOS` (default `26.0`)
- `ICON_DOCUMENT` (default `assets/macos/Vapor.icon`)
- `ICONSET_DIR` (default `assets/macos/Vapor.iconset`)
- `DIST_DIR` (default `dist`)
- `VAPOR_SIGN_IDENTITY` (optional; Developer ID Application)
- `VAPOR_INSTALLER_SIGN_IDENTITY` (optional; Developer ID Installer;
  set with `VAPOR_SIGN_IDENTITY` or not at all)
- `VAPOR_NOTARY_PROFILE` (optional; presence enables notarization)

### 5.3 Distribution trust chain (macOS)

Full policy in `docs/operations/macos/distribution-trust-chain.md`.

- Code signing (Developer ID Application) for all four executables,
  and (Developer ID Installer) for the installer.
- Hardened runtime enabled for distributable binaries.
- Notarization + staple required for release artifacts.
- No entitlement on any executable; every package build checks it.
- GitHub Environment `release-macos` holds signing/notarization secrets.

### 5.4 Build-script and CI integration

- `./scripts/build.sh package` drives `apps/macos/scripts/package.sh`.
- Packaging path is non-interactive and CI-friendly.
- Fail-fast with clear errors when notarization is requested without
  credentials.
- Xcode debugging via `apps/macos/Package.swift` is optional and does not
  gate distribution.

## 6) Localization (macOS)

- UI copy catalogs at `assets/locales/*.json` are synced into
  `apps/macos/Sources/VaporCore/Resources/locales/*.json` before
  Swift build/test/package via `scripts/swift/resources.sh` (or the
  cross-stack orchestrator `scripts/resources.sh`).
- `language` (persisted in `vapor.json`) defaults to `en` with English
  fallback when the requested catalog is unavailable.
- Missing translation keys in non-English catalogs fall back deterministically
  to English.

## 7) Definition of done (macOS milestones)

- UI behavior validated on clean macOS host for happy + failure paths
  (the behaviour by Tier VM in a macOS virtual machine, the look by
  the project owner; see §7.1).
- Window-close vs menubar-quit vs daemon-stop semantics pass automated
  logic coverage (see §4) via `AppLifecycleCoordinator` state transitions.
- `dist/Vapor.app` always embeds `Contents/MacOS/Vapor`,
  `Contents/MacOS/vapord`, `Contents/Helpers/vapor`, and
  `Contents/Helpers/vapors`; runtime launch resolves the bundled binaries only.
- Signed + notarized path works end-to-end when credentials are supplied.
- `AGENTS.md` invariants for throttle discipline, durability, and low-impact
  goals are preserved: validated via the core runtime's platform-native
  sampler/installer implementations.

## 7.1) Testing scope (macOS app)

Logic tests only. The full policy lives in `AGENTS.md §9` and
`docs/architecture/testing-strategy.md`; the macOS-specific scope is:

- **Tested**: configuration parsing + normalization (`VaporConfiguration`),
  `AppLifecycleCoordinator` state transitions, `AppShellViewModel` state
  mapping, localization fallback, `StructuredLogger` redaction,
  `VaporPaths` resolution, `VaporBundleLayout` validation, the Swift shim
  over `core/lifecycle` (`VaporCLIServiceController` JSON decoding, the
  `DaemonLifecycleManager` facade, the reads of `DaemonHealthMonitor`
  on an injected clock), and what each action of the user asks of the
  CLI and shows when the CLI refuses.
- **Not tested**: SwiftUI view rendering, menubar layout, Dock
  transitions, window focus, keyboard handling, animation timing,
  accessibility audit. No unit test covers them: Tier VM proves what
  the installed app does on the screen, and the project owner judges
  how it looks.

Lifecycle *policy* tests live with the Rust `core/lifecycle` crate; the
Swift-side `DaemonLifecycleManagerTests` covers only what Swift still
owns (delegation order, outcome mapping, login-item coupling) rather
than duplicating the Rust policy tests.

## 8) Doc deliverables tied to this plan

- `docs/architecture/macos/app-lifecycle.md`: macOS lifecycle semantics.
- `docs/operations/macos/launchagent-policy.md`: plist policy + crash-loop
  interaction + validation scenarios.
- `docs/operations/macos/distribution-trust-chain.md`: signing + notarization
  + entitlements + rollback.
- `apps/macos/README.md`: local build/package/signed/notarized commands.

## 9) Items moved to the core plan

The following items used to live in the macOS plan and now belong to
`docs/plans/core.md` because they are platform-agnostic runtime or lifecycle
work:

- The full sync pipeline (FS watching, debounce, scheduler, throttle, storm
  handling, durable queue, reconcile, retry, backpressure): all inside
  `core/daemon`.
- Bidirectional sync mechanics (self-write cache, op-id correlation,
  remote-to-local apply, provider cursor): all inside `core/daemon` +
  `core/providers`.
- Conflict policy, deletion semantics, deviceId derivation:
  `core/daemon` + `core/shared`.
- Multi-profile model + override resolution: `core/daemon` + `core/shared`.
- User resource budgets, idle boost: `core/daemon`.
- Provider-system extensibility: `core/providers`.
- Google Drive provider: `core/providers`.
- IPC contract schema (previously "XPC contracts"):
  `docs/architecture/ipc-contracts.md`.
- LaunchAgent install/start/stop logic: `core/platform/service::macos`.
- Crash-loop guard + daemon lifecycle orchestration: `core/lifecycle`.
