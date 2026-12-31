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
  - The whole UI: Home, the questions, what synced, the numbers, the
    trash, and Settings.
  - Dock-visible while the window is open.
- **Setup window** (`Window` single-instance scene, `setup-window`)
  - The setup of a profile: the first one, and "Add Profile…".
  - Dock-visible while it is open, as the main window.
- **Menubar component** (`NSStatusItem` with a small window of the app,
  called the menu here)
  - Always-on quick status and control surface while the app process is
    running.
  - Owns user-facing lifecycle actions (`Open`, `Quit`).
- **Background daemon** (`vapord` LaunchAgent)
  - Independent runtime for sync execution and durability.
  - Keeps running when only the UI window is closed.
  - Ships inside the same `Vapor.app` bundle at `Contents/MacOS/vapord`.

## Expected lifecycle behavior

- Auto-launch at login starts `vapord` and keeps Vapor as a menubar surface
  without opening the main window.
- Closing the main window closes the UI and removes Dock presence, when
  no other window of Vapor is open (**The Dock**, below).
- Closing the main window does not stop `vapord` and does not remove
  menubar status/control.
- Reopening from menubar focuses the existing main window when present, or
  restores it when closed. Everything that leads to the window goes
  through `AppShellViewModel.openMainWindow(onProfile:pane:byUser:)`.
  The window stays on its place when the caller names none, also after a
  close. A place that the build does not have gives Home.
- A browser sign-in that the user started from the app and that ends well
  does the same, so the app is in front of the browser again.
- A start of Vapor while it runs (Finder, Spotlight) opens the main
  window the same way. A start at login opens none.
- The setup window is the one window that opens with no click: at the
  first start of the app on an install with no profile, one time. The
  app records that start in `<vapor_dir>/state/app.json`. Until Start
  the app registers no job and no login item: `vapor service
  bootstrap` answers `not-set-up` with no profile. Start registers both,
  closes the window, and opens the main window on the new profile. The
  close button of the window is Cancel. While the setup is open with no
  main window, a start from Finder brings the setup to the front, and so
  does a sign-in from it that ends well.
- For a window that the user opens, Vapor asks macOS for the front at
  the click, and one more time when the window shows and another app is
  in front. macOS can refuse the first request, and another app can come
  to the front before the window is there. The window would then stay
  behind that app. A window that a sign-in opens gets no second request.
  An app that comes to the front after the window shows stays there. For
  each opening the log says `Main window shows` with `inFront`.
- Quitting from menubar performs full shutdown semantics (stop daemon,
  then terminate app process). The daemon installs SIGTERM/SIGINT handlers
  via `core/platform/process::macos` so `launchctl kill TERM` (or Ctrl-C
  in dev) exits its tick loop cleanly at the next tick boundary.
- The end of the app ends the browser sign-ins that still wait for the
  user, the one of the setup too.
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
  now. With `autoLaunch` off neither of them starts anything: the pause
  ends, and sync is off. The pause outlives Quit Vapor: an app
  that starts again shows it. Pause and crash counters are reported by
  `vapor service status [--json]`. See `docs/operations/macos/launchagent-policy.md` for the
  full backoff schedule, plist policy, and validation scenarios.

## The profile that the window shows

One profile of the install is selected,
`AppShellViewModel.selectedProfile`, and every place of the window shows
that one. The user selects it in the switcher at the bottom of the
sidebar. Home and the page Help also say what is of the whole install: a
settings file that does not parse, a service that does not run, and the
limits, which are one budget for every profile. The menu shows one
profile too, which is its own choice: the first one that needs the user,
or else the one of the window.

A window that opens picks the profile in this order
(`ProfileSelection`):

1. The profile that the caller names, such as the menu with the action
   of the state that it shows.
2. The profile in the worst state that needs the user.
3. The profile that the user selected last, also among several that are
   in an equal state.
4. The first enabled profile of `vapor.json`.

A daemon that is still between two states, as after its start, can come
to a profile that needs the user a moment later. So a window that opened
by this rule follows it until the daemon is ready, for 23 seconds at
most, or until the user selects a profile. From then on the window stays
on its profile, also when another one starts to need the user. The
switcher then has a dot, and its list says the state of each profile.

The app keeps the last selection of the user between two starts in
`<vapor_dir>/state/app.json`, which no other part of Vapor reads, with
what its notifications told (below), the orb that the user chose for a
profile, and the appearance of the app (`auto`, `light`, or `dark`). It
gives its windows that appearance before the first one shows. It writes the file when one of
them changes, through a temporary file with the mode `0600` and a
rename, and it makes no directory for it. A file that is missing,
damaged, or about a profile that is gone means that there is no last
selection and nothing told.

## The notifications

The app tells the user through a notification of macOS what waits for
them: a question, a sign-in, files that cannot sync, or the pause after
repeated crashes. The trigger is each read of the daemon below, the
status and the list of questions: no read of its own, and never the
timeline, which the daemon keeps in memory only. `NotificationPlanner`
turns a read into posts and removals, and `MacUserNotifier` gives them
to Notification Center.

- macOS asks the user one time. The app asks at the first read that
  finds a profile, and posts nothing until the user answers. A post at
  the moment of Allow shows no banner, so the app waits 3 seconds
  (`VaporConstants.Notification.firstPostDelaySeconds`) and reads again.
- Each profile and kind has one entry in Notification Center, which a
  new post replaces. A read that finds new things of several profiles or
  kinds gives one notification, "Vapor Needs You", with a count of each.
  A group that it names loses its own entry. That entry changes with
  what it names: when one of those things ends
  or its count changes, it shows the new counts, and with one thing left
  that thing gets its own entry. A click on it opens the profile of all
  those things, if they have one.
- One entry gets at most one banner in 10 minutes
  (`bannerIntervalSeconds`). A new thing inside that time changes the
  entry with no banner (a passive notification). Files that cannot sync
  get a banner when a profile goes from none to some. A count that
  changes later, up or down, only changes the entry.
- `app.json` holds what was told: the questions by profile, the
  sign-ins, the count of files that cannot sync, the pause, and the time
  of each banner. A new start tells what came while the app did not
  run, and nothing that it told before. A read with no status, as while
  the daemon is stopped, changes none of it. Nor does a profile that
  starts, or that starts again with new settings: until its first check
  of the cloud folder it does not know whether a sign-in waits.
- When a thing ends, its entry leaves Notification Center.
- While the main window is open and in front, a notification goes to
  Notification Center with no banner.
- A click opens the window through `openMainWindow` on the profile of
  the notification: at Review for a question, at Home for the rest.
- A notification names at most a file, by its name, and a count. A log
  line names the kind and the profile, never a file.
- With notifications refused, the app posts nothing and remembers
  nothing new, so a later Allow in System Settings tells what waits.
  The window and the menu say the same things in every case.
- While "Uninstall Vapor…" removes Vapor, the app asks nothing, posts
  nothing, and writes no `app.json`, also for a read that came before
  the removal. A click on a notification opens nothing then.

## How a place opens

To lay out and draw a page holds the app for some frames. So a click on a
place in the sidebar gives the new title and an empty page in the next
frame, and the content in the one after it. In a guest, in a first sync of
100 000 files with 180 open questions, the first frame of Activity came
after 84 to 146 ms before, and after 8 to 47 ms now. A window that opens
shows its page with the first frame.

A page whose content nobody read yet shows the shape of it, and only when
the read takes longer than 400 ms. Content that is there already comes with
no shape before it.

The value of a chart under the pointer is a card that the window draws, over
the pages and the sidebar. It stands over its step, moves aside at an edge
of the window, and goes under the step where there is no room over it.

## When the app reads the daemon

One read is `vapor service status --json` and, when the daemon runs,
`vapor status --json`. `DaemonHealthMonitor` owns the moments:

- **At the start of the app**, once its launchd job is registered.
  Until the first answer the menu and Home say "Checking", because
  nothing is known yet.
- **After each action** that the app starts: Sync Now, Pause, Resume,
  Turn On, Restart, a sign-in, the start-at-login toggle, and Start Again
  after a crash loop.
- **When the menu or the main window opens**, so that a person who
  looks sees the state of now.
- **When the daemon says that something changed** (the section below).
- **When a form of Home had its time.** While something waits for the
  user, the large words are those of the sync that runs or, with none,
  those of what waits. Neither goes before it was there for 5 seconds
  (`ProfileState.formStays`), and the daemon sends nothing at that moment.
- **On a timer**, 30 seconds after the last read
  (`VaporConstants.Daemon.healthTickIntervalSeconds`), for what nobody
  tells: a daemon that crashed, a daemon of an earlier build, and a
  message that got lost.

The status counts the open questions and does not hold them. So a read
also asks for `vapor decisions list --json` when the count or the
revision of the questions of a profile changed, and when the menu or
the window opens. The revision moves at each change of a question: one
that comes or goes in the same 30 seconds as another one, and one that
gets other words, both keep the count.

The status has no row for a disabled profile, and no row at all while
the daemon is stopped. So a read also has the list of the profiles
(`vapor profiles list --json`), whose `profiles` depend on `vapor.json`
alone: the command runs again only when that file is another one or
changed (`SyncProfileReader`). A read at rest looks at the file and
starts no process for the list. A command that failed for a reason
outside the file, such as its time limit, runs again at the next read.
The same answer has `removals`. Only Settings reads
them (below), because a removal of a profile ends with no change of
`vapor.json`.

The timer finds no change on a quiet device, and its read stays at two
processes.

### The messages of the daemon

The daemon sends a message of macOS (`notify_post`) when something
changed, and the app reads then. A message has a name and no content, so
no path and no state goes this way: every answer comes from the CLI. The
name begins with `user.uid.<uid>`, which macOS keeps for the processes of
that user, and ends with a tag of the runtime directory, so the daemon of
a checkout or of a test never wakes the app of the real install. The app
takes the names from `vapor service status --json` (`messages`), which
answers with the daemon stopped too, and `MessageListener` listens.

| Message | Sent when this changed | The app listens |
|---|---|---|
| `state` | the state of a profile and its reason, a needed sign-in, the questions, the files that cannot sync, a needed restart, the settings, and work that lasts 2 seconds or more, with its pace | always |
| `progress` | an entry of the timeline, the length of the queue, the pace, a scan, the files that are still written, the counts of a mirror | while Home, Activity, Analytics, or the menu is on the screen |

The daemon decides in one place (`core/daemon/src/change_messages.rs`),
from the status that it publishes. A figure that moves all the time, such
as the load or the rate, sends nothing. Nor does a figure inside a text,
such as the time until the next try: two texts that differ only in their
figures count as one. `state` goes out at once. `progress` waits a
quarter of a second first, because a small file is queued and done in a
moment, and one message says both. After that each goes out at most one
time in 1.5 seconds (`APP_MESSAGE_GAP_MILLIS`), and the last change always
goes out. One more goes out with the first answer of a daemon, and one at
the end of an orderly stop.

After a message the app reads `vapor status --json` alone. It makes the
whole read when the last one is 30 seconds old, when no daemon ran at the
last one, or when the status fails, and then reads again until the daemon
arrived, as after an action. Messages that come during a read give one
more read. So an app with no window starts one process for a change of the
state, and none for a file that syncs.

A read that only a message caused shows what it finds and starts nothing.
When a terminal sets the first profile up while the app is open, the app
registers its jobs and its login item at the next read of the timer, and
not at the message: the terminal can still register the same jobs at that
moment, and two installs at one time fail.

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

Activity, Home, and the menu show what synced last. They ask for the
events themselves, with one `vapor timeline --json` for all three. It has
the cursor of the last answer (`--after`), so it brings only the entries
that are new, however many the daemon holds. They ask when
one of them comes on the screen, and with each read above, once for an
action and the reads that follow it. One answer holds the events of every
profile, so another selected profile starts no process. While none of
them is on the screen (another place shows, or the window is closed,
minimized, or covered), or with no profile, the app asks nothing. The
one exception is the first read of the daemon after the app starts: it
asks for the events one time, so the menu has them when it opens. The
last answer stays in memory while nobody looks, and a place that comes
back shows it until the next one is there.

Analytics and Home ask for the numbers with `vapor stats --json`, by the
same rule.

Review lists the questions itself, with one `vapor
decisions list --json`: when it comes on the screen, when another
profile is selected, after an answer, and with a read above that no
further one follows. While it is not on the screen it starts nothing.

Trash lists the trash itself, with one `vapor trash list
--json`: when it comes on the screen, when another profile is selected,
and with the last of several reads above that follow each other. After a
restore or an Empty it is the first one too: Empty is off until that
list is there. The trash commands need no daemon, so the page works
while sync is stopped. An Empty carries the mark that the list gave for
the place, so the CLI deletes the items that the user confirmed or
nothing. When it refuses because the place changed, the app lists the
trash again and asks again, also behind another window. The page names
each trash folder that the CLI could not read, and each reason why the
CLI could not tell every place, such as a `vapor.json` that cannot be
read; with one of them, a list with no item is no empty trash. A row
has Restore only when the list gives its item a `restoresTo`, and Empty
asks only about a place that the list gives no `refusal`: the CLI
decides what the sync mode of the profile allows, and the app has no
rule of its own. While the page is not on the screen it starts nothing
else.

The page Help takes the pace and the limits from the read above, and
starts two reads of its own: the work in progress, and the files that
cannot sync. The page Ignored starts the second of them and the walk of
the ignored paths, and Help never starts that walk.
`vapor diagnostics --json`, for the
work in progress, runs when the page comes on the screen and with a read
above that no further one follows. It asks the daemon, so it runs only
while the last read above had an answer of the daemon; with none the
page says that the work shows while sync runs. `vapor blocked --profile
<id> --json`, for the files that cannot sync, runs at the same times,
but only while the status counts such a file for the profile, the
profile does not run, or the daemon does not answer: the list is in the
state database. `vapor ignored --profile <id> --json` walks the whole
local folder, so it runs when the user opens the page, when another
profile is selected, when the count of the last full scan changes, when
a wait for ignore rules that Vapor cannot read begins or ends, and
at Refresh, and never with each read above. A window that was covered and
shows again starts no walk, and a daemon that does not answer gives no
count, which is no new one. One walk runs at a time, and the page keeps
the list that it has while it runs: an open of the page while a walk
runs starts no second one, Refresh ends the walk before it, and a page
that leaves the screen ends it. A read that fails shows its reason in
place of the list until a read succeeds. While the page is not on the
screen it starts nothing.

An action that the CLI refuses shows the CLI's own message at the
place of the action: under its button or toggle, or in the menu. A start or a restart in the crash-loop pause is a
failure too, although the command ends with no error, because only the
user ends the pause. A start that the guard holds for some seconds is
not a failure: the supervisor does it when the wait ends, and the state
says "Checking" and how long the start waits. The state itself always
comes from a read of the daemon, never from the failure of an action.

The message goes when the user starts another action. It also goes
when a read shows that what failed has happened after all:

| Failed action | The read that ends its message |
|---|---|
| the start of the daemon with the app | a daemon answers |
| Restart | a daemon answers again after a read with no answer |
| Start at login | the setting changed |
| Start Again | the pause is over |
| Sync Now | a scan runs |
| Pause, Resume | the profile is paused, or is not paused any more |
| Sign In | that profile no longer waits for a sign-in |

Each profile has its own Sign In, and more than one can fail. So that
message shows at the button of its profile, and another action leaves
it: only a new sign-in of that profile, or the read in the table, ends
it.

An answer to a question runs next to the other actions, for minutes when
it copies a large file to a trash. So its message shows at its question,
it replaces no message of another action, and another action leaves it.
It goes with the next answer to that question, with the question when
that one closes later, and when the user leaves the page. The app has
its own words for a question that changed and for one that is closed,
because those of the CLI name a command, and shows the words of the CLI
for each other cause.

A setting that could not be written keeps its message until the next
action, because no read of the daemon speaks of it.

## Settings

Settings is a place in the main window, and "Settings…" in the app menu
goes there. Its first page has the profiles, start at login, the
language, and, at its end, "Uninstall Vapor…". The others are one step
behind it, with a way back: Performance has the limits of the device,
Ignored and Trash hold their groups of `vapor.json`, Help has the files
that cannot sync and the restart, and each profile has a page of its own.
Settings stays on the page that was open last. An action that a person
could regret asks first in a sheet with a picture and two buttons. The
answer has the destructive style where nobody can undo it: the removal of
a profile, the uninstall, and the confirmation of a one-way mode. A
sign-out and another folder have the plain style.

A control of Performance, Ignored, or Trash writes one field of its
group of `vapor.json`, under the lock of the file, and keeps every other
field. The daemon takes each of them live. When Settings opens, the
app reads the file again if it changed since the last read, as it does
with each read of the daemon.

While "Uninstall Vapor…" runs its command, the whole window is off, and
no read or change of a page starts the CLI or writes a file: also not one
that a read of the daemon, the end of another read, or a field that
loses its focus starts. Each of them asks `mayUseTheRuntimeDirectory`
of the view model first.

A change of a profile goes through the CLI: `vapor profiles rename|set`
with the change on stdin, `enable`, `disable`, `remove`, and `vapor
auth logout`, each with `--json`. A refusal shows its message on the
page, and a profile that is gone already (`profile-unknown`) is no
failure. A change to a one-way mode comes back with the question of the
daemon, and the app shows it at once. After Cancel the profile waits,
and its page offers the mode again or two-way.

A click on the card of a folder on Home shows it: in the Finder for a
folder on a disk, and in the browser for one in a cloud. For the second
the app runs `vapor profiles link <id> --json` at the click, opens the
page, and keeps no link. The browser uses the account that it is signed
in to, which can be another one than that of the profile.

Change… of a folder takes the folder panel of macOS for a folder on
the device, and the folder list of the setup in a sheet for a cloud
that is not on the device. The app then runs `vapor profiles check`
with the pair of folders that the profile would have, as `profiles set`
judges it, and one sheet says what the daemon does by the side, the
mode, and what is at the path. A problem of the check, or a folder that
nobody could look at, stops the change in a sheet with OK alone. A
folder that macOS keeps Vapor out of goes through with the words of the
setup: macOS asks for access when sync starts. The
change itself is `vapor profiles set` with the path on stdin. A one-way
profile then waits for its confirmation with no sheet: the question
about the folder in Review comes first. "Add Profile…" under the
profiles opens the setup of a profile.

Change… of the provider opens the setup window for the profile that
exists, with four of its steps: the provider, the sign-in when that
provider has accounts, the cloud folder, and what happens. The profile
keeps its folder on the device and its mode, and it syncs on. The
sign-in goes under the id of the profile and the new provider, where it
waits (`vapor auth login --profile --provider`), and a later setup goes
on at the cloud folder with it. The last step says what the daemon does
with the folder, and it names that folder. A
folder that nobody could look at stops the change there too. Change
Provider is one command, `vapor profiles set` with the provider and the
folder on stdin, and it ends the sign-in to the provider before. Cancel
removes only the sign-ins that this setup stored (`vapor auth logout
--profile --provider`), and nothing else was written.

While the setup of the change is open, the other settings of that
profile wait, and its page says so: the last step says what happens for
the folder and the mode that the profile had when the setup opened. The
title of the window has the name of the profile, and "Change…" of any
profile brings the open setup to the front. A folder in the cloud that
got no answer, such as with no route, is checked again by "Try Again",
and when the step comes again. After Cancel, and after a change that is
refused when the window is closed already, the app removes only the
sign-ins that `vapor auth status` still lists as waiting: a terminal can
have given the profile that provider in the meantime.

**The Dock.** The main window and the setup put the app in the Dock, and
the menu does not. The app leaves the Dock with its last window: the main
window or the setup, in any order. macOS puts another
app in front when an app leaves the Dock, and can refuse it the front
after that, so a window that is still open would be behind that app. The
rule is in one place (`leaveDockWithLastWindow`), and the close of each
window calls it.

Settings reads more than a read of the daemon gives:

- The account of the selected profile, with `vapor auth account
  --json`: one time for each profile while Settings is open, and
  again after a sign-in, a sign-out, or a change of the provider. A
  provider whose cloud folder is on the device (`cloudOnDevice` of
  `vapor providers --json`) has no account, and the app asks nothing.
  The address of the account never goes into the log of the app. When
  the cloud cannot say whose account it is (`unreachable`,
  `rate-limited`, `no-answer`), the row gives the reason and still
  offers Sign Out, which needs no cloud.
- The picture of an account, with the same command: `vapor profiles list
  --json` names the one that is on this Mac (`picture`), and the app asks
  one time after its start for one that is missing, and again after a
  sign-in and a sign-out.
- The removals that are not over, from `vapor profiles list --json`:
  when Settings opens, after a removal, and, while one is listed, with
  each read of the daemon that no further read follows. The app tries
  none again while a listed profile has its id: the command would remove
  that profile. The row then says that Vapor goes on by itself.
- The counts of a one-way mirror, from the status of each read.
