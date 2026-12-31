# What each published version stored

One folder for each published version that wrote another format, or that
people update from. A test of an update starts from here:
`core/daemon/tests/published.rs`, `core/lifecycle/tests/published.rs`, the
test of `app.json` in the Mac app, and scenario S329 of Tier E2E.

**These files never change.** A red test says that this build cannot take
over what a published version left. The repair is a migration
(`docs/architecture/state-schema-migrations.md`).

- `vapor-dir/` is the runtime directory, without the logs, the locks, and
  the socket. The daemon was killed in the middle of its work, so the write-ahead
  logs of the databases hold a part of the state.
- `folders.json` is what the two folders of each profile held: the text of
  each file, its modification time, and the tag that Vapor put on it. A
  large file on its way has its size only.

The installer of the version wrote all of it in a guest of Tier VM, for
the user `admin` of the guest, with made-up files. It has four profiles on
the filesystem provider (`home` in both directions, `camera` a confirmed
`push-only`, `inbox` a `pull-only` that waits for its confirmation, `away`
with its folder gone), five open questions, files in the trash of the
device and of the cloud folder, a file that a rule hides, transfers in
hand, a file that cannot be read, and the removal of a profile that is
not over. The tables `failed_intents`, `name_aliases`, and `name_carries`
are empty.

What `1.0.0-alpha.3` wrote in another way than `1.0.0-alpha.2`:

- Each database says where the first sync of its profile is: `scanned` for
  `home`, `ended` for `camera`, and `open` for `inbox`.
- The file with a backslash in its name has the question about the names of
  its folder, and not one of its own.
- The transfers in hand are all uploads. `film-4.bin` is only in the cloud
  folder, and the daemon did not know of it yet.
- Almost all of `home` is in the write-ahead log, and the one of the
  statistics holds rows too.
