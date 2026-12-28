# Compatibility and Upgrade Policy

## Scope

Compatibility rules for app, daemon, shared contracts, and persisted schema across releases.

## Version surfaces

- App version (`apps/macos`)
- Daemon version (`core/daemon`)
- IPC schema version (`core/shared` constants, `core/ipc` types)
- State schema version (durable DB)

## Baseline policy

- Prefer backward-compatible additive contract evolution.
- Reject unsupported version pairs with explicit diagnostics.
- Avoid silent behavior divergence between app and daemon.

## Compatibility matrix (initial)

| App | Daemon | IPC schema | State schema |
| --- | --- | --- | --- |
| N | N | N | N |
| N | N-1 | N-1 compatible | migrated by the daemon of N at its first start |
| N-1 | N | N-1 compatible | migrated already |

`N` denotes latest stable release line. The `|N - M| <= 1` rule for the app-vs-daemon skew is enforced at the IPC handshake layer; concrete handshake mechanics (fail-closed `IncompatibleVersion`, default-on-unknown-field, payload bounds) live in `docs/architecture/ipc-contracts.md`. The state database of each published version since `1.0.0-alpha.2` is carried over (`docs/architecture/state-schema-migrations.md`). Until now each one has the same schema, 18, so there is no migration in the code yet. The first change of the schema brings it.

## Upgrade flow expectations

1. Install/update app and daemon artifacts.
2. Validate launch configuration and compatibility handshake.
3. Open the state database, and migrate one of an older version. Only a
   damaged one, or one that a newer version wrote, is set aside.
4. Resume queues with recovery checks.

## Rollback expectations

- A rollback is the install of an older installer, which holds the app,
  the CLI, and the daemon of one version. Each published release keeps
  its installer (`docs/operations/release-process.md`, "Rollback and
  corrective release policy").
- An older version cannot read the database of a newer one. It sets that
  database aside, deletes nothing, and compares both sides again. Each
  migration says whether a way back exists.
- If rollback cannot be automatic, document operator mitigation.
