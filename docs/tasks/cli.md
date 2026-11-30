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
- [ ] L1-14 A `--json` command that gives the limits in effect, after
      the merge of the top-level groups with the groups of every
      enabled profile. `vapor profiles list --json` gives the fields
      that a profile sets itself, and `vapor status --json` gives the
      three ceilings that hold now. No command gives the merged
      `concurrentTransfers` and the merged `idleBoost` fields, or says
      which profile a merged value comes from. The app needs them for
      its profile settings. Found with the limit flags of
      `vapor profiles set`, 2026-11-29.
- [ ] L1-16 `vapor profiles set` does not say when a limit that it
      wrote changes nothing: a `resourceLimits` value above the
      top-level one, or a boost ceiling below its `resourceLimits`
      ceiling, which the daemon counts as equal to it and logs as a
      warning at each start. The command gives the general rule only.
      It needs the limits in effect (L1-14). Found with the limit
      flags of `vapor profiles set`, 2026-11-29.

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
- [ ] L5-6 `vapor config set userActivity` says that the key has no
      effect when the process of the command has a window-server
      session. Over SSH to a Mac where a user is logged in, the command
      has none and says nothing, while the daemon runs in the login
      session, reads the keyboard and pointer, and ignores the key. The
      daemon log says the truth. The command could ask the daemon, or
      say that the key applies only where the daemon reads no input.
      Found with the `userActivity` key, 2026-11-30.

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
