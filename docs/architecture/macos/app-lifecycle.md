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
- **Menubar component** (`NSStatusItem` with a native `NSMenu`)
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
- A start of Vapor while it runs (Finder, Spotlight) opens the main
  window the same way. A start at login opens none.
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
  bootstrap`, the start that the pause held back. The supervisor would
  do that start as well, at its next check, and the user waits for it
  now. The pause outlives Quit Vapor: an app that starts again shows
  it. Pause and crash counters are reported by `vapor service status
  [--json]`. See `docs/operations/macos/launchagent-policy.md` for the
  full backoff schedule, plist policy, and validation scenarios.

## When the app reads the daemon

One read is `vapor service status --json` and, when the daemon runs,
`vapor status --json`. `DaemonHealthMonitor` owns the moments:

- **At the start of the app**, once its launchd job is registered.
  Until the first answer the menu and the Dashboard show `Checking`,
  with no provider, because nothing is known yet.
- **After each action** that the app starts: Sync now, Pause sync,
  Resume sync, Start sync, Restart sync, Sign In, the start-at-login
  toggle, and the acknowledge action of a crash loop.
- **When the menu or the main window opens**, so that a person who
  looks sees the state of now.
- **On a timer**, 30 seconds after the last read
  (`VaporConstants.Daemon.healthTickIntervalSeconds`), for a change
  that came from elsewhere: a terminal, an edit of `vapor.json`, the
  supervisor.

The status counts the open questions and does not hold them, and it
has no row for a profile that is switched off. So a read also asks for
`vapor decisions list --json` when the counts of the questions changed,
and for `vapor profiles list --json` while the daemon runs no profile.
Both are asked again when the menu or the window opens. The timer finds
no change on a quiet device, and its read stays at two processes.

The first read after an action can come too early: a daemon that just
started does not answer yet. The monitor then reads again after 1, 2,
4, 8, and 8 seconds, and stops as soon as the daemon shows where it
arrived. An action waits 23 seconds for its effect
(`effectWaitSeconds`), and the timer goes on from there.

All the actions that wait share these further reads. Each read looks
for the effect of every one of them, and a new action that has to wait
starts the delays again. No 25 seconds have more than five further
reads, however many actions wait (`followUpReadsMax`,
`followUpWindowSeconds`), so after five of them the next one can come
later. The end of one action leaves the others waiting.

A read can be on its way when an action ends. It shows the daemon as it
was before, so the app drops it and takes the read that the action
asked for.

An action that the CLI refuses shows the CLI's own message at the
place of the action: under its button or toggle, or as the second line
of its menu item. A start or a restart in the crash-loop pause is a
failure too, although the command ends with no error, because only the
user ends the pause. A start that the guard holds for some seconds is
not a failure: the supervisor does it when the wait ends, and the state
says `Checking` and how long the start waits. The state itself always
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
| Pause sync, Resume sync | the profile is paused, or is not paused any more |
| Sign In | that profile no longer waits for a sign-in |

Each profile has its own Sign In, and more than one can fail. So that
message shows at the button of its profile, and another action leaves
it: only a new sign-in of that profile, or the read in the table, ends
it.

A setting that could not be written keeps its message until the next
action, because no read of the daemon speaks of it.
