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

## Diagnostics UX (IPC consumer)

What already ships: the app reads the daemon at its start, after each
action, and on the health tick, and gives each profile and the whole
install a state with the reason of the daemon
(`apps/macos/README.md` §The states). The menu of the menu bar item
says the worst state, and offers its one action, Pause Sync and Resume
Sync, Sync Now, and Start Vapor at Login. Every action drives the CLI
and shows its reason when it fails. The menu bar mark has a sign while
sync is in progress and while sync does not run, and it has a sign and
the brand colour while something waits for the user. A notification of
macOS tells the user, with a click that opens the window at that thing.
The Diagnostics pane shows, for the selected profile, each file that
cannot sync, the pace and the limits, the work in progress, and the
ignored paths.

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

- [ ] M3-26 (gap) A button in the Diagnostics pane makes the report of
      `vapor report`, shows the folder in the Finder, and says to read
      it before it goes into an issue. Today a person needs a terminal
      for it. Done when a person can make it with no terminal, and a
      Tier VM scenario presses the button. 2026-12-24.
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
      shows them. The Trash pane shows the items of the selected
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
