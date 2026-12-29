# An update keeps what a user has

Status: decided, and built for the state: the migrations of the state
database, and the tests against what `1.0.0-alpha.2` stored. The proof of
the install, in Tier VM, is `docs/tasks/core.md` P-341.

## Goal

Until `1.0.0-alpha.2` the project had no users, and a new version could
drop what an older one stored. The owner uses Vapor with real files since
2026-12-28. The owner, 2026-12-29: "Vapor users (like me) should be able
to update their app and not lose their state", and not lose files or break
their sync and their backups.

A user installs a newer version, also in the middle of a sync. The files,
the settings, and the work that waits are as before, and the sync goes on
from the same place.

## Facts

- `1.0.0-alpha.2` is the first published version that syncs. It stores
  the state database with schema 18.
- An install keeps the settings, the synced files, and the running state of
  sync, and starts the new daemon by itself. Tier VM tests an install of
  this build over an older one and back.
- A state database of another schema version is set aside today, and the
  next sync is a first contact. Nothing is deleted, but a file that changed
  on one side since the last sync gets a conflict copy. In a sandbox a git
  repository that had moved on got 35 of them (2026-12-29).
- A build with no Developer ID asks for one new sign-in to Google Drive
  after an update. The profile waits for it and keeps its state
  (`docs/operations/provider-auth-operations.md`).

## Decisions

| # | Decision |
|---|---|
| D1 | Vapor has real users from `1.0.0-alpha.2` on. "There are no users" is no reason for anything any more (owner, 2026-12-29). |
| D2 | A user can update from an older version and loses no file, no state, and no part of the sync. This replaces D24 of `2026-11-14-full-review.md` (no migrations before GA) and the rule that a format can change with no migration before GA (owner, 2026-12-29). |
| D3 | The rule covers everything that Vapor stores: `vapor.json`, the databases and files under `state/`, the trash, the marker of a sync root, the tags and names that Vapor writes in a cloud, the names of the secrets, and the names of the background jobs (coordinator, 2026-12-29). |
| D4 | The oldest version to update from is `1.0.0-alpha.2`. What a version before it stored, or a build that was never published, needs no migration (coordinator, 2026-12-29). |
| D5 | Each release proves the update from the published versions since then, one time at rest and one time in the middle of a sync, before its tag (coordinator, 2026-12-29). |
| D6 | What ships together may still change together: the messages between the app, the CLI, and the daemon, and the tools of the developers (coordinator, 2026-12-29). |

## Open points

1. How many versions back an update must work, once there are many.
2. The way back to an older version. Today it sets the newer database
   aside, deletes nothing, and compares both sides again.
