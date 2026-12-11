# macOS App Lifecycle

## Core architecture

- SwiftUI app (`apps/macos`)
  - Onboarding, provider auth, root selection, settings, diagnostics,
    menubar state.
  - Auto-launch toggle and daemon control surface (delegates to
    `core/lifecycle` by invoking the bundled `vapor` CLI at
    `Contents/Helpers/vapor` as a subprocess: `vapor service …
    --json`; Swift keeps no lifecycle policy).
- Rust daemon `vapord` (`core/daemon`, registered as a per-user LaunchAgent)
  - Fs-watch ingestion, debounce/coalescing, scheduler, throttle controller.
  - Durable queue/state, retries, deferred reconcile, provider execution.
- Platform layer (`core/platform`)
  - Native macOS implementations for `FsWatcher` (FSEvents),
    `ServiceInstaller` (launchd + SMAppService), `SecretStore` (Keychain),
    `PlatformMetricsSampler` (IOKit / NSProcessInfo), `IdleNotifier`
    (CGEventSource), `FilesystemCapabilities` (xattr), `ProcessSupervisor`
    (SIGTERM/SIGINT), `TrashBin` (`NSFileManager`).
- Provider modules (`core/providers`)
  - The filesystem provider (a local directory playing the cloud side)
    is the default and the reference implementation every
    provider-neutral mechanic was validated against.
  - The Google Drive provider is selected by `provider = "gdrive"` and
    keeps its tokens in the login keychain through the platform
    `SecretStore`.
  - A profile the daemon has suspended gets a provider that refuses
    every call. A stub provider exists for tests. Neither is selectable
    from configuration.
  - Additional adapters (for example iCloud, S3, R2, Proton Drive) come
    through extensibility hardening and are not part of the first release.
- IPC boundary
  - Transport-agnostic status/control API between app and daemon with
    shared contracts in `docs/architecture/ipc-contracts.md`. The macOS
    transport is a Unix domain socket by default (see
    `docs/architecture/macos/ipc-transport.md`).

## Runtime components

- **Main app window** (`Window` single-instance scene)
  - Primary configuration and diagnostics UI.
  - Dock-visible while the window is open.
- **Menubar component** (`MenuBarExtra`)
  - Always-on quick status and control surface while the app process is
    running.
  - Owns user-facing lifecycle actions (`Open Vapor`, `Quit Vapor`).
- **Background daemon** (`vapord` LaunchAgent)
  - Independent runtime for sync execution and durability.
  - Keeps running when only the UI window is closed.
  - Ships inside the same `Vapor.app` bundle at `Contents/MacOS/vapord`.

## Expected lifecycle behavior

- Auto-launch at login starts `vapord` and keeps Vapor as a menubar surface
  without opening the main window.
- Closing the main window closes the UI and removes Dock presence.
- Closing the main window does not stop `vapord` and does not remove
  menubar status/control.
- Reopening from menubar focuses the existing main window when present, or
  restores it when closed.
- A browser sign-in that the user started from the app and that ends well
  does the same, so the app is in front of the browser again.
- Quitting from menubar performs full shutdown semantics (stop daemon,
  then terminate app process). The daemon installs SIGTERM/SIGINT handlers
  via `core/platform/process::macos` so `launchctl kill TERM` (or Ctrl-C
  in dev) exits its tick loop cleanly at the next tick boundary.
- The end of the app ends the browser sign-ins that still wait for the
  user.
- Crash-loop protection is owned by `core/lifecycle::CrashLoopGuard`
  (not `launchd`, and not Swift: the app only relays outcomes). Crash counters, backoff, and pause
  persist in `<vapor_dir>/state/lifecycle.json`, so they survive
  process restarts and are shared across surfaces. The supervisor job
  that every install registers runs `vapor service check` every 30
  seconds, so unexpected daemon exits are detected and routed through
  the guard with the app open or closed. The app's
  `DaemonHealthMonitor` reads the result with `vapor service status`
  (the section below), and restarts nothing. After 5
  consecutive unclean exits within 10 minutes the guard enters a
  durable `CrashLoopPaused` state, stops attempting auto-restart, and
  the app surfaces a reasoned diagnostic to the menubar; the user must
  acknowledge before automatic restarts resume. The menubar action
  invokes `vapor service acknowledge` and then `vapor service
  bootstrap`, the start that the pause held back. The pause outlives
  Quit Vapor: an app that starts again shows it, and the supervisor
  never starts a daemon that was stopped on purpose. Pause and crash counters are
  reported by `vapor service status [--json]`. See
  `docs/operations/macos/launchagent-policy.md` for the full backoff
  schedule, plist policy, and validation scenarios.

## When the app reads the daemon

One read is `vapor service status --json` and, when the daemon runs,
`vapor status --json`. `DaemonHealthMonitor` owns the moments:

- **At the start of the app**, once its launchd job is registered.
  Until the first answer the menu and the Dashboard show `Checking`,
  with no provider, because nothing is known yet.
- **After each action** that the app starts: Sync now, Restart sync,
  Sign In, the start-at-login toggle, and the acknowledge action of a
  crash loop.
- **On a timer**, 30 seconds after the last read
  (`VaporConstants.Daemon.healthTickIntervalSeconds`), for a change
  that came from elsewhere: a terminal, an edit of `vapor.json`, the
  supervisor.

The first read after an action can come too early: a daemon that just
started does not answer yet. The monitor then reads again after 1, 2,
4, 8, and 8 seconds, and stops as soon as the daemon shows where it
arrived. Two bounds end it: five more reads, and 25 seconds
(`followUpReadsMax`, `followUpWindowSeconds`). A newer action takes
the place of the reads that still wait.

An action that the CLI refuses shows the CLI's own message at the
place of the action: under its button or toggle, and in the menu. A
start or a restart that the crash-loop guard holds back is a failure
too, although the command ends with no error. The state itself always
comes from a read of the daemon, never from the failure of an action.

The message goes when the user starts another action. It also goes
when a read shows that what failed has happened after all:

| Failed action | The read that ends its message |
|---|---|
| the start of the daemon with the app | a daemon answers |
| Restart sync | a daemon answers again after a read with no answer |
| Start Vapor at login, Disable auto-launch and stop now | the setting changed |
| Acknowledge and resume | the pause is over |
| Sync now | a scan runs |
| Sign In | that profile no longer waits for a sign-in |

Each profile has its own Sign In, and more than one can fail. So that
message shows at the button of its profile, and another action leaves
it: only a new sign-in of that profile, or the read in the table, ends
it.

A setting that could not be written keeps its message until the next
action, because no read of the daemon speaks of it.
