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
and shows its reason when it fails. The menu bar mark turns the brand
colour while something waits for the user.

- [ ] M3-3 Implement diagnostics panel (throttle reason, queue depth,
      conflicts, failures, effective ceilings, utilization, the
      measured capacity of the link in each direction, idle-boost
      reason).
- [ ] M3-4 Implement per-intent "why stuck" diagnostics UI per
      `docs/architecture/ipc-contracts.md` diagnostics section (filterable
      list + per-row drill-down; surface `droppedEvents` and
      `suppressedEchoes`).
- [ ] M3-20 List the files that cannot sync. `vapor status --json`
      has `blocked` and `blockedFiles` (path, reason, next try). The
      state of a profile gives their count and the first one with its
      reason; the diagnostics panel has to name each of them.
- [ ] M3-8 Conflict notification: native user notification on
      `conflict` timeline events, opening the M3-9 pane. Timeline events
      are the trigger, never the ledger: the pane always lists from
      `vapor decisions list`, so the timeline's cap can never hide a
      conflict. The event's message names the file, and says how many
      more when one tick made several.
- [ ] M3-9 Decisions pane: every question waiting on the user, driving
      `vapor decisions list --json` / `show` / `resolve --json`
      (`docs/architecture/data-flow.md` §Decisions): one row per open
      decision with its plain-language question and its short option
      list as buttons, a Reveal in Finder affordance for a `conflict`
      row (its `evidence` names the original and the copy), and a native
      notification on `decision` timeline events. Kinds today:
      `conflict`, `root-missing`, `root-replaced`, `type-mismatch`,
      `unsyncable-name`, `one-way-mode`, `cloud-only-files`. No
      matching or resolution logic in Swift; the CLI and the daemon are the
      single engine (`docs/architecture/conflict-resolution.md`).
- [ ] M3-10 The `trash` settings in Settings: `enabled`,
      `retentionDays`, `useSystem`. The Trash pane itself is built: it
      lists, restores, and empties.
- [ ] M3-11 The options of a question about a sync root. A profile
      held on a missing or replaced root has its own state, with the
      question of the daemon as the reason. The window has to offer
      the decision's options there, which comes with the decisions
      pane (M3-9).
- [ ] M3-13 Sign-in notification: a native user notification when a
      profile starts needing a sign-in (the `sign-in` timeline event),
      opening the app at the sign-in notice. Shares the notification
      plumbing with M3-8 and M3-9. A prerelease build asks for a
      sign-in again after each update, because the keychain item names
      the binaries that may read it
      (`docs/operations/provider-auth-operations.md`).
- [ ] M3-14 Ignored paths: show the count that `vapor status --json`
      gives for each profile (`ignoredPaths`) and the list from `vapor
      ignored --json`, with the rule that hides each path.
- [ ] M3-25 The first "Open Vapor" on a busy Mac can leave the main
      window behind another app. `V11` of a Tier VM run found it (run
      1796972857-63954, a load of 25 to 32 on 12 cores): the window
      opened behind a Finder window, and the Finder was the active app
      in both pictures, 24 seconds apart. The cause is not proved. The
      suspect is `setDockVisible`, which asks macOS for the front in
      the same turn as it makes the app a Dock app. To make it show:
      load the CPUs inside a guest, press "Open Vapor" one time, and
      read which app macOS says is in front. The second press did not
      ask for the front at all. That was a fault of its own, and it is
      fixed.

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
      account. The create flow is the onboarding sequence re-entered
      from Settings (O-3); the others drive `vapor profiles enable`,
      `disable`, `rename`, and `remove`, and a running daemon takes
      each but `remove` with no restart.
- [ ] M4-2 Settings UI for profile-scoped override knobs (sync roots,
      ignore rules, resource ceilings, idle-boost, and the per-profile
      `syncMode` selector: `two-way` / `pull-only` / `push-only`). Surface
      each profile's effective mode and its mirror-driven revert/delete
      counts.
- [ ] M4-3 Safe profile disconnect/delete flows that leave other profiles
      untouched (`vapor profiles remove --json`: it keeps the trash and
      names its folder).
- [ ] M4-4 UI flows for multi-provider fan-out (same local root → multiple
      providers/accounts). The runtime allows two profiles on one local
      folder and refuses local folders that lie one inside the other
      (`docs/architecture/data-flow.md`, "Multi-profile watch
      coordination").
- [ ] M4-5 Strict-mirror safety UX for the one-way modes. The daemon
      already holds a one-way profile behind a `one-way-mode` decision
      until its warning is acknowledged, so the app's part is to show
      that question where the mode is chosen and in the decisions pane,
      with the destructive-action confirmation that Apple HIG asks for.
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
- [ ] M5-3 Verify LaunchAgent/login-item behavior stability across upgrades
      (upgrade from N-1 → N does not leave orphaned plists or duplicate
      login items). Tier VM (`docs/development/vm-verification.md`)
      gives the clean Mac for this: a scenario that installs the
      installer of release N-1 in a fresh guest, then the one of N,
      then the one of N-1 again, which is a rollback.
      It needs the older installer as an input of the run.
- [ ] M5-5 "Uninstall Vapor…" in Settings (D17 of
      `docs/specs/2026-11-29-mac-app-ux.md`). The command is there:
      `vapor uninstall`, with `--dialog` for a caller that has no
      terminal. The app part is left:
      - One alert says what goes and what stays, as `vapor uninstall
        --dry-run --json` reports it, with a box for the trash
        (`--empty-trash`). Then the app runs the command with
        `--dialog --yes --json` and ends itself.
      - The app removes its login item before the command, because
        macOS lets no other program do it, and registers it again when
        the command ends with any code but `step-failed`. With every
        other code nothing changed.
      - The app writes no log line once the command runs: one line
        makes `~/.vapor` again.
      - The app gives the command more than its usual 30 seconds. A
        person types a password in that time.
      - After `vapor uninstall` in a terminal, macOS still shows Vapor
        under "Open at Login", and the text of the command says how to
        remove the line. A mode of the app binary that removes the
        login item and ends with no window closes that: the command
        calls it one time, before it removes the app.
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

Exit gate:

- Every macOS release cycle validates the macOS trust chain automatically.

## First run and onboarding

The runtime side is in place: an install with no usable configuration
syncs nothing and creates no folder, `vapor status` says `unconfigured`
and names `vapor init`, which is the same first run from a terminal,
and `vapor profiles add` sets the first profile up with no restart. Owned here even though the runtime underneath is
cross-platform, because the onboarding UI is macOS-native; Windows and
Linux get parallel tasks in their own lists once those apps start.

Intent, from the project owner (2026-09-10): the first run of the app
asks before it creates. The user picks the provider for the first
profile, signs in when the provider needs it, confirms the two roots,
and only then does Vapor create folders, adopt roots, and start
syncing. The filesystem provider remains the default for the CLI and
for tests; the app never assumes it.

- [ ] O-1 Clarification pass, then the design: information
      architecture, step sequence, copy, and every UX state (unsigned
      account, folder picker cancelled, overlapping roots, provider
      needing a client id, sign-in refused, a folder that macOS has not
      let Vapor into). The sequence to start from: welcome; provider
      for the first profile (Filesystem, Google Drive; the list comes
      from the CLI so a new provider appears without app work); sign-in
      for a provider that needs an account, driving `vapor auth login
      --browser` and showing its result; local folder (a native folder
      picker, suggestion `~/Vapor`); cloud folder (the provider-aware
      suggestion, editable); sync mode, with the one-way choice behind
      the confirmation from M4-5; start at login, default on; a summary
      and a Start button. This is the order of `vapor init`, and it
      stays that way: the onboarding of the app and `vapor init` are
      the same onboarding, and a change to the steps of one changes
      the other in the same change set (`AGENTS.md` §2). The cloud
      folder step gets a menu of the account's folders, from the same
      listing as the CLI's (`cli.md` L1-8). More settings and options join the sequence
      as the owner defines them at the pass. Follows Apple HIG for
      onboarding: a single window, native controls, one decision per
      step, a Back path, no custom chrome.
- [ ] O-5 `autoLaunch` in a fresh `vapor.json`. The app writes a key
      only when the user changes it, so a default that a later build
      improves reaches the install. One default still lands in the
      file at the first start: the lifecycle core writes
      `autoLaunch: true` when it reads the setting for the first time
      (`auto_launch_enabled`, `core/lifecycle/src/manager.rs`), and the
      service it registers agrees with it. The `deviceId` next to it
      is the identity of the device, not a default. Decide with the
      start-at-login step of the onboarding (O-1) whether the core
      keeps that write.
- [ ] O-2 The gate. When the runtime reports an unconfigured install,
      the app opens the onboarding window on its own instead of
      the menubar-only surface; this is the one window that may appear
      without the user asking, and only while unconfigured. The daemon
      may already be bootstrapped, since it creates nothing until a
      profile exists, so the status shown during the flow is live.
      Finishing writes the first profile through `vapor profiles add
      --json`, which composes it in the running daemon; the app
      then returns to menubar-first behaviour. Quitting mid-flow leaves
      the install unconfigured and the next launch asks again.
- [ ] O-3 Re-entry. "Add profile…" in Settings reuses the same steps
      for a second profile (this is the create half of M4-1); the
      provider list, the pickers, and the validation are shared, not
      copied. A running daemon starts the new profile with no
      restart.
- [ ] O-4 Copy in `assets/locales/en.json`, logic tests for the step
      model and the gate (which state opens the window, what each
      answer writes, what a cancel leaves behind), no UI tests in Tier
      1, Tier VM scenarios for the flow, and the list of what the owner
      judges: fresh install shows
      the flow, nothing exists under the home until Start, Google Drive
      sign-in round-trips, the filesystem choice creates exactly the
      two folders chosen.

Exit gate:

- A fresh install creates no folder, adopts no root, and syncs nothing
  until the user finishes onboarding.
- The first profile can be created for either provider without the
  CLI, and the same flow adds a second one from Settings.

## Tests

Policy: `AGENTS.md §9`. Full taxonomy:
`docs/architecture/testing-strategy.md`. macOS-specific scope lives in
`docs/plans/macos.md §7.1`.

- [ ] MT-2 Tier VM scenarios that the first version does not have
      (`docs/development/vm-verification.md`): the consent of Sign In
      in the browser, the configuration issue box, the ignore rules
      editor and the language picker of Settings, the action Sync now,
      and the login item approval hint. The upgrade
      and the removal scenarios belong to M5-3 and M5-5.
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
