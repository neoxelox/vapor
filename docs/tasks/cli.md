# Vapor CLI task list

Plan reference: `docs/plans/cli.md`
Core tasks (runtime + platform): `docs/tasks/core.md`

Status legend:

- `[ ]` pending
- `[~]` in progress
- `[x]` complete

Binary names are fixed:

- **`vapor`**: the CLI.
- **`vapord`**: the daemon.

This file holds open work only. A task that is done leaves the file:
`CHANGELOG.md` and the git history record what landed. Task ids are
stable and are never reused.

## Commands

- [ ] L1-8 A menu of the cloud's folders in `vapor init`, in place of
      the typed folder: the user picks a folder that exists or makes a
      new one. The sign-in already comes before the folder step for
      it. Needs a short design first: an account with thousands of
      folders, shared drives, and two folders with one name, which
      Google Drive allows. The app onboarding gets the same menu
      (`macos.md` O-1), from the same listing.
- [ ] L1-13 Decide what the top-level `provider` and `syncMode` are
      once the first profile moved into the `profiles` list. The
      command that moves it (`disable`, `rename`, `set`, a second
      `add`) copies both values into the entry and leaves them at the
      top level, where they are the default of an entry that sets
      none. No entry that a command writes sets none, so
      `vapor config get syncMode` then prints a value that no profile
      uses, with the note that names the profiles with their own.
      Removing the two keys at the move makes the entry the one place,
      and changes the provider that `vapor profiles add` takes when
      `--provider` is left out. Found by the review of the pull
      request, 2026-11-29; left as it is.
- [ ] L1-14 A `--json` command that gives the limits in effect, after
      the merge of the top-level groups with the groups of every
      enabled profile. `vapor profiles list --json` gives the fields
      that a profile sets itself, and `vapor status --json` gives the
      three ceilings that hold now. No command gives the merged
      `concurrentTransfers` and the merged `idleBoost` fields, or says
      which profile a merged value comes from. The app needs them for
      its profile settings. Found with the limit flags of
      `vapor profiles set`, 2026-11-29.
- [ ] L1-15 `vapor config set` takes a limit that is outside its
      range: `resourceLimits.cpuPercent 0` or `200`,
      `idleBoost.rampUpSeconds 0`, and the same values inside
      `vapor config set profiles '<json>'`. The daemon then clamps the
      value and logs a warning, so the file says one thing and the
      daemon does another. `vapor profiles set` refuses such a value
      with its range, and `config set` can use the same ranges. Found
      with the limit flags of `vapor profiles set`, 2026-11-29.
- [ ] L1-16 `vapor profiles set` does not say when a limit that it
      wrote changes nothing: a `resourceLimits` value above the
      top-level one, or a boost ceiling below its `resourceLimits`
      ceiling, which the daemon counts as equal to it and logs as a
      warning at each start. The command gives the general rule only.
      It needs the limits in effect (L1-14). Found with the limit
      flags of `vapor profiles set`, 2026-11-29.
- [ ] L5-1 `--user-activity=always|never|auto` global flag that sets the
      interpretation for hosts without HID signal (default `auto`:
      always-idle on headless, event-driven on desktop).

## Service lifecycle

- [ ] L2-6 The `vapor service` round-trip (install, start, status,
      crash-loop supervision, acknowledge, stop, uninstall) automated on
      Linux CI against a systemd user unit. The e2e scenario needs a
      `systemctl --user` session on the runner, which `ubuntu-latest`
      does not give a plain job.
- [ ] L2-7 The same round-trip automated on Windows CI (Task Scheduler)
      once `docs/tasks/core.md` C6-2 lands.

## Headless and server use

- [ ] L5-2 Dockerfile + example `docker-compose.yml` demonstrating
      `vapor run` in a container.
- [ ] L5-3 `core/cli/README.md` deployment recipes: a server set up
      with `vapor init` and its flags (the systemd user unit, the
      supervisor, lingering), and Docker (`vapor init --auto-launch
      off`, then `vapor run`).

## Distribution

The CLI has no download of its own: it ships inside the install
package of each platform, which puts it on the `PATH` (`AGENTS.md`
§7.5, `docs/specs/2026-11-21-platform-release-assets.md`). The macOS
installer is in place. The Linux packages are `docs/tasks/core.md`
C7-10, and the Windows installer is C6-11.

## Tests

Policy: `AGENTS.md §9`. Full taxonomy:
`docs/architecture/testing-strategy.md`.

- [ ] LT-1 `insta` snapshots for the `--json` shape locks, one per
      command with a fixed fixture (`core.md` CT-4). Explicit
      field-by-field tests lock the shapes today.
