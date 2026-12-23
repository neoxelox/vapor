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
- Locale catalogs (`assets/locales/*.json`) and the menu bar images (`assets/macos/menubar/VaporMenuBar*Template.png` and their `@2x` siblings) are mirrored by `scripts/swift/resources.sh` into `Sources/VaporCore/Resources/` before every Swift build, test, and package run; the mirror is gitignored. `VaporResourceBundle` finds that bundle at runtime for both the localization store and the menu bar icon.
- The LaunchAgent plist and `launchctl` interaction are owned by the Rust `NativeServiceInstaller` (`core/platform`), reached through `vapor service`; no Swift code writes the plist.
- `AppShellViewModel` uses lifecycle defaults backed by `VaporCLIServiceController` and `SMAppService.mainApp` integration to restore Vapor at login in menubar-only mode.
- The Settings window has four tabs. General covers `autoLaunch` (Start at login), `language`, and the limits of the device: `resourceLimits` (`cpuPercent`, `memoryPercent`, `bandwidthPercent`, `concurrentTransfers`) and `idleBoost.enabled`. Ignore Rules covers `useGitignore`, `useVaporignore`, `preIgnoreRules`, and `postIgnoreRules` (one rule per line in the editor, a list in the file). Trash covers `trash.enabled`, `trash.retentionDays`, and `trash.useSystem`. A change of one key of a group writes that key alone. Profiles renames, turns off, and removes a profile, signs it in or out, and sets its mode, its two folders, and its provider, each with `vapor profiles` or `vapor auth`, so the app writes no profile itself. Every other key is set with `vapor config set` or in the file. The running daemon applies a change within a few seconds, the sync folders, the provider, and the profiles included. Only `deviceId` needs a restart, which the daemon reports in its status and the app offers as "Restart Sync" (the LaunchAgent environment carries only `VAPOR_DIR` and `VAPOR_ENV`; no environment variable overrides a `vapor.json` key).
- The General tab of Settings ends with **Uninstall Vapor…**. `vapor uninstall --dry-run --json` gives the list that the alert shows, and `vapor uninstall --dialog --yes --json` removes Vapor; the app decides nothing of the removal. The alert is a sheet with Cancel as the default button and Uninstall marked as destructive, as Apple asks for an action that cannot be undone. AppKit gives a button titled Cancel the Escape key and then no button Return, so the app gives Cancel Return, and a key monitor that lives as long as the alert gives it Escape. While the command runs, the app reads nothing and writes no log line, because either would make `~/.vapor` again, and it removes its own login item first, because only the app can. Each control that runs the CLI or writes a file is off for that time, in the windows and in the menu bar, and a pane that comes on the screen reads nothing: one property of the view model, `mayUseTheRuntimeDirectory`, decides it for all of them. The alerts come from an object that the app delegate owns, not from the Settings view, so the alert at the end comes also when the person closed Settings: it brings Settings to the front and is a sheet there. When the command reports a refusal or the password dialog was cancelled, nothing changed: the app logs, reads, and starts at login again. When it did everything, the app ends at once with `exit(0)`, so AppKit writes no preferences again. The CLI never ends the app that started it, so the app reads the report first. Started with `--remove-login-item`, the app binary only removes its login item and ends, with no window: the step `login-item` of `vapor uninstall` uses that mode.
- The daemon creates a sync folder only on a profile's first contact with it, and a profile exists only when the user set its two folders. With no profile, or with every profile switched off, the daemon stays up and reports the run state `unconfigured`. The app shows the first as Not set up and the second as Turned off, each with the daemon's reason. It tells them apart by the list of `vapor profiles list`. A `vapor.json` that the daemon cannot read gives the run state `error`, which the app shows as Error with the reason. The app or `vapor init` in a terminal sets the install up; the installer puts `vapor` on the `PATH`.
- The setup window (`Sources/Vapor/Setup/`) sets a profile up: the first one, and another one from "Add Profile…" at the end of the menu of the switcher. It has the steps of `vapor init` in the same order: the provider, the sign-in, the local folder, the cloud folder with the mode under "Advanced", and a last step with Start Vapor at login and a summary. Each step checks the folder with `vapor profiles check`, which writes nothing; Start is one command, `vapor init` or `vapor profiles add`. `SetupFlow` holds the steps as pure state, and `SetupModel` runs the commands. At the first start of an install with no profile the window opens by itself, one time. `AppShellViewModel.openSetup()` opens it from everywhere else. `AppShellViewModel.openProviderChange(of:)` opens it for a profile that changes its provider: the provider, the sign-in, the cloud folder, and a last step that says what happens, with `vapor profiles set` as its one command. The folder panel of macOS (`LocalFolderPanel.choose(startingAt:)`) and the list of the folders of an account (`CloudFolderBrowserView`, `AppShellViewModel.cloudBrowser(provider:profileId:)`) also serve the settings of a profile.
- The Overview and the menu show the state of the install that the last read found, with the daemon's reason: see [The states](#the-states).
- An action that the CLI refuses shows the CLI's message where the user started it: under the button or the toggle, or as the second line of the menu item. `AppShellViewModel.perform` runs each action on a background queue, reports its failure as an `ActionFailure`, and asks for a read. The text comes from the last `vapor: ...` line that the command wrote to stderr.
- The menu bar mark has four faces, and every state has exactly one: see [The menu bar mark](#the-menu-bar-mark).
- The switcher at the top of the sidebar selects one profile, `AppShellViewModel.selectedProfile`, which is the one that a pane about a single profile shows. The Overview shows every profile instead. Diagnostics shows the selected profile, and next to it the limits, which are one budget for every profile, and the lifecycle of this Mac. The Overview has for each profile: its provider, its two folders, its state with the reason, and a pause that holds that profile alone (`vapor pause --profile`). The profiles come from `vapor profiles list --json`, because the status has no row for a disabled profile. Which profile the window opens on, and what the app keeps of the last selection: `docs/architecture/macos/app-lifecycle.md`.
- The Decisions pane answers the questions that wait for the user (`docs/architecture/data-flow.md` §Decisions). It shows those of the selected profile, each in the words of `vapor decisions list --json`, with one button for each option, which runs `vapor decisions resolve`. A kind that the app does not know shows like each other. The CLI says of each option what it loses: an option with no undo (`loss` is `permanent`, or the app does not know the value) runs only after a confirmation, which repeats the question and has a destructive button and Cancel, as the HIG asks under Alerts. A refused answer shows the reason at its row and runs no second time by itself. The CLI gives a `code` and a `message`: the app has its own words for a question that changed and for one that is closed, because those of the CLI name a command, and shows the message for each other cause. Each question has a `mark`, and an answer carries the mark of the question that the user read: when the versions of a file, or what an answer loses, changed after that, the CLI refuses it, and the pane shows the question as it is now. A list that could not be read says so, and never "No questions". With a `vapor.json` that cannot be read, it gives the reason of the CLI. The pane lists the questions, one process each time, when it comes on the screen, when another profile is selected, after an answer, and after a look at the daemon, with the last of its reads. A window that is closed, minimized, or covered, and a window on another pane, start none.
- `Sync Now`, in the menu and on the Overview, runs `vapor reconcile --json`: a whole-scope scan is queued at once and deferred work is released. The button keeps the label Sync Now; `reconcile` is the command behind it. While sync is suspended, the Overview adds one line that says when a waiting scan starts. The Overview shows the control only while the daemon answers, and the menu item is off while no daemon answers or no profile runs.
- `Pause Sync` and `Resume Sync` in the menu run `vapor pause --json` and `vapor resume --json`, for every profile. `AppShellViewModel.pauseSync(profile:)` takes one profile too. The menu shows Resume Sync while a profile is paused, and Pause Sync otherwise. A daemon takes the request a moment after it accepted it, so the app reads until the status shows it, within the bounds of the reads after an action.
- A profile whose provider refused the sign-in (`signInRequired` on its `vapor status --json` row) shows a notice on the Overview: that Vapor needs to sign in to the provider again, that the queued changes wait, and a `Sign In…` button. The menu names the provider in its action, which opens the window at that button. With more than one profile each has its own line, with its name and its own button.
  - The button runs `vapor auth login --profile <id> --browser` from the bundled CLI, away from the queue of the other actions, because a person can take minutes in the browser. While the command waits the notice says so, and the button stays active as `Sign In Again…`: a press ends the command that waits and starts a new one. The app lets the CLI end the wait, after 30 minutes. A sign-in that fails shows its reason under the button of its profile.
  - When the command ends well, the main window opens in front of the browser, and the app reads the daemon until it no longer asks for that sign-in, within the bounds of the reads after an action. The daemon notices a new sign-in at its next root check, up to 15 seconds later. Until then the notice says that the sign-in is stored and that sync starts again soon, so the app never claims more than the daemon confirms.
  - `Quit Vapor` ends a sign-in that still waits.
  - The ellipsis follows the HIG rule for a button that needs more input before the action completes; the input happens in the browser, where Google's consent page belongs.
- The Activity pane lists the events of the selected profile from `vapor timeline --json`, the newest first, one section for each day, in the daemon's own words. It is a native `List`, one row for each event with a symbol, the kind, the time on the clock of the device, and the message, which can be selected and copied. A synced file shows its name and its size in place of the kind. Synced files of the profile that follow each other, each at most 10 minutes after the one before, are one group: a native `DisclosureGroup` whose row says how many files and folders went which way, from when to when, and what they did ("12 files synced to the cloud", "10 added and 2 changed"). A change of pace or of run state stays inside the group, in its place; any other event ends the group, and so does midnight. A group starts closed, opens with its disclosure triangle, as a folder in a list of Finder does, and stays open while files join it. VoiceOver reads the count, the direction, and whether the group is open. An event of the whole install, such as a changed setting, is in the list of every profile and says "All profiles". The pane holds the last answer only, writes it nowhere, and drops it when the user leaves the pane. A read that fails keeps the list under a notice with the CLI's reason and the time of the last read. When the daemon no longer lists older events or files of the profile, the line under the list gives their number, and the group of the oldest listed file says "At least". When the app reads: `docs/architecture/macos/app-lifecycle.md`.
- The Trash pane lists what Vapor removed for the selected profile, newest first, from `vapor trash list --json`, with or without a daemon. Each row has the old path, the reason when the trash keeps one, the time, the place, and the size; an item in the trash of a cloud folder has the day only, because that trash keeps no time. Restore runs `vapor trash restore` for that item, says where it went when that is not its old path (the path was taken, or a `push-only` mirror brings an item of the cloud folder to the local folder), and shows a refusal at the row. A row has Restore only when the list gives its item a `restoresTo`: in `pull-only` no row has one, and one line says why. Empty asks first in an alert with a destructive button and Cancel, as the HIG asks for an action with no undo, once for each place that holds items that the list gives no `refusal`, with the place and the count. The yes goes to the CLI with the mark that the list gave for the place: when the place then holds other items than the question named, the CLI deletes nothing and the question comes back for what is there now. Empty is off until the list that follows a restore or an Empty is there, because the mark of the old one can name another set. A trash folder that could not be read is named above the list, with the reason of the CLI, and so is a `vapor.json` that cannot be read: the pane says that the trash is empty only when nothing is missing in the list. While the pane is not on the screen it starts no process.
- The Diagnostics pane is a grouped `Form`, as the Overview is, with the sections in the order of what needs the user first. The files that cannot sync come from `vapor blocked --profile <id> --json`, read with each read of the daemon while the status counts one, the profile does not run, or the daemon does not answer, each row with the reason, the tries, and the time of the next try or of the failure; Try Again Now runs `vapor reconcile --profile <id>`, and Show in Finder selects a file of this device. The pace is the `throttle` of the profile in the status the app reads anyway, and the limits are those of the whole install. The work in progress comes from `vapor diagnostics --json`, read with each read of the daemon that answers, as rows of the pane with a segmented filter by stage and a search by path; a row opens to show its details, and the only row that the filter keeps is open. The ignored paths come from `vapor ignored --profile <id> --json`, which walks the whole local folder: the app reads them when the user opens the pane, for another profile, when the count of the last full scan changes, when a wait for ignore rules that Vapor cannot read begins or ends, and at Refresh, one walk at a time, and ends the walk when the pane leaves the screen. A window that was covered and shows again starts no walk. A read that fails shows its reason in place of the list until a read succeeds. The pane shows the first 100 of them and says that `vapor ignored` lists all. A folder whose ignore file Vapor cannot read comes first in that section, with what helps, and in the section of the files that cannot sync it has a group of its own with no next try. That section starts with what holds the whole profile, if something does (`profileHold`), and says that every file can sync only for a profile that syncs. Both lists are rows of the `Form`, not a `Table` in it: in a guest the wheel over such a table moved the pane, and the rows of the table below its edge were out of reach. Edit Rules… opens Settings. While the pane is not on the screen it starts no process.
- `Restart Sync`, on the Diagnostics page and next to a setting that needs it, acts on the registered LaunchAgent only. With Start Vapor at login off there is none, and in a crash-loop pause no start works; the control is disabled for both (`AppShellState.canRestart`). A restart that the crash-loop guard holds for some seconds is no failure: the state says how long it waits, and the supervisor does it. A `not-installed` answer from `vapor service restart` leaves the surface at Stopped rather than Error.
- The app never writes `cloudRoot` unless the user set one. Neither root has a default: the suggestion for each provider comes from `vapor profiles add`.
- Settings/config surface includes `language`, which defaults UI copy to English and falls back to English again if a requested catalog is unavailable. The picker then shows the language in use, and `vapor.json` keeps its value until the user chooses a language.
- Malformed `vapor.json` is preserved in place and surfaced as an actionable app diagnostic: the Error state, and a box with the path and what is wrong. The app reads the file with a small reader of its own (`CoreJSON`), which refuses a file exactly when the core does: the one of macOS takes a comma at the end of an object, UTF-16, and more levels, and the first of two equal keys, not the last. With each read of the daemon the app looks whether the file changed since it read it last, and reads it then (`readChangedConfiguration`), so the box comes and goes while the app runs, and Settings shows what a user or a command wrote. A daemon that starts with such a file syncs nothing until it is fixed or replaced; one that runs keeps the settings that it has. The app does the same: it shows the defaults only when it starts with a broken file. While the file is broken, a save in Settings refuses. `vapor service status` and the daemon still answer, so each profile that the app has in its list shows what the daemon does, and Pause and Sync Now work. An app that starts with a file that does not parse has no list until the repair. When the app could not start the daemon because of the file, the repair does that start.
- An edit of the ignore rules that is not saved stays in its field when the file changes. When the same list changed in the file since the edit began, the first Save writes nothing and says so, and a second one replaces the list.
- Runtime/config/log/state paths now use restrictive local permissions, and app logging shares the same centralized redaction rules used for sensitive metadata.
- Startup performs daemon lifecycle bootstrap asynchronously so app window launch stays responsive.
- The menu bar item is an AppKit status item with a native menu: see [The menu](#the-menu).
- Distribution artifacts are produced by `apps/macos/scripts/package.sh` (source of truth for app packaging, signing, and optional notarization).
- `Vapor.app` bundles three executables: `Contents/MacOS/Vapor` (app), `Contents/MacOS/vapord` (daemon), and `Contents/Helpers/vapor` (CLI); `package.sh` builds, copies, signs, and asserts all three. The CLI lives in `Contents/Helpers/` because the default macOS filesystem is case-insensitive, so `vapor` cannot sit next to `Vapor`; the CLI resolves `vapord` first as a sibling, then at `../MacOS/vapord`.
- Bundle identifier baseline is `sh.arn.vapor`.
- The app icon has two sources, both documented in `assets/README.md`: `package.sh` compiles the Icon Composer document `assets/macos/Vapor.icon/` with `actool` into `Contents/Resources/Assets.car` (what macOS 26 renders, with `CFBundleIconName` in the Info.plist) and packs `assets/macos/Vapor.iconset/` into `Vapor.icns` with `iconutil` as the flat fallback behind `CFBundleIconFile`. The same `actool` call compiles `assets/macos/Vapor.xcassets/`, whose `AccentColor` set is the brand orange, and the Info.plist names it in `NSAccentColorName`, so the packaged app's controls take the brand colour whenever the user's system accent is the default multicolour (a user who picked another accent keeps theirs, as the HIG expects). The menu bar status item shows the images of the mark from `assets/macos/menubar/`.
- The bundle carries the licence notices of the work of other projects in `Contents/Resources/Acknowledgments.txt`, the name that Apple's own apps give such a file. `package.sh` writes the notice of the Lucide icons, which the signs of the menu bar mark come from, and then a line and a licence text for each Rust crate that `vapor` and `vapord` link, from the sources that the build fetched (`tools/notices`). Next to it, `Acknowledgments-RustStandardLibrary.html` is the file of the Rust project for its standard library, which both binaries hold, copied from the toolchain that builds them. The build stops for a crate with no licence text and for a toolchain without that file, and `verify-package.sh` fails for an installer without the two files, or with a file there that does not hold its parts.

## The states

`ProfileState` is the state of one profile, with its reason, and
`AppShellState.showStates(of:copy:)` is the one place that maps a read
of the daemon to the states. The reason is always text of the daemon or
of the CLI. The catalog has a sentence for a state with no reason.

Inside one profile the first line that holds gives the state:

| State | When | Reason |
|---|---|---|
| Needs you | the provider refused the sign-in | the run reason, when the profile is in error |
| Sync folder not found | a question about a missing or a replaced sync folder holds the profile | the question |
| Needs you | another question holds the profile | the question |
| Error | the run state is `error`, or changes failed | the run reason, or the count of the changes |
| Needs you | a question waits that holds only its files | the question |
| Paused | `vapor pause` holds the profile | the run reason |
| Suspended | the throttle state is `suspended` | the throttle reason |
| Checking | the profile starts, or the app has no answer yet | the run reason, or how long a start that the crash-loop guard holds still waits |
| Some files cannot sync | `blocked` is not zero; the label has the count, except when Vapor cannot read the ignore rules of a folder and nobody knows how many files wait | the first file and why |
| Throttled, Syncing | changes are queued, or a scan waits or runs | the line of the scan, or the throttle reason |
| Idle | nothing of the above | the run reason |

The install shows the worst state of its profiles. From the worst to
the best: Error, Sync folder not found, Needs you, Paused, Suspended,
Checking, Some files cannot sync, Throttled, Syncing, Idle. A state in
which nothing syncs is worse than a state in which something syncs, and
inside each group a state that needs the user is worse. The status line
names the provider. When the profiles differ it names the profile that
the state is of.

The daemon skips an entry of `profiles` in `vapor.json` that it cannot
use, such as one with the id of another. That entry has no row in the
status, and only the run state of the install says `error`. The app
then shows Error for the install with the reason of the daemon, and no
profile next to it, while each profile keeps its own state.

Four states are of the install alone: Not set up, Turned off, Stopped
(no daemon answers, and none is on its way), and Needs you for the
pause after repeated crashes.

The status only counts the questions, and it has no row for a profile
that is switched off. So the app also reads `vapor decisions list` when
the status first counts a question, again when that count changes, and
when the menu or the window opens. It reads `vapor profiles list` when
`vapor.json` changed. Between those moments the last answer stands, and
a read is two processes.

## The menu

`StatusItemController` owns an `NSStatusItem` and its `NSMenu`. The
items are made once, each with an identifier from
`AccessibilityID.MenuItem`. `AppShellViewModel.menuContent` says which
of them show and with what text, so the menu follows the daemon while
it is open, and a logic test covers it without AppKit.

1. The state, with its reason as the second line of the item. A click
   opens the main window at that state, on the profile that it is of.
   A long reason is short here: its first sentence, or the words that
   fit in about two lines. The whole text is the tooltip of the item,
   and it is in the window.
2. The action that the state needs, if it has one:

   | State | Action |
   |---|---|
   | Sync folder not found, or a question waits | Show the Question, which opens the window |
   | a sign-in is needed | Sign In to the provider, which opens the window at the Sign In button |
   | the pause after repeated crashes | Acknowledge and Resume |
   | Stopped, with Start Vapor at login on | Start Sync |
   | Stopped, with Start Vapor at login off | Turn On Start Vapor at Login |
   | Not set up | Set Up Vapor…, which opens the setup window |

3. What else waits for the user, while sync goes on and the state says
   Idle or Syncing. The item is the action that ends it, with the cause
   as its second line. One shows at a time, the first of these:

   | Cause | Action |
   |---|---|
   | a changed setting needs a restart | Restart Sync |
   | macOS blocks the login item | Open Login Items Settings |

   Each read of the daemon looks at the login item too, because a user
   approves or blocks it in System Settings and macOS does not tell the
   app.

4. Pause Sync or Resume Sync, and Sync Now.
5. Open Vapor, and Settings.
6. Start Vapor at Login, with a checkmark while it is on.
7. Quit Vapor.

Start Vapor at login is the one control for the background service.
Off removes the job, and launchd ends the daemon with it, so sync stops
at once. The tooltip of the switch says so, and so does a line under it
while it is off. Nothing starts sync until the setting is on again: not
a new start of the app, and not Restart Sync. A change from a terminal
shows the same way.

A click that did not work shows the CLI's reason as the second line of
its item. That item stays on, also while no daemon answers: macOS dims
the text of an item that is off, and a click tries again. A Restart
Sync that leaves no daemon takes its item away, so its reason is the
second line of the state. The menu follows the Human Interface
Guidelines for
[the menu bar](https://developer.apple.com/design/human-interface-guidelines/the-menu-bar)
and for [menus](https://developer.apple.com/design/human-interface-guidelines/menus):
a menu and not a popover, an item that cannot work now is off and stays
in its place, a checkmark for a setting that is on, and an ellipsis
where the action needs more from the user.

## The menu bar mark

The mark in the menu bar has four faces. `MenuBarFace` in `VaporCore`
gives every state exactly one, in one `switch` with no default, so a new
state does not compile until it has a face.

| Face | Sign | States |
|---|---|---|
| All in sync | none, the mark alone | Idle, Some files cannot sync |
| Sync in progress | two circular arrows | Checking, Syncing, Throttled |
| Sync does not run | a pause sign | Paused, Suspended, Stopped, Turned off |
| Needs you | an exclamation mark, and the brand colour | Error, Sync folder not found, Needs you, Not set up |

While `AppShellState.needsUserAction` holds, the face is "needs you" in
every state. It holds for a profile that needs a new sign-in to its
provider, a question that waits, the pause after repeated crashes, a
login item that macOS blocks, a changed setting that needs a restart, a
config file that the daemon cannot read, and a daemon that did not
start with the app. Most of these give a state of the fourth row too.
The two of [the menu](#the-menu) that wait while sync goes on do not:
the state can be Idle, and the mark still asks. While sync is stopped,
a question and a sign-in that waited before do not count. The state
says Stopped, the face is "sync does not run", and the next daemon asks
again.

Two rows need a reason. A file that cannot sync can stay for days while
every other file syncs, so the menu says it and the mark stays calm.
Checking shows "sync in progress" because it ends by itself in a short
time, and the daemon scans its folders in that time when both start at
login.

A sign is a solid disc at the lower right of the mark, with a glyph cut
out of it. Each glyph is an icon of the Lucide icon set, and Vapor
draws none. The first three faces are template images, which AppKit
tints for the menu bar appearance and for a selected item. The fourth is the same kind of
image filled with the brand colour (`VaporConstants.Brand`, Aerospace
International Orange) as a non-template image, which
`MenuBarIcon.attention(from:)` makes once per scale at launch. The
exclamation mark is in that face too, so the state never rests on
colour alone. The images, and the tool that draws them, are in
`assets/README.md`.

The app shows the four faces only when the resource bundle has them
all. With one missing it shows a system symbol in every state, and the
log names the image. `scripts/swift/resources.sh` refuses to build
without a source image, so a package cannot lack one.

Assistive tools hear the app and the state in the first line of the
menu, "Vapor, Paused" for example. They hear "Vapor, Needs you" while
Vapor waits for the user and the state does not say so. The text names
the state and never the face, because "all in sync" is false for a
file that cannot sync.

The Human Interface Guidelines ask for a
[template image](https://developer.apple.com/documentation/appkit/nsimage/istemplate)
in [the menu bar](https://developer.apple.com/design/human-interface-guidelines/the-menu-bar),
for more than [colour](https://developer.apple.com/design/human-interface-guidelines/color)
to carry a meaning, and for a text alternative to a custom
[icon](https://developer.apple.com/design/human-interface-guidelines/icons).
The menu bar page has no rule for a state sign on a menu bar item. SF
Symbols set a badge into a symbol the same way, at a corner with a clear
band around it.

## The notifications

The app gives a notification of macOS when Vapor needs the user: a
question, a sign-in, files that cannot sync, or the pause after
repeated crashes. A click opens the window at that thing. The menu and
the window say the same, so a user who refused notifications misses
nothing. How the app decides what to post:
`docs/architecture/macos/app-lifecycle.md` (The notifications).

The notifications follow the Human Interface Guidelines for
[notifications](https://developer.apple.com/design/human-interface-guidelines/notifications):
the app asks when it has something to sync, and not at a start with no
profile; a notification is about something that the user can act on;
a burst is one notification, and a new thing inside ten minutes
changes the entry with no second banner; no banner covers the window
that already shows the thing; a notification names at most a file and
a count, never a path or an account; and it plays no sound.

## Source layout

One file for each feature, so that two changes to two features do not
meet in one file.

| Path | Holds |
|---|---|
| `Sources/VaporCore/` | state, configuration, localization, and the calls to the `vapor` CLI; no view |
| `Sources/VaporShell/` | `AppShellViewModel`, with one extension file for each group of actions; only this target can write the state |
| `Sources/Vapor/` | the app itself, the main window, the menu bar item, and what the panes share (`PaneVisibility.swift`) |
| `Sources/Vapor/Sidebar/` | the profile switcher, and the list of the places in the window: a pane adds itself to `SidebarItem.all` with one entry, at its place in the fixed order |
| `Sources/Vapor/Overview/`, `Activity/`, `Decisions/`, `Trash/`, `Diagnostics/`, `Settings/`, `MenuBar/` | the parts of the window and the menu, one view for each control group |
| `Sources/Vapor/Notices/` | the messages that the parts of the window share, one file for each |
| `Sources/Vapor/Setup/` | the setup window, its steps, the folder panel, and the list of the folders of a cloud |
| `Tests/VaporCoreTests/`, `Tests/VaporAppTests/` | the logic tests: of `VaporCore`, and of `VaporShell` and `Vapor` |
| `Tests/VaporTestSupport/` | the fake of the CLI calls that both test targets use; in no product |

A new pane sets a smallest size, as the others do (`.frame(minWidth:
460, minHeight: 320)`). Without it a message that can wrap makes the
window as tall as that message is at one letter for each line. The
scenario of the pane compares the size of the window before and after a
long message.

## App component model and lifecycle semantics

- Main window and menubar are separate app surfaces with different lifecycle responsibilities.
- Main window:
  - Hosts full UI (`ContentView`, settings, diagnostics).
  - Closing window should fully close UI, and remove Dock presence when no other window of Vapor (Settings, the setup) is open.
- Menubar (`NSStatusItem`, `StatusItemController`):
  - Remains available after main window closes.
  - Shows status/control actions, including reopen (`Open Vapor`) and full quit (`Quit Vapor`).
  - `Open Vapor` should focus the existing main window when already open (no duplicate windows).
- A start of Vapor while it runs, from Finder or Spotlight, opens the main window too, also when only Settings is open. With the main window on the screen it only brings Vapor to the front.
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
- What the app remembers between two starts: `<vapor_dir>/state/app.json`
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
