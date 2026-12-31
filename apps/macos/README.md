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
- `VaporCore` includes `DaemonHealthMonitor`, which reads `vapor service status` and, when the daemon runs, `vapor status --json`: at the start of the app, after each action of the user, when the daemon says that something changed (`MessageListener`), and 30 seconds after the last read (`VaporConstants.Daemon.healthTickIntervalSeconds`). So the app shows what the supervisor found and did; it restarts nothing. When each read happens and what bounds the reads after an action: `docs/architecture/macos/app-lifecycle.md`.
- `VaporCore` includes `AppLifecycleCoordinator` for app-window/menubar lifecycle actions (Dock presence, daemon stop on quit).
- `VaporCore` includes `VaporConfigurationStore` + `VaporPaths` for runtime directory resolution and `vapor.json` persistence. A load writes nothing, and a save writes only the keys that the user changed, so a default that a later build improves reaches an install that never changed that setting.
- `VaporCore` includes `VaporLocalizationStore` for JSON-catalog UI copy lookup with device-language selection and English fallback.
- A text that names the place that is not this Mac has a token for it: `{cloud}` or `{in cloud}`, and `{Cloud}` or `{In Cloud}` in a title. `CloudPlace` fills it with "the disk", "Google Drive", or "the cloud". The word "cloud" stands in no other text, and a test proves it. Such a text needs `localized(_:forKind:)`: the plain call stops a debug build.
- Locale catalogs (`assets/locales/*.json`), the menu bar images (`assets/macos/menubar/VaporMenuBar*Template.png` and their `@2x` siblings), the icons (`assets/icons/phosphor/`), the sculpture of the app icon, and the art of the providers (`assets/providers/`) are mirrored by `scripts/swift/resources.sh` into `Sources/VaporCore/Resources/` before every Swift build, test, and package run; the mirror is gitignored. `VaporResourceBundle` finds that bundle at runtime for both the localization store and the menu bar icon.
- The LaunchAgent plist and `launchctl` interaction are owned by the Rust `NativeServiceInstaller` (`core/platform`), reached through `vapor service`; no Swift code writes the plist.
- `AppShellViewModel` uses lifecycle defaults backed by `VaporCLIServiceController` and `SMAppService.mainApp` integration to restore Vapor at login in menubar-only mode.
- Settings is a place in the main window (`Settings/SettingsPane.swift`): a first page with the profiles, Start at Login, and the language, and a page each for a profile, Performance (`resourceLimits` with `cpuPercent`, `memoryPercent`, `bandwidthPercent`, and `concurrentTransfers`, `idleBoost.enabled`, and `keepAwake`), Ignored (`useGitignore`, `useVaporignore`, `preIgnoreRules`, and `postIgnoreRules`, one rule per line in the editor, a list in the file), Trash (`trash.enabled`, `trash.retentionDays`, and `trash.useSystem`), and Help. A change of one key of a group writes that key alone. The page of a profile renames and removes it, signs it in or out, and sets its mode, its two folders, and its provider, each with `vapor profiles` or `vapor auth`, so the app writes no profile itself. Every other key is set with `vapor config set` or in the file. The running daemon applies a change within a few seconds, the sync folders, the provider, and the profiles included. Only `deviceId` needs a restart, which the daemon reports in its status and the app offers as Restart (the LaunchAgent environment carries only `VAPOR_DIR` and `VAPOR_ENV`; no environment variable overrides a `vapor.json` key).
- The window is one surface, and the page lies on it as a panel (`ContentView.swift`). The split is the app's own: the one of the system draws a material and a line. The rows of the sidebar are an `NSTableView` (`Sidebar/SelectionList.swift`), so the arrow keys, the focus, and VoiceOver work as in a list of the system. Each page draws its own head (`PageHeader`), and the empty parts of the surface move the window.
- `Sources/Vapor/Design/` holds the look, each part in one file: `Palette.swift` every colour for the light theme, the dark theme, and "Increase contrast"; `Design.swift` the gaps, the radii, the sizes, the type, and the buttons; `Pictogram.swift` the icons, which are SVG files of the Phosphor set under `assets/icons/phosphor/`; `ProviderArt.swift` the logo and the sign-in button of a provider; `Orb.swift` the orb of a profile, whose colours `VaporCore/OrbColors.swift` makes from the id of the profile; and `Bento.swift` the grid of tiles. No view spells a colour, a radius, or a symbol of its own. In a card where a row has a line under its title, all titles have the heavier weight (`rowTitlesStandOut`).
- Settings ends with **Uninstall Vapor…**. `vapor uninstall --dry-run --json` says what Vapor's trash holds and what unusual thing stays, and `vapor uninstall --dialog --yes --json` removes Vapor; the app decides nothing of the removal. The question is a `QuestionSheet`, as every question of the app: Return and Escape are Cancel, and Uninstall is marked as destructive, as Apple asks for an action that cannot be undone. While the command runs, the app reads nothing and writes no log line, because either would make `~/.vapor` again, and it removes its own login item first, because only the app can. Each control that runs the CLI or writes a file is off for that time, in the windows and in the menu bar, and a page that comes on the screen reads nothing: one property of the view model, `mayUseTheRuntimeDirectory`, decides it for all of them. The sheets belong to the main window and not to a page, and each one brings that window to the front, so the one at the end comes also when the person closed the window. When the command reports a refusal or the password dialog was cancelled, nothing changed: the app logs, reads, and starts at login again. When it did everything, the app ends at once with `exit(0)`, so AppKit writes no preferences again. The CLI never ends the app that started it, so the app reads the report first. Started with `--remove-login-item`, the app binary only removes its login item and ends, with no window: the step `login-item` of `vapor uninstall` uses that mode.
- The daemon creates a sync folder only on a profile's first contact with it, and a profile exists only when the user set its two folders. With no profile, or with every profile switched off, the daemon stays up and reports the run state `unconfigured`. The app shows the first as "Welcome to Vapor", with the way to the setup, and the second as "Paused", whose Resume switches the profiles on. It tells them apart by the list of `vapor profiles list`. A `vapor.json` that the daemon cannot read gives the run state `error`, and the app says that it can’t read the settings. The app or `vapor init` in a terminal sets the install up; the installer puts `vapor` on the `PATH`.
- The setup window (`Sources/Vapor/Setup/`) sets a profile up: the first one, and another one from "Add Profile…" at the end of the list of the switcher. It has the steps of `vapor init` in the same order: the provider, the sign-in, the local folder, the cloud folder with the mode under "Advanced", and a last step with the two folders, Start at Login, the speed of the first sync, and the language. A profile that is added later has only the speed there: it is an answer for one first sync and no setting (`--fast-first-sync`). Each step checks the folder with `vapor profiles check`, which writes nothing; Start is one command, `vapor init` or `vapor profiles add`. `SetupFlow` holds the steps as pure state, and `SetupModel` runs the commands. At the first start of an install with no profile the window opens by itself, one time. `AppShellViewModel.openSetup()` opens it from everywhere else. `AppShellViewModel.openProviderChange(of:)` opens it for a profile that changes its provider: the provider, the sign-in, the cloud folder, and a last step that says what happens, with `vapor profiles set` as its one command. The folder panel of macOS (`LocalFolderPanel.choose(startingAt:)`) and the list of the folders of an account (`CloudFolderBrowserView`, `AppShellViewModel.cloudBrowser(provider:profileId:)`) also serve the settings of a profile.
- The app words a state itself, by its code: `Headline.swift` for a state and its one action, `QuestionWords.swift` for a question, `FolderWords.swift` for a folder of the setup. The words of the daemon are in a tooltip, under "More", and, for a state that is not well, on the page Help. See [The states](#the-states).
- An action that the CLI refuses shows the CLI's message where the user started it: under the button or the toggle, or in the menu. `AppShellViewModel.perform` runs each action on a background queue, reports its failure as an `ActionFailure`, and asks for a read. The text comes from the last `vapor: ...` line that the command wrote to stderr.
- The menu bar mark has four faces, and every state has exactly one: see [The menu bar mark](#the-menu-bar-mark).
- The switcher at the bottom of the sidebar selects one profile, `AppShellViewModel.selectedProfile`, and every place shows that one. Its list has each profile with its orb and its state, and "Add Profile…". Command-1 to Command-9 and the menu Profile select one too. A dot on the orb says that a profile which the window does not show needs the user. Home narrows the state of the install to the selected profile (`AppShellState.narrowed(to:)`) and keeps what is of the whole install: a settings file that does not parse, a service that does not run, and an error that no profile explains. A profile that the daemon has not taken yet shows as Checking. Its two buttons, Sync Now and Pause, are for that profile, and Pause All is in the menu Profile of the app. The profiles come from `vapor profiles list --json`, because the status has no row for a disabled profile. Which profile the window opens on, and what the app keeps of the last selection: `docs/architecture/macos/app-lifecycle.md`.
- Home is a grid of tiles: the state with the mark and at most one button, the two folders, each of which opens at a click (`vapor profiles link` gives the page of one in a cloud), how many files synced today, and the last three files. A tile with nothing to say is not there. The mark and the ring move while something syncs, as layers that the window server moves (`Design/MovingLayers.swift`).
- Analytics shows `vapor stats --json` for today, 7 days, or 30 days: a verdict and four answers, each with one chart. The core computes every number, and the app words each code and draws it (`AppShellViewModel+Analytics.swift`, `Analytics/`). A step with no value is a gap in the chart. Copy uses `vapor stats --text`, and Save `vapor stats --export`; neither names a file, a folder, or an account.
- Review answers the questions that wait for the user (`docs/architecture/data-flow.md` §Decisions). It is in the sidebar only while one waits, which the status of a running daemon says, and it stays while it is open. It shows those of the selected profile from `vapor decisions list --json`, each on a card with a title and two short sentences of the app and a picture of what it is about. A click on a version or a side selects it, and only a button runs `vapor decisions resolve`. A click on the file of a version shows it in Quick Look. A kind that the app does not know shows with the text of the daemon. The CLI says of each option what it loses: an option with no undo (`loss` is `permanent`, or the app does not know the value) runs only after a confirmation with a destructive button and Cancel, as the HIG asks under Alerts. The answer to a one-way mode runs at once there, because its card has the whole warning. A refused answer shows the reason at its card and runs no second time by itself. The CLI gives a `code` and a `message`: the app has its own words for a question that changed and for one that is closed, because those of the CLI name a command, and shows the message for each other cause. Each question has a `mark`, and an answer carries the mark of the question that the user read: when the versions of a file, or what an answer loses, changed after that, the CLI refuses it, and the page shows the question as it is now. A list that could not be read says so, and never "All done". With a `vapor.json` that cannot be read, it gives the reason of the CLI. The page lists the questions, one process each time, when it comes on the screen, when another profile is selected, after an answer, and after a look at the daemon, with the last of its reads. A window that is closed, minimized, or covered, and a window on another page, start none.
- `Sync Now` on Home runs `vapor reconcile --json`: a whole-scope scan is queued at once and deferred work is released. The button keeps the label Sync Now; `reconcile` is the command behind it. Home shows it only while the daemon runs the profile. The menu has none: Vapor syncs by itself, and the button is for a person who is in doubt.
- Pause and Resume, on Home and in the menu, run `vapor pause --json` and `vapor resume --json`. With several profiles each is for the one that shows, and its name is in the button ("Pause Work"). A daemon takes the request a moment after it accepted it, so the app reads until the status shows it, within the bounds of the reads after an action.
- A profile whose provider refused the sign-in (`signInRequired` on its `vapor status --json` row) shows on its Home that Vapor needs a sign-in, with the button of the provider. The menu names the provider in its action, which opens the window at that button.
  - The button runs `vapor auth login --profile <id> --browser` from the bundled CLI, away from the queue of the other actions, because a person can take minutes in the browser. While the command waits Home says so, and the button stays active: a press ends the command that waits and starts a new one. The app lets the CLI end the wait, after 30 minutes. A sign-in that fails shows its reason under the button of its profile.
  - When the command ends well, the main window opens in front of the browser, and the app reads the daemon until it no longer asks for that sign-in, within the bounds of the reads after an action. The command tells the daemon, which checks the cloud folder at once. Until that check ended Home says that the sign-in is stored and that sync goes on soon, so the app never claims more than the daemon confirms.
  - `Quit Vapor` ends a sign-in that still waits.
  - The ellipsis follows the HIG rule for a button that needs more input before the action completes; the input happens in the browser, where Google's consent page belongs.
- Activity lists what synced in the selected profile, from `vapor timeline --json`, the newest first, by day. A filter at the head of the page adds what Vapor notes about itself, in the daemon's own words. Synced files that follow each other, each at most 10 minutes after the one before, are one row that says how many files and folders went which way ("12 files to the cloud", "10 new and 2 changed") and opens to the files. A change of pace or of run state stays inside the group, in its place; any other event ends the group, and so does midnight. VoiceOver reads the count, the direction, and whether the group is open. An event of the whole install, such as a changed setting, is in the list of every profile and says "All profiles". The app holds the last answer only and writes it nowhere. A read that fails keeps the list under a line with the CLI's reason and the time of the last read. When the daemon no longer lists older files of the profile, the line under the list gives their number, and the group of the oldest listed file says "At least". When the app reads: `docs/architecture/macos/app-lifecycle.md`.
- Trash lists what Vapor removed for the selected profile, newest first, from `vapor trash list --json`, with or without a daemon. Each row has the name, the reason or the place, and the time, and in its tooltip the old path, the size, and which trash holds it; an item in the trash of a cloud folder has the day only, because that trash keeps no time. A click on the row, or on its arrow, shows the item in the Finder (`storedAt` in the list). Restore runs `vapor trash restore` for that item, says where it went when that is not its old path (the path was taken, or a `push-only` mirror brings an item of the cloud folder to the local folder), and shows a refusal at the row. A row has Restore only when the list gives its item a `restoresTo`: in `pull-only` no row has one, and one line says why. Empty asks first in an alert with a destructive button and Cancel, as the HIG asks for an action with no undo, once for each place that holds items that the list gives no `refusal`, with the place and the count. The yes goes to the CLI with the mark that the list gave for the place: when the place then holds other items than the question named, the CLI deletes nothing and the question comes back for what is there now. Empty is off until the list that follows a restore or an Empty is there, because the mark of the old one can name another set. A trash folder that could not be read is named above the list, with the reason of the CLI, and so is a `vapor.json` that cannot be read: the page says that the trash is empty only when nothing is missing in the list. While the page is not on the screen it starts no process.
- Help, a page of Settings, has its sections in the order of what needs the user first: the state, the files that cannot sync, the pace, the work, and the version. Ignored, another page, holds the ignored paths under the rules. The files that cannot sync come from `vapor blocked --profile <id> --json`, read with each read of the daemon while the status counts one, the profile does not run, or the daemon does not answer, each row in a few words, and opened with the reason, the tries, and the time of the next try or of the failure; Try Again Now runs `vapor reconcile --profile <id>`, and Show in Finder selects a file of this device. The pace is the `throttle` of the profile in the status the app reads anyway, and the limits are those of the whole install. The pace, the idle boost, and a state that is well have a sentence of the app, with the words of the daemon in the tooltip, and the speed of the link shows for a cloud only. The work in progress comes from `vapor diagnostics --json`, read with each read of the daemon that answers, as rows of the page with a segmented filter by stage and a search by path; a row opens to show its details, and the only row that the filter keeps is open. The ignored paths come from `vapor ignored --profile <id> --json`, which walks the whole local folder: the app reads them when the user opens the page, for another profile, when the count of the last full scan changes, when a wait for ignore rules that Vapor cannot read begins or ends, and at Refresh, one walk at a time, and ends the walk when the page leaves the screen. A window that was covered and shows again starts no walk. A read that fails shows its reason in place of the list until a read succeeds. The page shows the first 100 of them and says that `vapor ignored` lists all. A folder whose ignore file Vapor cannot read comes first in that section, with what helps, and in the section of the files that cannot sync it has a group of its own with no next try. That section starts with what holds the whole profile, if something does (`profileHold`), and says that every file can sync only for a profile that syncs. Both lists are rows of the page, not a `Table` in it: in a guest the wheel over such a table moved the page, and the rows of the table below its edge were out of reach. While the page is not on the screen it starts no process.
- `Restart`, on the page Help and on Home while a setting needs it, acts on the registered LaunchAgent only. With Start Vapor at login off there is none, and in a crash-loop pause no start works; the control is disabled for both (`AppShellState.canRestart`). A restart that the crash-loop guard holds for some seconds is no failure: the state says how long it waits, and the supervisor does it. A `not-installed` answer from `vapor service restart` leaves the surface at Stopped rather than Error.
- The app never writes `cloudRoot` unless the user set one. Neither root has a default: the suggestion for each provider comes from `vapor profiles add`.
- Settings/config surface includes `language`, which defaults UI copy to English and falls back to English again if a requested catalog is unavailable. The picker then shows the language in use, and `vapor.json` keeps its value until the user chooses a language.
- Malformed `vapor.json` is preserved in place and surfaced as an actionable app diagnostic: Home says that it can’t read the settings and what is wrong, and its button shows the file in the Finder. Settings says that the switches can show something else than the file holds. The app reads the file with a small reader of its own (`CoreJSON`), which refuses a file exactly when the core does: the one of macOS takes a comma at the end of an object, UTF-16, and more levels, and the first of two equal keys, not the last. With each read of the daemon the app looks whether the file changed since it read it last, and reads it then (`readChangedConfiguration`), so these words come and go while the app runs, and Settings shows what a user or a command wrote. A daemon that starts with such a file syncs nothing until it is fixed or replaced; one that runs keeps the settings that it has. The app does the same: it shows the defaults only when it starts with a broken file. While the file is broken, a save in Settings refuses. `vapor service status` and the daemon still answer, so each profile that the app has in its list shows what the daemon does, and Pause and Sync Now work. An app that starts with a file that does not parse has no list until the repair. When the app could not start the daemon because of the file, the repair does that start.
- An edit of the ignore rules that is not saved stays in its field when the file changes. When the same list changed in the file since the edit began, the first Save writes nothing and says so, and a second one replaces the list.
- Runtime/config/log/state paths now use restrictive local permissions, and app logging shares the same centralized redaction rules used for sensitive metadata.
- Startup performs daemon lifecycle bootstrap asynchronously so app window launch stays responsive.
- The menu bar item is an AppKit status item that opens a small window: see [The menu](#the-menu).
- Distribution artifacts are produced by `apps/macos/scripts/package.sh` (source of truth for app packaging, signing, and optional notarization).
- `Vapor.app` bundles four executables: `Contents/MacOS/Vapor` (app), `Contents/MacOS/vapord` (daemon), `Contents/Helpers/vapor` (CLI), and `Contents/Helpers/vapors` (supervisor); `package.sh` builds, copies, signs, and asserts all four. The CLI lives in `Contents/Helpers/` because the default macOS filesystem is case-insensitive, so `vapor` cannot sit next to `Vapor`; the CLI resolves `vapord` first as a sibling, then at `../MacOS/vapord`.
- Bundle identifier baseline is `sh.arn.vapor`.
- The app icon has two sources, both documented in `assets/README.md`: `package.sh` compiles the Icon Composer document `assets/macos/Vapor.icon/` with `actool` into `Contents/Resources/Assets.car` (what macOS 26 renders, with `CFBundleIconName` in the Info.plist) and packs `assets/macos/Vapor.iconset/` into `Vapor.icns` with `iconutil` as the flat fallback behind `CFBundleIconFile`. The same `actool` call compiles `assets/macos/Vapor.xcassets/`, whose `AccentColor` set is the brand orange, and the Info.plist names it in `NSAccentColorName`, so the packaged app's controls take the brand colour whenever the user's system accent is the default multicolour (a user who picked another accent keeps theirs, as the HIG expects). The menu bar status item shows the images of the mark from `assets/macos/menubar/`.
- The bundle carries the licence notices of the work of other projects in `Contents/Resources/Acknowledgments.txt`, the name that Apple's own apps give such a file. `package.sh` writes the notice of the Phosphor icons, which the app shows and the signs of the menu bar mark come from, and then a line and a licence text for each Rust crate that `vapor` and `vapord` link, from the sources that the build fetched (`tools/notices`). Next to it, `Acknowledgments-RustStandardLibrary.html` is the file of the Rust project for its standard library, which both binaries hold, copied from the toolchain that builds them. The build stops for a crate with no licence text and for a toolchain without that file, and `verify-package.sh` fails for an installer without the two files, or with a file there that does not hold its parts.

## The states

`ProfileState` is the state of one profile, with its cause and its
reason, and `AppShellState.showStates(of:copy:)` is the one place that
maps a read of the daemon to the states. `Headline.swift` gives each
state its words: a few large ones and at most one sentence, chosen by the
state and the cause. The reason is always text of the daemon or of the
CLI. It is in the tooltip of the state in the menu and on the page Help,
and whole on that page for a state that is not well.

Inside one profile the first line that holds gives the state:

| State | When | What the app says | Reason |
|---|---|---|---|
| `needsYou` | the provider refused the sign-in | Sign in to Google Drive | the run reason, when the profile is in error |
| `folderNotFound` | a question about a missing or a replaced sync folder holds the profile | Folder not found, or This is another folder | the question |
| `needsYou` | another question holds the profile | Vapor needs you, and what it is about | the question |
| `error` | the run state is `error`, or changes failed | Something went wrong, the count of the changes, what is full, or that Vapor can’t read the folder and why | the run reason, or the count of the changes |
| `needsYou` | a question waits that holds only its files | Vapor needs you, and what it is about | the question |
| `paused` | `vapor pause` holds the profile | Paused | the run reason |
| `suspended` | the throttle state is `suspended` | Taking a break | the throttle reason |
| `checking` | the profile starts, or the app has no answer yet | Checking | the run reason, or how long a start that the crash-loop guard holds still waits |
| `filesCannotSync` | `blocked` is not zero; the words have the count, except when Vapor cannot read the ignore rules of a folder and nobody knows how many files wait | 1 file can’t sync | the first file and why |
| `throttled`, `syncing` | changes are queued, or a scan waits or runs | Syncing 3 items, or Looking for changes; `throttled` adds "Going easy on this Mac." | the line of the scan, or the throttle reason |
| `idle` | nothing of the above | Up to date, and when the last file synced | the run reason |

A folder that the daemon cannot read has two causes (`StateCause.cannotRead`).
When macOS keeps Vapor out of it, the button of Home and of the menu opens
System Settings at Files and Folders. When the permissions of the folder
refuse it, the button leads to Help, as for each other error.

While the cloud is out of reach, the app says that in place of the last
three.

A long sync (`SyncRound.isLong`) has its numbers as the large words, with
a bar: the files that are done and all of them, the bytes and the time
that are left (`RunningSync.swift`). They come from `round` in `vapor
status --json`. A first sync at full speed says that in place of the
bytes. In `needsYou` for a question about files, and in
`filesCannotSync`, the sync of the other files goes on. A sync of any size
and a scan then have the large words, and what waits stands under them in
one line with one button (`GlassLine`). The files that cannot sync are in
that line and not in the numbers. With nothing that runs, what waits has
the large words. Each of the two forms stays for at least 5 seconds. A
question that holds the whole profile, a pause, and a cloud out of reach
stop the files, so the state has the large words alone at once.

The install shows the worst state of its profiles. From the worst to
the best: `error`, `folderNotFound`, `needsYou`, `paused`, `suspended`,
`checking`, `filesCannotSync`, `throttled`, `syncing`, `idle`. A state in
which nothing syncs is worse than a state in which something syncs, and
inside each group a state that needs the user is worse. Home and the menu
show one profile, and Help the whole install, with the name of the
profile that the state is of when the profiles differ.

The daemon skips an entry of `profiles` in `vapor.json` that it cannot
use, such as one with the id of another. That entry has no row in the
status, and only the run state of the install says `error`. The app
then shows that error for the install with the reason of the daemon, while
each profile keeps its own state.

Three states are of the install alone: `notSetUp`, `stopped` (no daemon
answers, and none is on its way), and `needsYou` for the pause after
repeated crashes. A profile that is off in `vapor.json` has no row in the
status, and shows as `paused`: Resume switches it on.

The status only counts the questions, and it has no row for a profile
that is switched off. So the app also reads `vapor decisions list` when
the status first counts a question, again when that count changes, and
when the menu or the window opens. It reads `vapor profiles list` when
`vapor.json` changed. Between those moments the last answer stands, and
a read is two processes.

## The menu

`StatusItemController` owns an `NSStatusItem` and a small window that
opens under it (`MenuBar/MenuPanelView.swift`). The window looks like the
app and behaves as a menu: it opens with the press, and Escape, a click
anywhere else, or another app in front closes it. So does a click on one of
its controls, but the button of a sign-in leaves that to the browser. The
arrow keys go from control to control and Return takes one, and Vapor
does not come to the front for it. Each control has an identifier from
`AccessibilityID.MenuItem`. `AppShellViewModel.menuContent` says which of
them show and with what text, so the window follows the daemon while it
is open, and a logic test covers it without a view.

1. With several profiles, the orb of each. The menu opens on the first
   one that needs the user, or else on the one of the main window. A click
   on an orb shows that profile here and leaves the main window as it is.
2. The state in the words of the app, with the reason of the daemon in
   the tooltip. A click opens the main window at Home, on that profile.
3. The action that the state needs, if it has one:

   | State | Action |
   |---|---|
   | a sync folder is not found, or a question waits | Show the Question, which opens the window at it. For one file with two versions it is Choose a Version…, and for several questions Review |
   | a sign-in is needed | the button of the provider, as on Home, which opens its page in the browser |
   | the pause after repeated crashes | Start Again |
   | sync is off, because it was stopped or because Start at Login is off | Turn On Sync |
   | no profile | Set Up Vapor…, which opens the setup window |

4. What else waits for the user, while sync goes on: the cause, and a
   button that ends it. One shows at a time, the first of these:

   | Cause | Action |
   |---|---|
   | a changed setting needs a restart | Restart Sync |
   | macOS blocks the login item | Open Login Items… |

   Each read of the daemon looks at the login item too, because a user
   approves or blocks it in System Settings and macOS does not tell the
   app.

5. The last files that synced, up to four.
6. Open, Pause or Resume, and Quit. They stand at the lower edge of the
   window from its first frame.

The window opens with the last state and the last files that the app read,
and changes them in place when the next answer comes. In the first moment
after a start of the app it knows neither, and soft forms stand in their
place.

Start at Login, in Settings, is the one control for the background
service. Off removes the job, and launchd ends the daemon with it, so
sync stops at once. A line under the switch says so. Nothing starts sync
until the setting is on again: not a new start of the app, and not
Restart. A change from a terminal shows the same way.

A click that did not work shows the CLI's reason next to its control,
which stays on: a click tries again. A Restart Sync that leaves no
daemon takes its button away, so its reason is under the state.

Apple asks for a menu and not a popover in
[the menu bar](https://developer.apple.com/design/human-interface-guidelines/the-menu-bar),
unless what an app shows there is too much for a menu. A menu can show
neither the mark, nor the files with their icons, nor the profiles by
their orbs, so Vapor has a window. It keeps what people know of a menu, as
above.

## The menu bar mark

The mark in the menu bar has six faces. `MenuBarFace` in `VaporCore`
gives every state exactly one, in one `switch` with no default, so a new
state does not compile until it has a face.

| Face | Sign | States |
|---|---|---|
| All in sync | none, the mark alone | `idle`, `filesCannotSync` |
| Sync in progress | a plain disc | `checking`, `syncing`, `throttled` |
| Sync does not run | a pause sign | `paused`, `suspended`, `stopped` |
| The cloud is out of reach | a disc with a line | each state above but the third, with the cause `cloudIsAway` |
| Needs you | a hand, in the brand colour | `needsYou`, `notSetUp` |
| Error | a disc with a line, in red | `error`, `folderNotFound` |

An error keeps its face whatever else waits. In every other state the face is "needs
you" while `AppShellState.needsUserAction` holds. It holds for a profile that needs a new sign-in to its
provider, a question that waits, the pause after repeated crashes, a
login item that macOS blocks, a changed setting that needs a restart, a
config file that the daemon cannot read, and a daemon that did not
start with the app. Most of these give a state of the fourth row too.
The two of [the menu](#the-menu) that wait while sync goes on do not:
the app can say Up to date, and the mark still asks. While sync is
stopped, a question and a sign-in that waited before do not count. The
app says that sync is off, the face is "sync does not run", and the next
daemon asks again.

Two states need a reason. A file that cannot sync can stay for days while
every other file syncs, so the menu says it and the mark stays calm.
`checking` shows "sync in progress" because it ends by itself in a short
time, and the daemon scans its folders in that time when both start at
login.

Nothing in the menu bar moves. In the windows the mark is the sculpture of
the app icon, with no sign on it (`Design/VaporMark.swift`). Its colour, its
light, and its movement say the state (`MarkMood` in `VaporShell`): the
tails flow while something syncs, a light breathes behind it when Vapor
needs the user, it is red for an error, grey for a pause and for a cloud out
of reach, and pale while sync is off. The words next to it name the state.
The tails are cut into thin slices of the one picture, which the window
server moves and slants along a wave (`Design/MovingLayers.swift`), so the
app draws no frame. Nothing moves in a window that nobody sees, with Reduce
Motion, or in Low Power Mode.

A sign in the menu bar is a solid disc at the lower right of the mark, with
a glyph cut out of it. Each glyph is an icon of the Phosphor icon set, and
Vapor draws none. The first four faces are template images, which AppKit
tints for the menu bar appearance and for a selected item. The other two are
the same kind of image, filled with the brand colour
(`VaporConstants.Brand`, Aerospace International Orange) or with the red of
an error as a non-template image, which `MenuBarIcon.filled(_:with:)` makes
once per scale at launch. The hand and the line are in those faces too, so
the state never rests on colour alone. Each sign has a picture for a dark
and one for a light menu bar, because the clear band around it looks wider
when it is light. `StatusItemController` follows the appearance of its
button, which macOS takes from the picture behind the menu bar. The images,
and the tool that draws them, are in `assets/README.md`.

The app shows the faces only when the resource bundle has them all. With one missing it shows its name in every state, and the log names
the image. `scripts/swift/resources.sh` refuses to build without a source
image, so a package cannot lack one.

Assistive tools hear the app and its state, "Vapor, Paused" for example.
They hear "Vapor, Needs you" while Vapor waits for the user and the state
does not say so. The text names the state and never the face, because
"all in sync" is false for a file that cannot sync.

The Human Interface Guidelines ask for a
[template image](https://developer.apple.com/documentation/appkit/nsimage/istemplate)
in [the menu bar](https://developer.apple.com/design/human-interface-guidelines/the-menu-bar),
for more than [colour](https://developer.apple.com/design/human-interface-guidelines/color)
to carry a meaning, and for a text alternative to a custom
[icon](https://developer.apple.com/design/human-interface-guidelines/icons).
The menu bar page has no rule for a state sign on a menu bar item. The
symbols of the system set a badge the same way, at a corner with a clear
band around it.

## What moves under the hand

- `Design.Motion` (`Design/Motion.swift`) has every movement that a person
  starts. A view takes one with `moves(_:with:)`, which leaves it out with
  Reduce Motion.
- Several controls of which one is selected share one ground. A control
  marks itself with `standsOnSelection`, and the container draws the ground
  with `selectionGround`. The rows of the sidebar are views of AppKit, so
  its ground takes its place from `SelectionMetrics`.
- What is selected stands on `CardSurface(isSelected: true)`, the glass of
  the cards in the tint of the brand colour. No view tints a ground of its
  own.
- A card that a click opens or selects is a `Button` with
  `CardButtonStyle`, and a row that opens something has `RowButtonStyle`.
  The arrow on either is a `LeadSign`. A card with none of them does
  nothing.
- Every other button stands on `ControlGlass`, a thin capsule that the card
  shines through: `.vapor`, `.vaporProminent` for the one that matters,
  `.vaporDestructive`, and `.vaporIcon`, whose glass comes with the
  pointer. A `GlassTag` is the same glass around a word.
- An icon that reads something again is a `RefreshButton`.

## Windows as high as their content

The setup and the menu bar window have the height of what they show, up to
the visible part of the screen (`Design/ScreenRoom.swift`). What can get
longer stands in `UpTo`, a scroll view that is as high as its content while
there is room. A scroll view inside a fixed size takes the height of all
that it holds, so a list in the setup has a height of its own.
`WindowHeightTests` measures each page.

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
| `Sources/Vapor/` | the app itself, the main window, the menu bar image, and what the pages share (`PaneVisibility.swift`) |
| `Sources/Vapor/Design/` | the look: colours, sizes, type, buttons, icons, tiles, rows, the mark, and the orbs |
| `Sources/Vapor/Sidebar/` | the profile switcher, and the list of the places in the window: a page adds itself to `SidebarItem.all` with one entry, at its place in the fixed order |
| `Sources/Vapor/Home/`, `Review/`, `Activity/`, `Analytics/`, `Trash/`, `Settings/`, `MenuBar/` | the parts of the window and the menu, one view for each control group |
| `Sources/Vapor/Notices/` | the messages that the parts of the window share, one file for each |
| `Sources/Vapor/Setup/` | the setup window, its steps, the folder panel, and the list of the folders of a cloud |
| `Tests/VaporCoreTests/`, `Tests/VaporAppTests/` | the logic tests: of `VaporCore`, and of `VaporShell` and `Vapor` |
| `Tests/VaporTestSupport/` | the fake of the CLI calls that both test targets use; in no product |

A page lies on the panel of the window and does not size it, so a long
message never makes the window larger. A page that needs more height than
there is scrolls.

## App component model and lifecycle semantics

- Main window and menubar are separate app surfaces with different lifecycle responsibilities.
- Main window:
  - Hosts the whole UI (`ContentView`), Settings too.
  - Closing window should fully close UI, and remove Dock presence when no other window of Vapor (the setup) is open.
- Menubar (`NSStatusItem`, `StatusItemController`):
  - Remains available after main window closes.
  - Shows status/control actions, including reopen (`Open`) and full quit (`Quit Vapor`).
  - `Open` should focus the existing main window when already open (no duplicate windows).
- A start of Vapor while it runs, from Finder or Spotlight, opens the main window too, unless the setup is open alone, which then comes to the front. With the main window on the screen it only brings Vapor to the front.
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
