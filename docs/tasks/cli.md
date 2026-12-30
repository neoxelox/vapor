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

## Service lifecycle

- [ ] L2-6 The `vapor service` round-trip (install, start, status,
      crash-loop supervision, acknowledge, stop, uninstall) automated on
      Linux CI against a systemd user unit. The Ubuntu job starts the
      systemd of its user and runs the contract of the service there
      (`scripts/service-contract.sh`), so the installer itself is
      covered. Left: the e2e scenario with the real `vapor` and `vapord`.
      `service-round-trip` does it on the macOS runner with `--full`, and
      its steps ask launchd for the process and the job files, so they
      need the same for systemd. The job starts systemd after its e2e
      step today, and has to do that before.
- [ ] L2-7 The same round-trip automated on Windows CI (Task Scheduler)
      once `docs/tasks/core.md` C6-2 lands.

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
- [ ] P-393 (fault) `vapor init --token -` keeps a sign-in in the keychain
      that the daemon of this build cannot read, and drops the new token
      without a word. The setup asks only whether the store holds a sign-in,
      and says that the step is done. The daemon then holds the profile and
      asks for a sign-in. It takes a build with no signature, another build
      that wrote the entry before it, and a `~/.vapor` that somebody removed
      by hand. One `vapor auth login`, or Sign In in the app, repairs it. A
      token that a person gives on purpose should win: the setup stores it
      also when the store holds a sign-in. Done when a test starts the setup
      with a token next to an entry of another build, and the daemon reads the
      new one. 2026-12-30.
