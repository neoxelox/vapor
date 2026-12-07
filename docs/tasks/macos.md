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

What already ships: the health tick reads `vapor status --json` and
maps run state, throttle state, queue depth, and failed count onto the
surface state with the daemon's reason; `Pause`, `Resume`, and `Sync
now` drive the CLI; the menu bar mark turns the brand colour while a
decision waits; the sign-in notice has a Sign In button.

- [ ] M3-2 The full menubar state model: the per-state copy and
      controls beyond what the health tick shows today. The run state
      `unconfigured` shows as paused with the daemon's reason until the
      first-run flow exists (O-2).
- [ ] M3-3 Implement diagnostics panel (throttle reason, queue depth,
      conflicts, failures, effective ceilings, utilization, the
      measured capacity of the link in each direction, idle-boost
      reason).
- [ ] M3-4 Implement per-intent "why stuck" diagnostics UI per
      `docs/architecture/ipc-contracts.md` diagnostics section (filterable
      list + per-row drill-down; surface `droppedEvents` and
      `suppressedEchoes`).
- [ ] M3-20 Show the files that cannot sync. `vapor status --json`
      has `blocked` and `blockedFiles` (path, reason, next try), and
      the queued count no longer holds them. The menu bar state and
      the diagnostics panel have to name them with the reason, and the
      state must not read "syncing" for them. A change under a folder
      that waits for its scan shows as `reconcile.state: waiting` with
      the count in `reconcile.detail`; the syncing state has to cover
      that too.
- [ ] M3-5 Implement the live timeline tab (bounded buffer; default 1000
      events; non-persistent across relaunch; say so when the answer
      was `truncated`).
- [ ] M3-6 Tests for timeline ordering, truncation at max length,
      IPC field-omission.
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
- [ ] M3-10 Trash pane: what Vapor removed on this device, driving
      `vapor trash list --json` / `restore --json` / `empty --yes
      --json`, with the reason and the original path per row and a
      Restore action; the `trash` settings (`enabled`,
      `retentionDays`, `useSystem`) in Settings. Each row also has its
      place (`location`: `device`, or `cloud` for the trash of a cloud
      folder on a disk), and `empty` takes `--location`, so the pane
      asks once for each place.
- [ ] M3-11 Root state: a profile held on a missing or replaced sync
      root (`run.reason` naming the decision) shows as its own state
      with the decision's options, not as a generic error.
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
- [ ] M3-16 The state before the first read of the daemon. The app
      reads the daemon 30 seconds after its start, and until then the
      menu and the Dashboard show `Idle` with the provider
      `Filesystem`, whatever the daemon does. Read the daemon once at
      the start, and show that the state is not known until an answer
      is there. Found by Tier VM (`./scripts/vm.sh`), whose state
      scenarios wait for the first read.
- [ ] M3-17 The screen answers an action late. The app reads the
      daemon each 30 seconds only, so after Sync now, Restart sync, or
      a change of the start-at-login toggle the menu and the Dashboard
      show the old state for up to 30 seconds. Read the daemon right
      after each action that the app starts. Related: M3-15.
- [ ] M3-18 The menu item `Toggle auto-launch`. It does not say
      whether the setting is on, and it names the setting in another
      way than the Dashboard and Settings ("Start Vapor at login").
      Show it as one item with a checkmark and the same wording.
- [ ] M3-21 Sign In while a sign-in waits. The button is off while
      `vapor auth login --browser` runs, so a user who closed the
      consent tab waits until the app ends the command, 5 minutes
      later. The CLI waits 30 minutes for a slow consent since
      2026-11-24, and answers a late one with a page that says to
      start again; the app does not take that wait, because 30 minutes
      with the button off is worse than a consent that came too late.
      Let the button start the sign-in again (and end the command that
      waits), then give the app the wait of the CLI. With several
      profiles on hold the waits add up today, one after the other.
      Found by the review of the pull request, 2026-11-24.
- [ ] M3-19 "Start Vapor at login" set to off stops sync at once. On
      macOS the removal of a launchd job ends its process, so the
      toggle stops the daemon while the app stays open, and
      `vapor service uninstall --keep-running` cannot keep it up (its
      own test says so). The button "Disable auto-launch and stop now"
      in Settings then does nothing more than the toggle. Decide what
      "off" means for the daemon that runs now: keep it running until
      the next logout, or say on the toggle that sync stops, and
      remove the second control.
- [ ] M3-23 Show why an action failed. When Sign In fails, the app
      writes the error of `vapor auth login --browser` to its log, and
      the sign-in notice stays with no reason. The CLI gives one: the
      login keychain is locked, the home directory has no login
      keychain, or the consent was refused or never came. Since
      2026-12-05 `vapor auth login` asks the secret store before it
      opens the browser, so a click on Sign In while the keychain is
      locked does nothing that the user can see: no browser opens, and
      the notice stays. A start-at-login toggle that the install
      refuses has the same gap: the toggle goes back with no reason.
      Show the reason that the CLI gives at the place where the user
      started the action.

Exit gate:

- User can understand "what is happening" and "why" from the app without
  shell access.
- Unresolved conflicts are discoverable (badge + notification), listable,
  and resolvable entirely from the app.
- Open decisions and the trash are discoverable, listable, and
  answerable or restorable entirely from the app.

## Profiles UX

- [ ] M4-1 App UI flows to create, rename, select, enable/disable, and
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
- [ ] M5-2 Verify entitlements drift check runs on every release build.
- [ ] M5-3 Verify LaunchAgent/login-item behavior stability across upgrades
      (upgrade from N-1 → N does not leave orphaned plists or duplicate
      login items). Tier VM (`docs/development/vm-verification.md`)
      gives the clean Mac for this: a scenario that installs the
      installer of release N-1 in a fresh guest, then the one of N.
      It needs the older installer as an input of the run.
- [ ] M5-4 Preserve rollback artifacts per `docs/operations/release-
      process.md`.
- [ ] M5-5 What a removal leaves behind. An installer has no
      uninstaller: after the user moves `Vapor.app` to the Trash, the
      link at `/usr/local/bin/vapor` points at nothing, and the two
      LaunchAgents point at binaries that are gone.
      `docs/product/install.md` gives the removal by hand today, as
      six commands. Decide between a `vapor` command that removes the
      install and a menu item in the app. Check also what macOS itself
      keeps after the app is gone: the login item of the app and the
      privacy answers. A fresh guest of Tier VM
      (`docs/development/vm-verification.md`) is the Mac to check it
      on, and the scenario that proves the removal belongs there.
- [ ] M5-6 A restart of the Mac within a few seconds of the first
      start loses the login item. macOS writes a new login item to
      disk a few seconds after the app registers it. After a restart
      inside that window the daemon and the supervisor run, the app
      does not start, and no menu bar item shows until the user opens
      the app, which registers the item again. Decide whether that is
      acceptable, or whether a job that already runs at login should
      start the app. Found by Tier VM: its start-at-login scenario
      waits until macOS saved the item.
- [ ] M5-7 Three notifications at the first start, and how macOS lists
      Vapor's background items. The first start gives "Login Item
      Added" for the app, and one "App Background Activity" each for
      `vapor` and `vapord`, named by their executables. In Login Items
      & Extensions the two jobs are items of an unknown developer, not
      of Vapor. Check what a signed build shows. Then decide whether
      the app should register the two jobs through `SMAppService`, so
      that they belong to Vapor and the user sees one item; the CLI
      must still install the service with no app.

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
- [ ] O-5 The app's first start writes every setting it knows into
      `vapor.json` with its default, the 74 `preIgnoreRules` among
      them (`VaporConfiguration.swift`, `encode(to:)`). A later build
      with a better default does not reach that install, because a
      value in the file wins. Write a key only when the user changes
      it. Found in the Mac guest, 2026-11-22.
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

- [ ] MT-1 Audit the existing Swift test suite (`apps/macos/Tests/`)
      for trivial-test smell: `Default` impls mirroring constants,
      `Debug`/`Display` string equality tests, round-trips of trivial
      structs. Remove or replace with behavior-level assertions. Keep
      the coverage of configuration, lifecycle, localization, paths,
      logger redaction, bundle layout, and ViewModel state transitions
      intact.
- [ ] MT-2 Tier VM scenarios that the first version does not have
      (`docs/development/vm-verification.md`): the crash-loop state of
      the menu with its acknowledge action, the sign-in notice, the
      configuration issue box, the ignore rules editor and the
      language picker of Settings, the actions Sync now and Restart
      sync, and the login item approval hint. The upgrade and the
      removal scenarios belong to M5-3 and M5-5.
- [ ] MT-3 Identifiers for the menu bar menu. macOS builds its items
      from the SwiftUI views and drops the accessibility identifier,
      so Tier VM finds an item by its catalog text and an assistive
      tool has no stable name for it. An AppKit menu, or the window
      style of the menu bar extra, keeps the identifiers. Both change
      how the menu is built, so the owner decides.
- [ ] MT-9 Work with the lock of Tier VM that has no time limit. The
      harness calls `tart list`, `clone`, `stop`, and `delete` with no
      limit, and it calls them with the lock that every checkout on
      the Mac shares. One call that hangs stops every run and every
      `--guest`, and only a line after a minute says that the lock
      is slow. A guest that does not come up keeps the lock for the 3
      minutes that its start waits. A run that has to make the
      prepared guests keeps the lock for that whole time too, and it
      boots a guest for each one, also when two guests of other
      checkouts run, which is over Apple's limit. Give each call a
      limit, as `tart exec` has, and make a prepared guest only when a
      place is free.
- [ ] MT-10 The cause of Tart's "Internal Virtualization error". A
      start that meets it is tried one more time (`start_guest` in
      `tools/vm/src/runner.rs`), and the harness starts and stops one
      guest at a time for it. It was seen for a start in the moment
      that a guest of another checkout stopped, and on 2026-11-29 for
      the two guests of one run that started in the same moment: Tart
      2.42 printed `restoring VM state from a snapshot...` and then
      `VZErrorDomain Code=1 ... Internal Virtualization error`. The
      cause inside Apple's framework is not known. Start two guests of
      one checkout in the same moment many times, and find what the
      framework cannot do at one time. Then the second try can go, or
      the lock can be shorter than a whole start. `./scripts/clean.sh`
      still stops the guests of its checkout with `tart` and with no
      lock, and so does a run that ends in a panic.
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
- [ ] MT-8 A place that any guest can take. A guest asks for one of
      the two places by name: the scenarios of the installed app and a
      default manual guest for the place of the shared guest, the
      scenarios of the install and `--guest --second` for the other
      (`docs/development/vm-verification.md`, "Places and the queue").
      So a run of app scenarios waits behind a default manual guest
      while the other place is free. The two prepared guests are the
      same, and a guest could take the place that is free. That
      changes what `--second` means, so the owner decides.
