# apps/macos

SwiftUI macOS application surface for `vapor`.

Responsibilities:

- onboarding and settings UX
- menubar status and controls
- provider auth orchestration UI
- Keychain integration
- daemon lifecycle and auto-launch controls
- sync filtering preferences (for example `.gitignore` ingestion)
- native app lifecycle and script-first distribution packaging

Current implementation notes:

- Daemon lifecycle is delegated to the Rust core: the app invokes the bundled `vapor` CLI (`Contents/Helpers/vapor`), and all lifecycle policy (autolaunch persistence, crash-loop backoff and pause, supervision) lives in `core/lifecycle` behind `vapor service`. The app restarts nothing: the supervisor job that every install registers does, and the app reads the health from `vapor service status`.
- `VaporCore` includes `DaemonLifecycleManager` as a thin facade over the `LaunchAgentControlling` seam: it owns only serialization (one lifecycle operation at a time) and login-item registration; zero lifecycle policy lives in Swift.
- `VaporCore` includes `VaporCLIServiceController`, the default `LaunchAgentControlling` implementation: it runs `vapor service <cmd> --json` as a subprocess and decodes the stable JSON contract rendered by `core/cli/src/commands/service.rs`.
- `VaporCore` includes `DaemonHealthMonitor`, which reads `vapor service status` and, when the daemon runs, `vapor status --json`: at the start of the app, after each action of the user, and 30 seconds after the last read (`VaporConstants.Daemon.healthTickIntervalSeconds`). So the app shows what the supervisor found and did; it restarts nothing. When each read happens and what bounds the reads after an action: `docs/architecture/macos/app-lifecycle.md`.
- `VaporCore` includes `AppLifecycleCoordinator` for app-window/menubar lifecycle actions (Dock presence, daemon stop on quit).
- `VaporCore` includes `VaporConfigurationStore` + `VaporPaths` for runtime directory resolution and `vapor.json` persistence. A load writes nothing, and a save writes only the keys that the user changed, so a default that a later build improves reaches an install that never changed that setting.
- `VaporCore` includes `VaporLocalizationStore` for JSON-catalog UI copy lookup with device-language selection and English fallback.
- Locale catalogs (`assets/locales/*.json`) and the menu bar image (`assets/macos/menubar/VaporMenuBarTemplate*.png`) are mirrored by `scripts/swift/resources.sh` into `Sources/VaporCore/Resources/` before every Swift build, test, and package run; the mirror is gitignored. `VaporResourceBundle` finds that bundle at runtime for both the localization store and the menu bar icon.
- The LaunchAgent plist and `launchctl` interaction are owned by the Rust `NativeServiceInstaller` (`core/platform`), reached through `vapor service`; no Swift code writes the plist.
- `AppShellViewModel` uses lifecycle defaults backed by `VaporCLIServiceController` and `SMAppService.mainApp` integration to restore Vapor at login in menubar-only mode.
- The Settings window covers `autoLaunch` (Start at login), `useGitignore`, `useVaporignore`, `preIgnoreRules`, `postIgnoreRules` (one rule per line in the editor, a list in the file), and `language`, persisted in `vapor.json`; every other key is set with `vapor config set` or in the file. The running daemon applies ignore toggles and rules within a few seconds; roots, provider and profile changes need a restart, which the daemon reports in status and the app offers as "Restart sync" (the LaunchAgent environment carries only `VAPOR_DIR` and `VAPOR_ENV`; no environment variable overrides a `vapor.json` key).
- The daemon creates a sync folder only on a profile's first contact with it, and a profile exists only when the user set its two folders. With no usable profile the daemon stays up and reports the run state `unconfigured`; the app shows that as paused, with the daemon's reason, until the first-run flow exists (`docs/tasks/macos.md`). `vapor init` in a terminal sets the install up; the installer puts `vapor` on the `PATH`.
- The Dashboard and the menu show the state that the last read found (idle, syncing, throttled, suspended, paused, stopped, error), with the daemon's reason. Before the first answer they show `Checking`, with no provider. `SyncSurfaceState.from(_:)` maps a read to that state.
- An action that the CLI refuses shows the CLI's message where the user started it: under the button or the toggle, and in the menu. `AppShellViewModel.perform` runs each action on a background queue, reports its failure as an `ActionFailure`, and asks for a read. The text comes from the last `vapor: ...` line that the command wrote to stderr.
- The menu bar mark has two faces. AppKit tints the template mark for the menu bar appearance; while `AppShellState.needsUserAction` holds (a profile that needs a new sign-in to its provider, a parked question, an unresolved conflict, a crash-loop pause, a blocked login item, a restart-required setting, an unreadable config file, a daemon that did not start with the app, or the Error state the status text labels "Action required") the app shows the same mark filled with the brand colour (`VaporConstants.Brand`, Aerospace International Orange) as a non-template image, and the menu names the waiting questions and conflicts with the CLI commands that answer them. `MenuBarIcon.attention(from:)` rasterises that face once per scale from the template at launch.
- Under Error or Paused the status detail is the daemon's own run-state reason (`run.reason` in `vapor status --json`, which the daemon picks: a suspension first, otherwise the first profile in that state that gives one), such as a cloud root it cannot ensure, in place of the throttle reason. While the whole-scope scan waits or runs, the detail is the scan's own line (`reconcile.detail` from `vapor status --json`), so a device that is too hot to scan says so instead of looking stuck. `AppShellState.syncDetail(for:status:)` is the one place that ranks the three.
- `Sync now`, in the menu and on the Dashboard, runs `vapor reconcile --json`: a whole-scope scan is queued at once and deferred work is released. The button keeps the label Sync now; `reconcile` is the command behind it. While sync is suspended, the Dashboard adds one line that says when a waiting scan starts. The control is shown only while the daemon answers status.
- A profile whose provider refused the sign-in (`signInRequired` on its `vapor status --json` row) shows a notice on the Dashboard and in the menu: that Vapor needs to sign in to the provider again, that the queued changes wait, and a `Sign In…` button. With more than one profile each has its own line, with its name and its own button.
  - The button runs `vapor auth login --profile <id> --browser` from the bundled CLI, away from the queue of the other actions, because a person can take minutes in the browser. While the command waits the notice says so, and the button stays active as `Sign In Again…`: a press ends the command that waits and starts a new one. The app lets the CLI end the wait, after 30 minutes. A sign-in that fails shows its reason under the button of its profile.
  - When the command ends well, the main window opens in front of the browser, and the app reads the daemon until it no longer asks for that sign-in, within the bounds of the reads after an action. The daemon notices a new sign-in at its next root check, up to 15 seconds later. Until then the notice says that the sign-in is stored and that sync starts again soon, so the app never claims more than the daemon confirms.
  - `Quit Vapor` ends a sign-in that still waits.
  - The ellipsis follows the HIG rule for a button that needs more input before the action completes; the input happens in the browser, where Google's consent page belongs.
- `Restart sync` acts on the registered LaunchAgent only. With Start Vapor at login off there is none, and in a crash-loop pause no start works; the control is disabled for both (`AppShellState.canRestart`). A restart that the crash-loop guard holds back shows how long to wait. A `not-installed` answer from `vapor service restart` leaves the surface at Stopped rather than Error.
- The app never writes `cloudRoot` unless the user set one. Neither root has a default: the suggestion for each provider comes from `vapor profiles add`.
- Settings/config surface includes `language`, which defaults UI copy to English and falls back to English again if a requested catalog is unavailable.
- Malformed `vapor.json` is preserved in place and surfaced as an actionable app diagnostic. The app shows in-memory defaults for the settings it edits, and the daemon syncs nothing until the file is fixed or replaced.
- Runtime/config/log/state paths now use restrictive local permissions, and app logging shares the same centralized redaction rules used for sensitive metadata.
- Startup performs daemon lifecycle bootstrap asynchronously so app window launch stays responsive.
- Menubar provides only real lifecycle controls: `Open Vapor` restores Dock/window surface, auto-launch toggle updates persisted state, and `Quit Vapor` requests daemon stop before app termination.
- Distribution artifacts are produced by `apps/macos/scripts/package.sh` (source of truth for app packaging, signing, and optional notarization).
- `Vapor.app` bundles three executables: `Contents/MacOS/Vapor` (app), `Contents/MacOS/vapord` (daemon), and `Contents/Helpers/vapor` (CLI); `package.sh` builds, copies, signs, and asserts all three. The CLI lives in `Contents/Helpers/` because the default macOS filesystem is case-insensitive, so `vapor` cannot sit next to `Vapor`; the CLI resolves `vapord` first as a sibling, then at `../MacOS/vapord`.
- Bundle identifier baseline is `sh.arn.vapor`.
- The app icon has two sources, both documented in `assets/README.md`: `package.sh` compiles the Icon Composer document `assets/macos/Vapor.icon/` with `actool` into `Contents/Resources/Assets.car` (what macOS 26 renders, with `CFBundleIconName` in the Info.plist) and packs `assets/macos/Vapor.iconset/` into `Vapor.icns` with `iconutil` as the flat fallback behind `CFBundleIconFile`. The same `actool` call compiles `assets/macos/Vapor.xcassets/`, whose `AccentColor` set is the brand orange, and the Info.plist names it in `NSAccentColorName`, so the packaged app's controls take the brand colour whenever the user's system accent is the default multicolour (a user who picked another accent keeps theirs, as the HIG expects). The menu bar status item shows the template mark from `assets/macos/menubar/`, tinted by AppKit for the current appearance.

## Source layout

One file for each feature, so that two changes to two features do not
meet in one file.

| Path | Holds |
|---|---|
| `Sources/VaporCore/` | state, configuration, localization, and the calls to the `vapor` CLI; no view |
| `Sources/VaporShell/` | `AppShellViewModel`, with one extension file for each group of actions; only this target can write the state |
| `Sources/Vapor/` | the app itself, the main window, and the menu bar item |
| `Sources/Vapor/Dashboard/`, `Diagnostics/`, `Settings/`, `MenuBar/` | the parts of the window and the menu, one view for each control group |
| `Sources/Vapor/Notices/` | the messages that the Dashboard and the menu share, one file for each |
| `Tests/VaporCoreTests/`, `Tests/VaporAppTests/` | the logic tests: of `VaporCore`, and of `VaporShell` and `Vapor` |
| `Tests/VaporTestSupport/` | the fake of the CLI calls that both test targets use; in no product |

## App component model and lifecycle semantics

- Main window and menubar are separate app surfaces with different lifecycle responsibilities.
- Main window:
  - Hosts full UI (`ContentView`, settings, diagnostics).
  - Closing window should fully close UI and remove Dock presence.
- Menubar (`MenuBarExtra`):
  - Remains available after main window closes.
  - Shows status/control actions, including reopen (`Open Vapor`) and full quit (`Quit Vapor`).
  - `Open Vapor` should focus the existing main window when already open (no duplicate windows).
- Login startup:
  - Restores Vapor as menubar-only (no automatic main window presentation).
- Daemon (`vapord`):
  - Must remain running when the main window is closed.
  - Full daemon shutdown should happen only on explicit quit/stop flows, not on window close.

macOS-specific implementation phases map to `docs/tasks/macos.md`. The
underlying runtime phases (core engine, platform abstractions, lifecycle
migration, CLI) live in `docs/tasks/core.md` and `docs/tasks/cli.md`.

## Testing

Logic tests only. Configuration parsing, lifecycle coordinator state
transitions, view-model state mapping, localization fallback, logger
redaction, paths, bundle layout are all covered in
`apps/macos/Tests/VaporCoreTests/` and `Tests/VaporAppTests/`. **No
SwiftUI view rendering tests, no menubar layout tests, no Dock
transition tests, no keyboard-focus tests** in this suite. Policy:
`AGENTS.md §9`; full rationale:
`docs/architecture/testing-strategy.md`.

What the installed app does on the screen is tested by Tier VM
(`./scripts/vm.sh`, `docs/development/vm-verification.md`), in a macOS
virtual machine. It finds a control in a window by its accessibility
identifier, so a new control gets one in
`Sources/VaporCore/AccessibilityID.swift`. How a screen looks is
judged by the project owner.

## Local dev

- Build: `swift build --package-path apps/macos`
- Test: `swift test --package-path apps/macos`
- Runtime root override: `VAPOR_DIR=/path/to/vapor swift run --package-path apps/macos Vapor`

## Logging

- Runtime root is `VAPOR_DIR` (`~/.vapor` by default, `./.vapor` under repo scripts/tests).
- App configuration file: `<vapor_dir>/vapor.json`
- Structured app logs: `<vapor_dir>/logs/vapor.log`
- Reserved state/db location: `<vapor_dir>/state/vapor.sqlite`
- Log line format: `{timestamp} [{level}] ({component}): {message}. key=value ...`
- Runtime log level override: `VAPOR_LOG_LEVEL` (`debug`, `info`, `warning`, `error`)
- Default log level:
  - `VAPOR_ENV=dev`: `debug`
  - `VAPOR_ENV=prod` (or unset): `info`

## Package app (local)

- Direct packaging: `apps/macos/scripts/package.sh`
- Via repo build: `./scripts/build.sh package`
- Outputs: `dist/Vapor.app`, and the installer
  `dist/Vapor-macos-arm64.pkg`, which is the release asset. The
  installer puts the app in `/Applications` and links
  `/usr/local/bin/vapor` to the CLI inside it
  (`scripts/installer/postinstall`).
- Check what the installer holds: `apps/macos/scripts/verify-package.sh`.
  Its `--install` mode installs the package and is for a CI runner only.
- Launch packaged app: `open dist/Vapor.app`. This is for the project
  owner, by hand. An agent never opens it on the host; it gets a guest
  with the build installed from `./scripts/vm.sh --guest`.

## Signed distribution

- Two identities, set together or not at all: `VAPOR_SIGN_IDENTITY="Developer ID Application: ..."` signs the app, and `VAPOR_INSTALLER_SIGN_IDENTITY="Developer ID Installer: ..."` signs the installer.
- Package: `VAPOR_SIGN_IDENTITY="Developer ID Application: ..." VAPOR_INSTALLER_SIGN_IDENTITY="Developer ID Installer: ..." apps/macos/scripts/package.sh`

No executable has an entitlement, and a package build with one fails
(`apps/macos/scripts/verify-entitlements.sh`;
`docs/operations/macos/distribution-trust-chain.md`).

## Notarized distribution

1. Create a keychain profile with `xcrun notarytool store-credentials`.
2. Run packaging with a notary profile (presence of `VAPOR_NOTARY_PROFILE` enables notarization):
   - `VAPOR_SIGN_IDENTITY="Developer ID Application: ..." VAPOR_INSTALLER_SIGN_IDENTITY="Developer ID Installer: ..." VAPOR_NOTARY_PROFILE="<profile>" apps/macos/scripts/package.sh`
   - The app is notarized and stapled first, then the installer that holds it.

## Xcode debugging convenience

- Open `apps/macos/Package.swift` in Xcode and run the `Vapor` executable target.
- Xcode support is optional; distribution remains script-first.
