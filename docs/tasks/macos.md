# Vapor macOS task list

Plan reference: `docs/plans/macos.md`
Core tasks (runtime, engine, platform layer): `docs/tasks/core.md`
CLI tasks: `docs/tasks/cli.md`

Status legend:

- `[ ]` pending
- `[~]` in progress
- `[x]` complete

Scope of this list: macOS app surface work only; SwiftUI shell, menubar UX,
macOS-native lifecycle UI, and macOS distribution trust chain. Runtime,
engine, and platform work is in `docs/tasks/core.md`.

This file holds open work only. A task that is done leaves the file:
`CHANGELOG.md` and the git history record what landed. Task ids are
stable and are never reused.

## From the first real sync

What the owner wrote down on 2026-12-28 during the first sync of a real
folder. The work of the core is in `core.md` under the same title, and the
order is in `README.md` ("What the first real sync found"). A change of the look
is shown to the owner before its pull request merges.

- [ ] M3-32 (improvement) Give the button "Sign in with Google" the look of the app. The owner
      finds the one of today ugly, and it does not follow the design of Vapor (owner, 2026-12-28).
      It is Google's own picture, unchanged, by an earlier decision
      (`docs/specs/2026-12-26-mac-app-redesign.md` D4), so this needs a new decision there. Read
      first what Google's branding page allows for a custom button: the logo, the words, and the
      font (`assets/providers/google/README.md`). Done when the button looks like the other
      buttons of the app and keeps Google's rules. 2026-12-28.
- [ ] M3-33 (improvement) Use the picture of the Google account as the avatar of its profile. It
      cannot be changed by hand, and each new sign-in fetches it again. It replaces D7 and D79 of
      `docs/specs/2026-12-26-mac-app-redesign.md` for a profile with Google Drive, so a new
      decision goes there, also for the row "Color" in Settings. It gets the same glass as the
      orbs (`apps/macos/Sources/Vapor/Design/Orb.swift`) (owner, 2026-12-28). The request for the
      address of the account (`/about` in `core/providers/src/gdrive/folders.rs`) can ask for the
      link of the picture too, with the permission that Vapor has: check it on the test account.
      The daemon side fetches it, and it stays in the runtime directory, in no log and in no
      report. With no picture or no connection, the profile keeps its orb. Done when a profile
      with Google Drive shows the picture in each place that shows an orb, and a sign-in brings a
      changed one. 2026-12-28.
- [ ] M3-34 (improvement) Build a page for the end of the sign-in in the browser. Today it is one
      line of plain text, "Vapor is authorized. You can close this tab." (`SIGNED_IN_PAGE` in
      `core/cli/src/commands/auth.rs`). It needs a page for the success, the failure, and a
      sign-in that came too late, in the style of Vapor, light and dark (owner, 2026-12-28). The
      page loads nothing from the Internet, and holds no detail of the account. Done when the
      owner saw all three. 2026-12-28.
- [ ] M3-35 (improvement) Open each tab at once, and show a skeleton until its content is there.
      Activity took a moment to open in the first sync, and other tabs a little too: the app seems
      to change the tab only when the content is ready (owner, 2026-12-28). Measure first what
      holds the change. Done when each tab shows in the next frame, also with 100 000 files in the
      queue and 180 questions, and no skeleton flashes when the content is there already.
      2026-12-28.
- [ ] M3-36 (fault) Keep the card that a chart shows under the pointer inside the window and above
      everything. In Analytics it can be cut by the next card, by the sidebar, or by the edge of
      the window (`apps/macos/Sources/Vapor/Analytics/Charts.swift`) (owner, 2026-12-28). Done
      when it shows in full at the first and the last bar of each chart, in the smallest window.
      2026-12-28.
- [ ] M3-37 (improvement) Show how the sync goes on while Vapor has a question. "Vapor needs you"
      takes the place of the number of files, on Home and in the menu bar, so it reads as if the
      sync had stopped. The animation between the card of the local folder and the one of the cloud
      stops too (owner, 2026-12-28). The owner's idea: a carousel to swipe between the question and
      the sync. Design first with pictures. The words come from
      `apps/macos/Sources/VaporShell/Headline.swift`, and the numbers from `core.md` P-340. Done
      when both places show the question and the running sync at the same time or one swipe apart,
      with files done, files in all, and time left, and the animation runs while files move.
      2026-12-28.
- [ ] M3-38 (improvement) Show new numbers sooner: Home, its small analytics, Analytics, and
      Activity (owner, 2026-12-28). The app asks on a timer of 30 s
      (`healthTickIntervalSeconds`). Only Home asks each 4 s, and only while its state shows as
      moving (`HomeView.swift`). So Analytics and Activity wait up to 30 s, and so does Home as
      soon as it says "Vapor needs you". A daemon that tells the app what changed is the way that
      does not cost the battery, and it takes M3-15 with it. Done when a finished file shows
      within 2 s in an open window, and an app with no window open costs no more than today.
      2026-12-28.
- [ ] M3-39 (gap) Open the cloud folder of a Google Drive profile in the browser. The card of a
      folder on a disk opens the Finder, and the one of Google Drive does nothing
      (`apps/macos/Sources/Vapor/Home/PlaceTiles.swift`) (owner, 2026-12-28). The core knows the id
      of the adopted folder and gives the address: the app makes none. Done when a click opens that
      folder on the web page of Google Drive. 2026-12-28.
- [ ] M3-40 (improvement) Give the charts of Analytics names that say what they show. "Is it
      gentle?", "How much?", and "Which way" are so simple that the owner does not know what they
      are about (owner, 2026-12-28). Propose plain names for each title, part, and unit in one
      list, for example "Time to upload" and "Processor use", and let the owner choose. The new
      decision replaces D28 of `docs/specs/2026-12-26-mac-app-redesign.md`. The words are the
      `stats_` keys of `assets/locales/en.json`. Done when the owner agreed on the list and each
      chart says what it measures, in which unit, and for which time. 2026-12-28.
- [ ] M3-41 (improvement) Format each number for a person, as the sizes are today. A duration
      takes its one or two largest units (s, min, h, d, mo, yr), in place of the short form in
      D45 of `docs/specs/2026-12-26-mac-app-redesign.md`, and a count above 99 999 is short
      ("122k", "1.2M"), with the exact number under the pointer (owner, 2026-12-28). One place
      makes all of them, for the app, and the text of the CLI follows the same rules. `--json`
      keeps exact numbers. Done when no screen shows a bare number of seconds or a count of six
      digits. 2026-12-28.
- [ ] M3-42 (fault) Say what "Files at once" does. A number there is a ceiling. It never raises the
      count, and it closes the extra places for small files, so a person who sets 16 for more speed
      gets less. Done when the name or a line under it says that it is a limit, or when the number
      can raise the count too. 2026-12-28.
- [ ] M3-43 (improvement) Ask in the last step of the setup of a profile whether the first sync
      may use much more of this Mac, on by default (owner, 2026-12-28). It changes D75 of
      `docs/specs/2026-12-26-mac-app-redesign.md` and the steps of D9 of
      `docs/specs/2026-11-21-vapor-init.md`. The core does the work (`core.md` P-334), and `vapor
      init` gets the same step in the same change. Done when the switch is there, Home says that
      the first sync runs at full speed, and a person can end it there. 2026-12-28.

- [ ] M3-44 (improvement) Say what the switch "Sync this folder" in the settings of a profile
      does. The owner could not tell what it is for (owner, 2026-12-28). It turns the whole
      profile off and on: nothing syncs, and the files, the settings, and the sign-in stay
      (`enabled` in `vapor.json`). It stands between the direction and "Remove", explains itself
      only once it is off, and looks like the same thing as Pause. Design first: whether a person
      needs both this switch and Pause. If both stay, the name says "profile" and not "folder",
      and one line under it says what stops and what stays, also while it is on. Done when the
      owner agreed on the words, or when the switch is gone. 2026-12-29.
- [ ] M3-45 (improvement) Open a file from the page Trash, to look at it before it is restored
      (owner, 2026-12-29). A click opens a preview, and the menu of the row has "Open" and "Show
      in Finder". A folder opens in the Finder. The preview never changes the file in the trash:
      an app that saves into it would change what a restore brings back, so "Open" gives the app
      a copy to read or says that a save goes nowhere. Design that first. The rows are in
      `apps/macos/Sources/Vapor/Trash/TrashRow.swift`, and the core gives the place of each item.
      The question with two versions of a file can use the same preview. Done when a person can
      look at a file, an image, and a folder in the trash, and a restore afterwards brings back
      the same bytes. 2026-12-29.

## Diagnostics UX (IPC consumer)

What already ships: the app reads the daemon at its start, after each
action, and on the health tick, and gives each profile and the whole
install a state with the reason of the daemon
(`apps/macos/README.md` §The states). The window of the menu bar item
says the state of a profile, and offers its one action, Pause and Resume.
Every action drives the CLI
and shows its reason when it fails. The menu bar mark has a sign while
sync is in progress and while sync does not run, and it has a sign and
the brand colour while something waits for the user. A notification of
macOS tells the user, with a click that opens the window at that thing.
The page Help shows, for the selected profile, each file that cannot
sync, the pace and the limits, and the work in progress, and the page
Ignored lists the ignored paths.

Exit gate:

- User can understand "what is happening" and "why" from the app without
  shell access.
- Unresolved conflicts are discoverable (badge + notification), listable,
  and resolvable entirely from the app.
- Open decisions and the trash are discoverable, listable, and
  answerable or restorable entirely from the app.

## Profiles UX

What already ships: Settings > Profiles adds, renames, turns off, and
removes a profile, and changes its provider, its account, its folders,
and its mode (`apps/macos/README.md`).

Exit gate:

- Profiles can be fully managed from the app without CLI intervention.
- One-way sync modes cannot be enabled without the destructive-action
  warning; the app never silently deletes/reverts to converge a mirror.

## Distribution hardening

No open task before the first release. M5-1 and M5-7 come after it.

Exit gate:

- Every macOS release cycle validates the macOS trust chain automatically.

## Tests

Policy: `AGENTS.md §9`. Full taxonomy:
`docs/architecture/testing-strategy.md`. macOS-specific scope lives in
`docs/plans/macos.md §7.1`.

- [ ] MT-13 The test by hand of what no guest can show. It is one of
      the last tasks of the Mac app: the owner does it one time, on a
      Mac of their own, when almost all of the other tasks are done, so
      that the test covers the most complete version (owner,
      2026-12-23). An agent gives the installer and the steps, and
      writes down the result.
      1. A local folder in Documents, one in Desktop, and one in
         Downloads: what macOS asks for each, and what Vapor shows
         after a "no". A guest has System Integrity Protection off, and
         macOS asks nothing there. Optional, when an external disk is at
         hand: the same two questions for a local folder on it.
      2. A sign-in in the browser with the real consent page of Google
         and the test account. The suite has no Internet, and Google
         checks for a person.

## After the first release

Tasks that will be done, and that do not hold the first release. The word
after each id is the kind of the task (`README.md`). M5-1 and M5-7 wait
for the two Apple certificates. The first release is a prerelease, which
ships unsigned (`AGENTS.md` §7.1).

- [ ] M3-26 (gap) A button on the page Help makes the report of
      `vapor report`, shows the folder in the Finder, and says to read
      it before it goes into an issue. Today a person needs a terminal
      for it. Done when a person can make it with no terminal, and a
      Tier VM scenario presses the button. 2026-12-24.
- [ ] M3-27 (fault) Show the question of the direction that a profile has now. A person
      changes the direction of a profile two times, for example to "Push only" and back to
      "Pull only". The daemon was stopped and starts again, and for a moment its list still
      has the question of the direction before. In that moment Settings opens the question
      of "Push only" for a profile that pulls. Nothing wrong starts: the core compares the
      answer with the profile, refuses a yes for the other direction, and the app says why.
      The app takes the first question of a profile by its kind alone
      (`applyProfileSettings`). Done when it compares the mode, the provider, and the two
      folders too, and a test has both questions in the list. 2026-12-26.
- [ ] M3-28 (fault) Name the side of the disk in each question. Two cases say it wrong. A
      link or a special file on this Mac has the name of a file in a cloud folder on a disk:
      the button says "Keep the Cloud's File". And a question that shows before the app read
      the profiles says "On the disk" for Google Drive, until the next read. The words are
      made in `apps/macos/Sources/VaporShell/QuestionWords.swift`. Done when the app words
      the answer of the cloud side also in the first case, an unknown provider says "the
      cloud", and a test has both. 2026-12-26.
- [ ] M3-29 (fault) Say "This is settled" in Activity only for a question that is settled.
      When one read of the questions fails, the row of an open question says it. A read with
      no list means "no question" and also "no answer" (`remember` in
      `AppShellViewModel+Decisions.swift`). The timer does not ask again: the failed read
      counts as the answer until the number of questions changes or something else makes the
      app read them anew (`questions(for:)` in `DaemonHealthMonitor.swift`). Done when the
      app tells the two apart, a failed read is tried again, and a test lets one read fail.
      2026-12-26.
- [ ] M3-30 (test) Look whether a menu button stays lit after its menu closed: Export in
      Analytics, and the filter of Activity, when the pointer leaves the button while the
      menu is open. From reading the code, and nobody saw it. Done when a Tier VM scenario
      or a manual guest shows the button after the menu closed, and it is repaired if it
      stays lit. 2026-12-26.
- [ ] M3-31 (gap) Keep the keys of `state/app.json` that this build does not know, as
      `vapor.json` does. Today an older build that saves its own keys removes the setting of
      a later one. Before the first stable release that is allowed (`AGENTS.md` §1.1). Done
      when a test saves over an unknown key, and the key stays. 2026-12-26.
- [ ] M5-1 (test) Verify signed + notarized path end-to-end against a
      clean macOS host every release cycle, for the app and for the
      installer. `package.sh` reads the notarization status of each and
      checks the stapled app and the stapled installer, but that path has
      not run: no signing material exists yet. It needs two certificates
      in one `.p12`, Developer ID Application and Developer ID Installer
      (`docs/operations/release-process.md`). The unsigned installer is
      built and installed on a runner on every pull request. Done when a
      signed release passed these checks on a clean Mac.
- [ ] M5-7 (test) What a signed build shows for the background items. The
      first start gives "Login Item Added" for the app, and one "App
      Background Activity" each for `vapor` and `vapord`. In Login Items &
      Extensions the two jobs are items of an unknown developer. Both job
      files name the app now (`AssociatedBundleIdentifiers`, D18 of
      `docs/specs/2026-11-29-mac-app-ux.md`). On an unsigned build that
      changes nothing on the screen. Check with the Developer ID that
      macOS lists both jobs under Vapor, and count the notifications of
      the first start. Check on the same build that the administrator
      dialog of `vapor uninstall --dialog` has no line that Apple could
      not verify `vapor`: an unsigned build has that line. Check too that
      `vapor uninstall` removes that app from a terminal that has no
      permission for App Management. macOS protects a notarized app with
      it, and whether it stops root is not known. Done when each of these
      checks has its answer from a signed build in
      `docs/operations/macos/distribution-trust-chain.md`.

## Backlog

Ideas that may be done: an entry here never holds work back, and it
is not counted as open work (`README.md`).

- [ ] M3-15 (idea) One long-lived status connection in place of a CLI
      process for each health tick.
- [ ] M3-24 (idea) The trash of a profile that left `vapor.json`. Vapor
      keeps its items for the retention time, and `vapor trash list`
      shows them. Trash shows the items of the selected
      profile, so it shows them nowhere.
- [ ] MT-8 A place that any guest can take. A guest asks for one of
      the two places by name: the scenarios of the installed app and a
      default manual guest for the place of the shared guest, the
      scenarios of the install and `--guest --second` for the other
      (`docs/development/vm-verification.md`, "Places and the queue").
      So a run of app scenarios waits behind a default manual guest
      while the other place is free. The two prepared guests are the
      same, and a guest could take the place that is free. That
      changes what `--second` means, so the owner decides.
- [ ] M5-6 A job that opens the app one time when macOS lost the login
      item. macOS writes a new login item to disk a few seconds after
      the app registers it, so a restart of the Mac inside that window
      loses the item. The daemon and the supervisor run, the app does
      not start, and no menu bar item shows until the user opens the
      app, which registers the item again. `docs/product/install.md`
      says so. The fix would be in a job that already runs at login.
      First a Tier VM guest must show that a job can read from macOS
      that the item is lost, because a user who removed the item wants
      no such start.
