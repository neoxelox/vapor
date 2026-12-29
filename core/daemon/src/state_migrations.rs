//! The way of a state database from the version that wrote it to the version
//! of this build (`docs/architecture/state-schema-migrations.md`).
//!
//! A change of the schema adds one [`Step`] to [`Schema::SHIPPED`] and raises
//! its version. A step is never changed after a release: somebody has a
//! database that waits for it.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rusqlite::{Connection, TransactionBehavior, params};
use vapor_shared::{constants, runtime_paths};

use crate::state_db::{
    DurableStateDb, StateDbError, configure_connection, create_missing_tables,
    finding_of_the_page_check, system_time_to_millis,
};

/// What carries a database of the version `from` to the next version. It runs
/// in the one transaction of the whole way. The tables and the indexes that a
/// later version adds are made after the last step, so a step changes only
/// what is there. A value that the older version did not store is unknown and
/// is written as unknown: a guess could count as evidence for a deletion.
#[derive(Clone, Copy)]
pub(crate) struct Step {
    pub from: i64,
    pub carry: fn(&Connection) -> rusqlite::Result<()>,
}

pub(crate) struct Schema {
    pub version: i64,
    /// One step for each older version, the oldest first and none left out.
    pub steps: &'static [Step],
}

impl Schema {
    /// `1.0.0-alpha.2`, the first version that people synced with, has the
    /// schema 18.
    pub const SHIPPED: Self = Self {
        version: 18,
        steps: &[],
    };

    /// The steps from `found` to this version. `None` for a newer version, and
    /// for one from before the first step.
    pub fn way_from(&self, found: i64) -> Option<&'static [Step]> {
        let first = self.steps.iter().position(|step| step.from == found)?;
        Some(&self.steps[first..])
    }
}

/// Carries the database at `path` from the version `found` over to `schema`,
/// with all steps and the new version in one transaction: a stop in the
/// middle leaves the old database, and the next start begins again. Gives the
/// path of the copy of the old database, when there is room for one. No room
/// for the copy stops nothing.
pub(crate) fn carry_over(
    path: &Path,
    found: i64,
    steps: &[Step],
    schema: &Schema,
    now: SystemTime,
) -> Result<Option<PathBuf>, StateDbError> {
    let mut connection = Connection::open(path)?;
    configure_connection(&mut connection)?;
    if let Some(finding) = finding_of_the_page_check(&connection)? {
        return Err(StateDbError::Damaged(finding));
    }
    let mut copy = copy_of(&connection, path);
    let mut carried = run(&mut connection, found, steps, schema.version);
    if let Err(error) = &carried
        && copy.is_some()
    {
        // The copy can have taken the room that the way needs, and SQLite has
        // more than one word for that. The copy is an aid only.
        no_copy(path, error);
        copy = None;
        carried = run(&mut connection, found, steps, schema.version);
    }
    carried?;
    let Some(copy) = copy else {
        return Ok(None);
    };
    let kept = path.with_extension(format!(
        "sqlite.schema-v{found}-{}",
        system_time_to_millis(now).unwrap_or(0)
    ));
    match std::fs::rename(copy, &kept) {
        Ok(()) => Ok(Some(kept)),
        Err(error) => {
            no_copy(path, &error);
            Ok(None)
        }
    }
}

/// Carries over each state database under `state_directory` that an older
/// version wrote. A runtime does it for its own profile. This is for a profile
/// that has none: one that is switched off, whose database the trash still
/// asks, and one whose removal is not over.
pub(crate) fn carry_over_every_database(state_directory: &Path, now: SystemTime, schema: &Schema) {
    if schema.steps.is_empty() {
        return;
    }
    let of_profiles =
        std::fs::read_dir(state_directory.join(constants::runtime::PROFILES_DIRECTORY_NAME));
    let folders = (of_profiles.into_iter().flatten().flatten()).map(|entry| entry.path());
    for folder in std::iter::once(state_directory.to_path_buf()).chain(folders) {
        let database = folder.join(constants::runtime::SQLITE_DATABASE_FILE_NAME);
        // Every other one stays as it is. Whoever opens it says why.
        let found = DurableStateDb::older_version_at(&database, schema.version);
        if found.and_then(|found| schema.way_from(found)).is_none() {
            continue;
        }
        if let Err(error) = DurableStateDb::open_carried_over(&database, now, schema) {
            crate::logging::info(
                "Could not carry a state DB over to this version; the next start tries again",
                &[
                    ("database_path", database.display().to_string()),
                    ("reason", error.to_string()),
                ],
            );
        }
    }
}

fn run(
    connection: &mut Connection,
    found: i64,
    steps: &[Step],
    version: i64,
) -> Result<(), StateDbError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for step in steps {
        (step.carry)(&transaction)?;
    }
    create_missing_tables(&transaction)?;
    let changed = transaction.execute(
        "UPDATE schema_meta SET schema_version = ?1 WHERE singleton = 1 AND schema_version = ?2",
        params![version, found],
    )?;
    if changed != 1 {
        return Err(StateDbError::MissingSchemaVersion);
    }
    transaction.commit()?;
    Ok(())
}

/// A whole copy of the database, with what its log holds. SQLite writes it:
/// another reader of the file would take the locks of this process away. It
/// has a name of its own until the way is over, so tries that stop in the
/// middle leave one file and not one each.
fn copy_of(connection: &Connection, path: &Path) -> Option<PathBuf> {
    remove_unfinished_copy(path);
    let copy = unfinished_copy(path);
    // SQLite makes the file: that of macOS refuses one that is there, also an
    // empty one. The folder around it is for the user alone.
    let made = copy
        .to_str()
        .ok_or_else(|| StateDbError::NonUtf8Path(copy.display().to_string()))
        .and_then(|target| Ok(connection.execute("VACUUM INTO ?1", params![target])?))
        .and_then(|_| Ok(runtime_paths::ensure_private_file(&copy)?));
    match made {
        Ok(_) => Some(copy),
        Err(error) => {
            no_copy(path, &error);
            None
        }
    }
}

/// Removes what there is of the copy, and says that there is none.
fn no_copy(path: &Path, reason: &dyn std::fmt::Display) {
    remove_unfinished_copy(path);
    crate::logging::info(
        "There is no copy of the state DB from before the update; the update goes on",
        &[
            ("database_path", path.display().to_string()),
            ("reason", reason.to_string()),
        ],
    );
}

fn unfinished_copy(path: &Path) -> PathBuf {
    path.with_extension("sqlite.unfinished-copy")
}

/// Removes the copy that a stop in the middle left.
pub(crate) fn remove_unfinished_copy(path: &Path) {
    let copy = unfinished_copy(path);
    let mut journal = copy.clone().into_os_string();
    journal.push("-journal");
    for file in [copy, PathBuf::from(journal)] {
        let _ = std::fs::remove_file(file);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rusqlite::types::Value;
    use tempfile::TempDir;

    use super::*;

    /// Two versions that never ship: a column comes, and a table gets another
    /// shape.
    const MADE_UP: Schema = Schema {
        version: 20,
        steps: &[
            Step {
                from: 18,
                carry: a_column_comes,
            },
            Step {
                from: 19,
                carry: a_table_gets_another_shape,
            },
        ],
    };

    fn a_column_comes(connection: &Connection) -> rusqlite::Result<()> {
        connection.execute_batch(
            "ALTER TABLE sync_index ADD COLUMN made_up TEXT;
             UPDATE sync_index SET made_up = 'unknown';",
        )
    }

    fn a_table_gets_another_shape(connection: &Connection) -> rusqlite::Result<()> {
        connection.execute_batch(
            "ALTER TABLE state_entries RENAME TO state_entries_of_19;
             CREATE TABLE state_entries (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL CHECK(value != 'a word that nobody writes'),
                 updated_at_ms INTEGER NOT NULL
             );
             INSERT INTO state_entries SELECT key, value, updated_at_ms FROM state_entries_of_19;
             DROP TABLE state_entries_of_19;",
        )
    }

    const TABLES: [&str; 5] = [
        "sync_index",
        "queue_intents",
        "pending_decisions",
        "failed_intents",
        "state_entries",
    ];

    /// A database of the version 18 with something in each table.
    fn database_of_18(folder: &Path) -> PathBuf {
        let path = folder.join("vapor.sqlite");
        drop(DurableStateDb::open_as(&path, 18).expect("a database"));
        let connection = Connection::open(&path).expect("the database");
        connection
            .execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
                 INSERT INTO sync_index (path_text, fold_key, content_hash, size_bytes,
                     last_op_id, updated_at_ms, remote_id)
                 SELECT '/root/Notes/' || i, '/root/notes/' || i, 'hash' || i, i, 'op' || i, i, 'id' || i
                 FROM n;
                 INSERT INTO queue_intents (path_text, kind, state, enqueued_at_ms, available_at_ms)
                 VALUES ('/root/a', 'upload', 'leased', 1, 1), ('/root/b', 'delete', 'pending', 2, 2);
                 INSERT INTO pending_decisions (kind, scope, path_text, question, options_json,
                     evidence_json, created_at_ms, choice, resolved_at_ms)
                 VALUES ('conflict', 'path', '/root/c', 'Which?', '[]', '{}', 3, NULL, NULL),
                        ('type-mismatch', 'path', '/root/d', 'What?', '[]', '{}', 4, 'skip', 5);
                 INSERT INTO failed_intents (path_text, kind, failure_kind, enqueued_at_ms,
                     failed_at_ms, attempt_count, last_error)
                 VALUES ('/root/e', 'download', 'permanent', 5, 6, 7, 'no');
                 PRAGMA wal_checkpoint(TRUNCATE);
                 INSERT INTO state_entries VALUES ('root_identity.local', 'an id', 8);",
            )
            .expect("rows");
        // The last row stays in the log, as after a daemon that was killed.
        end_with_the_log(connection);
        let log = std::fs::metadata(folder.join("vapor.sqlite-wal")).expect("a log");
        assert!(log.len() > 0, "the log of the database is empty");
        path
    }

    /// Ends the connection and leaves in the log what it wrote there.
    fn end_with_the_log(connection: Connection) {
        connection
            .set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            )
            .expect("no checkpoint at the end");
    }

    /// Every row of the tables that people care for, without the column that
    /// the made-up version adds.
    fn rows(path: &Path) -> Vec<Vec<Value>> {
        let connection = Connection::open(path).expect("the database");
        let mut found = Vec::new();
        for table in TABLES {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM {table} ORDER BY 1"))
                .expect("a table");
            let columns: Vec<usize> = (0..statement.column_count())
                .filter(|&column| statement.column_name(column) != Ok("made_up"))
                .collect();
            let table_rows = statement
                .query_map([], |row| {
                    columns.iter().map(|&column| row.get(column)).collect()
                })
                .expect("rows");
            found.extend(table_rows.map(|row| row.expect("a row")));
        }
        found
    }

    fn version(path: &Path) -> i64 {
        let connection = Connection::open(path).expect("the database");
        connection
            .query_row("SELECT schema_version FROM schema_meta", [], |row| {
                row.get(0)
            })
            .expect("a version")
    }

    /// The names next to the database, without the files of its log.
    fn names_next_to(path: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(path.parent().expect("a folder"))
            .expect("the folder")
            .map(|entry| entry.expect("an entry"))
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
            .collect();
        names.sort();
        names
    }

    fn at(millis: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(millis)
    }

    fn open(path: &Path, millis: u64, schema: &Schema) -> Result<DurableStateDb, StateDbError> {
        DurableStateDb::open_for_the_daemon(path, at(millis), schema)
    }

    #[test]
    fn each_version_since_the_first_published_one_has_a_step() {
        let from: Vec<i64> = Schema::SHIPPED.steps.iter().map(|step| step.from).collect();
        let older: Vec<i64> = (18..Schema::SHIPPED.version).collect();
        assert_eq!(
            from, older,
            "an update from each of them keeps the database"
        );
    }

    #[test]
    fn an_older_database_keeps_every_row_and_a_copy_of_it_stays() {
        let temp = TempDir::new().expect("temp dir");
        let path = database_of_18(temp.path());
        let before = rows(&path);
        assert!(before.len() > 3_000);

        for millis in [1_000, 2_000] {
            let database = open(&path, millis, &MADE_UP).expect("open");
            assert_eq!(database.schema_version().expect("a version"), 20);
        }
        assert_eq!(rows(&path), before);
        let copy = temp.path().join("vapor.sqlite.schema-v18-1000");
        assert_eq!(
            names_next_to(&path),
            ["vapor.sqlite", "vapor.sqlite.schema-v18-1000"],
            "one copy, and nothing set aside"
        );
        assert_eq!((version(&copy), rows(&copy)), (18, before));
    }

    /// Puts what a kill leaves at this moment into the folder `killed`: the
    /// files as they are, with the writes of the open transaction in the log.
    fn is_killed_in_the_middle(connection: &Connection) -> rusqlite::Result<()> {
        // SQLite then writes the pages into the log before the commit.
        connection.execute_batch("PRAGMA cache_size = 1; PRAGMA cache_spill = 1;")?;
        a_column_comes(connection)?;
        connection.execute_batch("DELETE FROM queue_intents;")?;
        let path = PathBuf::from(connection.path().expect("a path"));
        let killed = path.with_file_name("killed");
        std::fs::create_dir_all(&killed).expect("a folder");
        // SQLite makes the index of the log again. Windows locks that file.
        for suffix in ["", "-wal"] {
            let name = format!("vapor.sqlite{suffix}");
            std::fs::copy(path.with_file_name(&name), killed.join(&name)).expect("a copy");
        }
        Ok(())
    }

    #[test]
    fn a_kill_in_the_middle_leaves_the_old_database_and_the_next_start_begins_again() {
        const KILLED: Schema = Schema {
            version: 19,
            steps: &[Step {
                from: 18,
                carry: is_killed_in_the_middle,
            }],
        };
        for next in [&Schema::SHIPPED, &MADE_UP] {
            let temp = TempDir::new().expect("temp dir");
            let path = database_of_18(temp.path());
            let before = rows(&path);
            open(&path, 1_000, &KILLED).expect("open");

            let killed = temp.path().join("killed").join("vapor.sqlite");
            let log = std::fs::metadata(killed.with_file_name("vapor.sqlite-wal")).expect("a log");
            assert!(log.len() > 50_000, "the log holds {} bytes", log.len());
            std::fs::write(unfinished_copy(&killed), "a part").expect("a part of the copy");
            let database = open(&killed, 2_000, next).expect("the next start");
            assert_eq!(database.schema_version().expect("a version"), next.version);
            drop(database);
            assert_eq!(rows(&killed), before);
            assert!(!unfinished_copy(&killed).exists());
        }
    }

    #[test]
    fn a_step_that_fails_sets_nothing_aside_and_changes_nothing() {
        fn fails(connection: &Connection) -> rusqlite::Result<()> {
            connection.execute_batch("DELETE FROM sync_index; SELECT * FROM no_such_table;")
        }
        const FAILS: Schema = Schema {
            version: 19,
            steps: &[Step {
                from: 18,
                carry: fails,
            }],
        };
        let temp = TempDir::new().expect("temp dir");
        let path = database_of_18(temp.path());
        let before = rows(&path);
        open(&path, 1_000, &FAILS).expect_err("the step fails");
        assert_eq!((version(&path), rows(&path)), (18, before.clone()));
        assert_eq!(names_next_to(&path), ["vapor.sqlite"]);
        open(&path, 2_000, &MADE_UP).expect("a build whose steps work");
        assert_eq!(rows(&path), before);
    }

    #[test]
    fn no_room_for_the_copy_stops_nothing() {
        // The copy cannot be made, and the copy takes the room of the way.
        fn needs_the_room_of_the_copy(connection: &Connection) -> rusqlite::Result<()> {
            let path = PathBuf::from(connection.path().expect("a path"));
            if unfinished_copy(&path).exists() {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
                    None,
                ));
            }
            a_column_comes(connection)
        }
        const NEEDS_ROOM: Schema = Schema {
            version: 19,
            steps: &[Step {
                from: 18,
                carry: needs_the_room_of_the_copy,
            }],
        };
        for (cannot_be_made, schema) in [(true, &MADE_UP), (false, &NEEDS_ROOM)] {
            let temp = TempDir::new().expect("temp dir");
            let path = database_of_18(temp.path());
            let before = rows(&path);
            if cannot_be_made {
                std::fs::create_dir(unfinished_copy(&path)).expect("something in the way");
            }
            open(&path, 1_000, schema).expect("the way goes on");
            assert_eq!((version(&path), rows(&path)), (schema.version, before));
            assert_eq!(names_next_to(&path), ["vapor.sqlite"]);
        }
    }

    #[test]
    fn a_damaged_database_a_newer_one_and_one_from_before_the_first_version_go_aside() {
        for (what, name) in [
            (None, "vapor.sqlite.corrupt-1000"),
            (Some(21), "vapor.sqlite.schema-v21-1000"),
            (Some(17), "vapor.sqlite.schema-v17-1000"),
        ] {
            let temp = TempDir::new().expect("temp dir");
            let path = database_of_18(temp.path());
            let connection = Connection::open(&path).expect("the database");
            if let Some(version) = what {
                connection
                    .execute("UPDATE schema_meta SET schema_version = ?1", [version])
                    .expect("another version");
            }
            connection
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .expect("the log goes into the database");
            drop(connection);
            if what.is_none() {
                // A page in the middle. The header stays, so the open works.
                let mut bytes = std::fs::read(&path).expect("the file");
                let middle = bytes.len() / 4096 / 2 * 4096;
                bytes[middle..middle + 4096].fill(0xA5);
                std::fs::write(&path, bytes).expect("damage");
            }
            let database = open(&path, 1_000, &MADE_UP).expect("a new database");
            assert_eq!(database.schema_version().expect("a version"), 20);
            drop(database);
            assert_eq!(names_next_to(&path), ["vapor.sqlite", name]);
            assert_eq!(rows(&path), Vec::<Vec<Value>>::new());
        }
    }

    #[test]
    fn a_profile_that_no_runtime_opens_gets_its_database_carried_over_too() {
        let temp = TempDir::new().expect("temp dir");
        let profiles = temp.path().join("profiles");
        let of = |id: &str| {
            let folder = profiles.join(id);
            std::fs::create_dir_all(&folder).expect("a folder");
            database_of_18(&folder)
        };
        let (off, newer, damaged) = (of("off"), of("newer"), of("damaged"));
        let first = database_of_18(temp.path());
        std::fs::create_dir(profiles.join("without-a-database")).expect("a folder");
        let connection = Connection::open(&newer).expect("the database");
        connection
            .execute("UPDATE schema_meta SET schema_version = 21", [])
            .expect("a newer version");
        end_with_the_log(connection);
        std::fs::write(
            &damaged,
            "this is no database, and it is long enough to tell",
        )
        .expect("damage");
        let before = rows(&off);
        let bytes = || {
            [&newer, &damaged].map(|path| {
                let log = path.with_file_name("vapor.sqlite-wal");
                [path, &log].map(|file| std::fs::read(file).unwrap_or_default())
            })
        };
        let others = bytes();
        assert!(!others[0][1].is_empty(), "its version is in its log");

        carry_over_every_database(temp.path(), at(1_000), &Schema::SHIPPED);
        assert_eq!(
            (version(&first), version(&off)),
            (18, 18),
            "no step, no look"
        );
        carry_over_every_database(temp.path(), at(1_000), &MADE_UP);
        for path in [&first, &off] {
            assert_eq!((version(path), rows(path)), (20, before.clone()));
        }
        assert!(
            bytes() == others,
            "a newer and a damaged one stay as they are"
        );
        assert_eq!(version(&newer), 21);
        for path in [&newer, &damaged] {
            assert_eq!(names_next_to(path), ["vapor.sqlite"]);
        }
        assert!(!profiles.join("without-a-database/vapor.sqlite").exists());
    }

    #[test]
    fn a_command_leaves_an_older_database_as_it_is() {
        let temp = TempDir::new().expect("temp dir");
        let path = database_of_18(temp.path());
        let before = rows(&path);
        let error = DurableStateDb::open_as(&path, 20).expect_err("only the daemon carries it");
        assert!(
            error.to_string().contains("the daemon carries it over"),
            "{error}"
        );
        assert_eq!((version(&path), rows(&path)), (18, before));
        assert_eq!(names_next_to(&path), ["vapor.sqlite"]);
    }
}
