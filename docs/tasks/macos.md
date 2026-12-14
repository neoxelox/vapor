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
says the worst state, and offers its one action, Pause sync and Resume
sync, Sync now, and Start Vapor at login. Every action drives the CLI
and shows its reason when it fails. The menu bar mark has a sign while
sync is in progress and while sync does not run, and it has a sign and
the brand colour while something waits for the user. A notification of
macOS tells the user, with a click that opens the window at that thing.
The Diagnostics pane shows, for the selected profile, each file that
cannot sync, the pace and the limits, the work in progress, and the
ignored paths.

- [ ] M3-10 The `trash` settings in Settings: `enabled`,
      `retentionDays`, `useSystem`. The Trash pane itself is built: it
      lists, restores, and empties.

Exit gate:

- User can understand "what is happening" and "why" from the app without
  shell access.
- Unresolved conflicts are discoverable (badge + notification), listable,
  and resolvable entirely from the app.
- Open decisions and the trash are discoverable, listable, and
  answerable or restorable entirely from the app.

## Profiles UX

- [ ] M4-1 App UI flows to create, rename, enable/disable, and
      delete profiles; bind each profile to a provider + authenticated
      account. The create flow is the setup window, which Settings
      opens with `AppShellViewModel.openSetup()`; the others drive `vapor profiles enable`,
      `disable`, `rename`, and `remove`, and a running daemon takes
      each with no restart.
- [ ] M4-2 Settings UI for profile-scoped override knobs (sync roots,
      ignore rules, resource ceilings, idle-boost, and the per-profile
      `syncMode` selector: `two-way` / `pull-only` / `push-only`). Surface
      each profile's effective mode and its mirror-driven revert/delete
      counts.
- [ ] M4-3 The delete flow of a profile in the app: one alert that says
      what goes and what stays, then `vapor profiles remove --yes --json`,
      which runs with the daemon up and leaves the other profiles alone.
      The app shows the trash folders that the answer names, and a
      removal that is not over with what it waits for
      (`core/cli/README.md`).
- [ ] M4-5 Strict-mirror safety UX for the one-way modes. The daemon
      already holds a one-way profile behind a `one-way-mode` decision
      until its warning is acknowledged. The Decisions pane shows that
      question, with the destructive-action confirmation that Apple HIG
      asks for, and the setup of a profile asks it after Start. What is
      left is the same where Settings changes the mode.
      The copy states what cannot be undone, in the words of
      `docs/architecture/sync-modes.md` §Safety: the local trash keeps
      what a mirror removes on this device, each provider keeps what a
      mirror removes in the cloud in a trash, and an overwrite has no
      undo.

Exit gate:

- Profiles can be fully managed from the app without CLI intervention.
- One-way sync modes cannot be enabled without the destructive-action
  warning; the app never silently deletes/reverts to converge a mirror.

## Distribution hardening

- [ ] M5-1 Verify signed + notarized path end-to-end against a clean macOS
      host every release cycle, for the app and for the installer.
      `package.sh` reads the notarization status of each and checks the
      stapled app and the stapled installer, but that path has not run:
      no signing material exists yet. It needs two certificates in one
      `.p12`, Developer ID Application and Developer ID Installer
      (`docs/operations/release-process.md`). The unsigned installer is
      built and installed on a runner on every pull request.
- [ ] M5-7 What a signed build shows for the background items. The
      first start gives "Login Item Added" for the app, and one "App
      Background Activity" each for `vapor` and `vapord`. In Login
      Items & Extensions the two jobs are items of an unknown
      developer. Both job files name the app now
      (`AssociatedBundleIdentifiers`, D18 of
      `docs/specs/2026-11-29-mac-app-ux.md`). On an unsigned build that
      changes nothing on the screen. Check with the Developer ID that
      macOS lists both jobs under Vapor, and count the notifications of
      the first start. Check on the same build that the administrator
      dialog of `vapor uninstall --dialog` has no line that Apple could
      not verify `vapor`: an unsigned build has that line. Check too
      that `vapor uninstall` removes that app from a terminal that has
      no permission for App Management. macOS protects a notarized app
      with it, and whether it stops root is not known.
- [ ] M5-8 An install does not end the app that runs. Tier VM `V143`
      installs a build over another one with the app open. The daemon
      and the CLI are the installed build within about a minute,
      through the supervisor, but the app process keeps the code of
      the build before until the user quits it or logs out, and that
      app drives the new CLI. The options:
      1. `must-close` in the distribution of the installer: the
         Installer asks the user to quit Vapor first, and Quit also
         stops the daemon, so sync stops until Vapor opens again.
      2. The app sees its own bundle replaced, as the supervisor sees
         its binary, and starts itself again. The daemon goes on.
      3. No change.
      The owner decides. Until then `V143` notes the build that the
      open app shows, and asserts the installed build only after Quit
      and an open.

Exit gate:

- Every macOS release cycle validates the macOS trust chain automatically.

## Tests

Policy: `AGENTS.md §9`. Full taxonomy:
`docs/architecture/testing-strategy.md`. macOS-specific scope lives in
`docs/plans/macos.md §7.1`.

- [ ] MT-2 Tier VM scenarios that the first version does not have
      (`docs/development/vm-verification.md`): the consent of Sign In
      in the browser, the configuration issue box, the ignore rules
      editor and the language picker of Settings, the action Sync now,
      and the login item approval hint.
- [ ] MT-6 Tier VM scenarios against a real cloud provider. A manual
      guest can have the Internet (`./scripts/vm.sh --guest
      --internet`), and a run of the suite cannot. A Google Drive leg
      needs the dedicated test account and a folder of its own for
      each run. The sign-in no longer needs a person each time: the
      token of the account is in the gitignored `.env` as
      `VAPOR_E2E_GDRIVE_TOKEN` (`docs/development/e2e-verification.md`), and `vapor auth login
      --token -` takes it inside a guest. Decide with the
      owner whether it is a leg of `./scripts/release.sh` next to the
      Drive leg of Tier E2E (`./scripts/e2e.sh --provider gdrive`).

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
