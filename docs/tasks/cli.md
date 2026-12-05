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

## Service lifecycle

- [ ] L2-6 The `vapor service` round-trip (install, start, status,
      crash-loop supervision, acknowledge, stop, uninstall) automated on
      Linux CI against a systemd user unit. The e2e scenario needs a
      `systemctl --user` session on the runner, which `ubuntu-latest`
      does not give a plain job.
- [ ] L2-7 The same round-trip automated on Windows CI (Task Scheduler)
      once `docs/tasks/core.md` C6-2 lands.
- [ ] L1-17 The supervisor of an install sees a daemon that crashes
      again soon after a restart only at its next tick, up to 30 s
      later. In `check_loop` (`core/cli/src/commands/service.rs`):
      (1) a tick that restarts the daemon gives `RestartedAfterCrash`,
      not `Running`; (2) for that outcome the loop waits the whole
      interval, 30 s, and does not look at the socket; (3) a daemon
      that ends in those 30 s is seen only at the next tick; (4) the
      perf gate kills the daemon 3 s after its first answer, so it
      measures 30 s less 3 s. A daemon that crashes again soon after a
      restart stays down for up to 30 s, not about 2 s. No data is
      lost. The fix: after `RestartedAfterCrash`, wait `watch * 4`, as
      the loop already does for a daemon that gives no answer, with one
      unit test that fails without it. The crash-loop guard still
      decides each restart and its delay. The perf gate measures it as
      `supervisor-restart` (27 s in each round of 2026-12-05); after
      the fix that figure leaves the budgets file and is measured
      again. Found by the perf gate, 2026-12-05.

## Distribution

The CLI has no download of its own: it ships inside the install
package of each platform, which puts it on the `PATH` (`AGENTS.md`
§7.5, `docs/specs/2026-11-21-platform-release-assets.md`). The macOS
installer is in place. The Linux packages are `docs/tasks/core.md`
C7-10, and the Windows installer is C6-11.

## Tests

Policy: `AGENTS.md §9`. Full taxonomy:
`docs/architecture/testing-strategy.md`.

## Backlog

Ideas that may be done: an entry here never holds work back, and it
is not counted as open work (`README.md`).

- [ ] L5-2 Dockerfile + example `docker-compose.yml` demonstrating
      `vapor run` in a container.
- [ ] L5-3 `core/cli/README.md` deployment recipes: a server set up
      with `vapor init` and its flags (the systemd user unit, the
      supervisor, lingering), and Docker (`vapor init --auto-launch
      off`, then `vapor run`).
- [ ] LT-1 `insta` snapshots for the `--json` shape locks, one per
      command with a fixed fixture (`core.md` CT-4). Explicit
      field-by-field tests lock the shapes today.
