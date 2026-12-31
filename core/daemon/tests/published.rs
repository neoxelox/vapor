//! What each published version left on a disk, under `published/`: this
//! build opens it as an update does, reads every row as the version that
//! wrote it meant it, and loses nothing.
//!
//! A red test here says that a format changed with no way from a published
//! version. The way is a migration (`docs/architecture/state-schema-migrations.md`),
//! and never a change of the files under `published/`. A step that gives a
//! value another form, or takes a column away, changes what the rows are
//! compared with here: the test then names the old form and the new one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;
use rusqlite::types::Value as Cell;
use serde_json::Value;
use tempfile::TempDir;
use vapor_daemon::event_intents::PendingIntentKind;
use vapor_daemon::profile_removal::{RemovalOrder, read_order, write_order};
use vapor_daemon::profiles::resolve_profile_set;
use vapor_daemon::state_db::DurableStateDb;
use vapor_daemon::statistics::{Statistics, read_history};
use vapor_daemon::trash::LocalTrash;
use vapor_providers::root_marker::read_marker;
use vapor_shared::constants;

/// A copy of what a version left, in a folder of its own.
struct Published {
    version: String,
    folder: TempDir,
}

impl Published {
    fn all() -> Vec<Self> {
        let recorded = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/published");
        let mut all: Vec<Self> = entries(&recorded)
            .into_iter()
            .filter(|path| path.is_dir())
            .map(|path| {
                let folder = TempDir::new().expect("temp dir");
                copy(&path, folder.path());
                Self {
                    version: name_of(&path),
                    folder,
                }
            })
            .collect();
        all.sort_by(|a, b| a.version.cmp(&b.version));
        assert!(
            all.iter().any(|one| one.version == "1.0.0-alpha.2"),
            "the first version that people synced with is not here"
        );
        all
    }

    /// The runtime directory.
    fn runtime(&self) -> PathBuf {
        self.folder.path().join("vapor-dir")
    }

    fn state(&self) -> PathBuf {
        self.runtime()
            .join(constants::runtime::STATE_DIRECTORY_NAME)
    }

    fn json(&self, path: &Path) -> Value {
        let text = std::fs::read(path).expect("a recorded file");
        serde_json::from_slice(&text).expect("JSON")
    }

    /// The state database of each profile, by the id of the profile.
    fn databases(&self) -> BTreeMap<String, PathBuf> {
        let found: BTreeMap<String, PathBuf> = entries(
            &self
                .state()
                .join(constants::runtime::PROFILES_DIRECTORY_NAME),
        )
        .into_iter()
        .map(|folder| {
            let database = folder.join(constants::runtime::SQLITE_DATABASE_FILE_NAME);
            (name_of(&folder), database)
        })
        .filter(|(_, database)| database.is_file())
        .collect();
        assert!(!found.is_empty(), "{}: no state database", self.version);
        found
    }
}

fn entries(folder: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder)
        .unwrap_or_else(|error| panic!("{}: {error}", folder.display()))
        .map(|entry| entry.expect("an entry").path())
        .collect();
    found.sort();
    found
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned()
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a folder");
    for entry in entries(from) {
        let target = to.join(name_of(&entry));
        if entry.is_dir() {
            copy(&entry, &target);
        } else {
            std::fs::copy(&entry, target).expect("a copy");
        }
    }
}

type Rows = BTreeMap<String, Vec<BTreeMap<String, Cell>>>;

/// Every row of every table, by the names of its columns.
fn rows(database: &Path) -> Rows {
    let connection = Connection::open(database).expect("the database");
    let tables: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .expect("the tables")
        .query_map([], |row| row.get(0))
        .expect("names")
        .collect::<Result<_, _>>()
        .expect("names");
    tables
        .into_iter()
        .map(|table| {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM {table} ORDER BY 1"))
                .expect("a table");
            let columns: Vec<String> = statement.column_names().map(str::to_string).collect();
            let found = statement
                .query_map([], |row| {
                    (columns.iter().enumerate())
                        .map(|(at, column)| Ok((column.clone(), row.get(at)?)))
                        .collect()
                })
                .expect("rows")
                .collect::<Result<_, _>>()
                .expect("rows");
            (table, found)
        })
        .collect()
}

fn text(row: &BTreeMap<String, Cell>, column: &str) -> String {
    match &row[column] {
        Cell::Text(text) => text.clone(),
        other => panic!("{column} holds {other:?}"),
    }
}

/// What makes each table and each index, so that two databases compare
/// however they came to it: a column that `ALTER TABLE` added is the last one
/// of its table, and SQLite keeps the comments and the blanks of the text.
fn structure(database: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let connection = Connection::open(database).expect("the database");
    let mut statement = connection
        .prepare("SELECT name, sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'")
        .expect("the schema");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("the schema")
        .map(|row: rusqlite::Result<(String, String)>| {
            let (name, sql) = row.expect("a row");
            let words: Vec<&str> = (sql.lines())
                .map(|line| line.split("--").next().unwrap_or_default())
                .flat_map(str::split_whitespace)
                .collect();
            let mut parts = BTreeSet::new();
            let (mut part, mut depth) = (String::new(), 0);
            for letter in words.join(" ").chars() {
                depth += i32::from(letter == '(') - i32::from(letter == ')');
                if (letter == ',' && depth == 1) || (letter == ')' && depth == 0) {
                    parts.insert(
                        part.trim()
                            .replace("( ", "(")
                            .replace(" )", ")")
                            .replace(" (", "("),
                    );
                    part.clear();
                } else if letter == '(' && depth == 1 {
                    // What stands before the list is the kind and the name.
                    parts.insert(std::mem::take(&mut part).trim().replace('"', ""));
                } else {
                    part.push(letter);
                }
            }
            parts.insert(part.trim().to_string());
            (name, parts)
        })
        .collect()
}

/// What the version stored about the first sync of the profile. `1.0.0-alpha.2`
/// stored nothing. The key is the one that the version wrote, whatever this build
/// calls it.
fn stored_first_sync(database: &Path) -> Option<String> {
    let entries = rows(database).remove("state_entries").expect("the entries");
    let entry = entries.iter().find(|row| text(row, "key") == "first_sync");
    entry.map(|row| text(row, "value"))
}

/// Every key of `before` is in `after` with its value. A build may add keys.
fn keeps_every_key(before: &Value, after: &Value) -> bool {
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return false;
    };
    (before.iter()).all(|(key, value)| after.get(key) == Some(value))
}

fn an_hour_later() -> SystemTime {
    SystemTime::now() + Duration::from_secs(3_600)
}

#[test]
fn each_state_database_opens_with_every_row_and_with_the_tables_of_this_build() {
    let fresh = TempDir::new().expect("temp dir");
    let fresh = fresh.path().join("vapor.sqlite");
    drop(DurableStateDb::open(&fresh).expect("a new database"));
    for published in Published::all() {
        for (profile, database) in published.databases() {
            let case = format!("{} {profile}", published.version);
            let before = rows(&database);
            let opened = DurableStateDb::open_with_corruption_recovery(&database, an_hour_later())
                .unwrap_or_else(|error| panic!("{case}: {error}"));

            // Each word reads: a kind, a state, an answer, a time.
            let limit = before["queue_intents"].len() + 1;
            let queue = opened.list_queue_intents(limit).expect("the queue");
            assert_eq!(queue.len(), before["queue_intents"].len(), "{case}");
            let questions = opened.decisions(true).expect("the questions");
            assert_eq!(questions.len(), before["pending_decisions"].len(), "{case}");
            for row in &before["pending_decisions"] {
                let question = (questions.iter())
                    .find(|question| row["id"] == Cell::Integer(question.id))
                    .unwrap_or_else(|| panic!("{case}: no question {:?}", row["id"]));
                let options: Value =
                    serde_json::from_str(&text(row, "options_json")).expect("the answers");
                assert_eq!(
                    serde_json::to_value(&question.options).expect("the answers"),
                    options,
                    "{case}"
                );
                let is_open = row["resolved_at_ms"] == Cell::Null;
                assert_eq!(question.resolved_at.is_none(), is_open, "{case}");
                assert_eq!(question.kind, text(row, "kind"), "{case}");
                assert_eq!(question.question, text(row, "question"), "{case}");
            }
            // Windows spells the paths of a Mac in another way.
            let index = before["sync_index"].iter().filter(|_| !cfg!(windows));
            for row in index {
                let path = PathBuf::from(text(row, "path_text"));
                let entry = opened.sync_index(&path).expect("the index");
                let entry = entry.unwrap_or_else(|| panic!("{case}: no row for {path:?}"));
                assert_eq!(entry.content_hash, text(row, "content_hash"), "{case}");
                assert_eq!(entry.last_op_id, text(row, "last_op_id"), "{case}");
                // A time in the row is one that a transfer or a comparison gave it.
                let stored = match row["local_changed_at_ns"] {
                    Cell::Integer(since) => Some(u128::try_from(since).expect("a time")),
                    _ => None,
                };
                let since = |at: SystemTime| at.duration_since(SystemTime::UNIX_EPOCH);
                let read = (entry.local_changed_at).map(|at| since(at).expect("a time").as_nanos());
                assert_eq!(read, stored, "{case}: {path:?}");
                assert_eq!(entry.was_compared, stored.is_some(), "{case}: {path:?}");
            }
            drop(opened);

            // Nothing went, nothing changed its value, and nothing is aside.
            let after = rows(&database);
            for (table, before) in &before {
                let of_then: Vec<BTreeMap<String, Cell>> = (after[table].iter())
                    .map(|row| {
                        let mut row = row.clone();
                        row.retain(|column, _| {
                            before.first().is_none_or(|old| old.contains_key(column))
                        });
                        row
                    })
                    .collect();
                if table != "schema_meta" {
                    assert_eq!(&of_then, before, "{case}: {table}");
                }
            }
            assert_eq!(
                structure(&database),
                structure(&fresh),
                "{case}: the tables are not those of a new database. A change of a table that a \
                 published version made needs a step in `state_migrations.rs`"
            );
            // An update leaves one copy of the old database, and only when the
            // schema is another one.
            let schema = |rows: &Rows| rows["schema_meta"][0]["schema_version"].clone();
            let mut next_to_it: Vec<String> = entries(database.parent().expect("a folder"))
                .iter()
                .map(|path| name_of(path))
                .filter(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
                .collect();
            next_to_it.retain(|name| name != constants::runtime::SQLITE_DATABASE_FILE_NAME);
            assert_eq!(
                next_to_it.len(),
                usize::from(schema(&before) != schema(&after)),
                "{case}: {next_to_it:?}"
            );
            assert!(
                next_to_it.iter().all(|name| name.contains(".schema-v")),
                "{case}: {next_to_it:?}"
            );
        }
    }
}

/// A scan of an older version could add a second row for a file that cannot be read, while
/// a try of the first one ran. Both waited then, each with tries of its own, and the file
/// counted two times. The first start of this build makes one row of them, with the longer
/// story, and touches no other row.
#[test]
fn a_start_joins_the_two_rows_of_a_file_that_cannot_be_read() {
    for published in Published::all() {
        let database = &published.databases()["home"];
        let connection = Connection::open(database).expect("the database");
        let tried: u32 = connection
            .query_row(
                "SELECT attempt_count FROM queue_intents WHERE path_text LIKE '%/closed.txt'",
                [],
                |row| row.get(0),
            )
            .expect("the closed file waits");
        let added = connection
            .execute(
                "INSERT INTO queue_intents (path_text, kind, state, priority_rank,
                     enqueued_at_ms, available_at_ms, attempt_count, last_error)
                 SELECT path_text, 'upload', state, 6, enqueued_at_ms + 1000,
                     available_at_ms + 1000, attempt_count + 3, last_error
                 FROM queue_intents WHERE path_text LIKE '%/closed.txt'",
                [],
            )
            .expect("the row of the scan");
        assert_eq!(added, 1, "{}: the closed file waits", published.version);
        drop(connection);

        let mut db = DurableStateDb::open(database).expect("the update");
        let queue = |db: &DurableStateDb| {
            let rows = db.list_queue_intents(1_000).expect("the queue");
            let tries = |row: &vapor_daemon::state_db::DurableIntentRecord| row.attempt_count;
            rows.iter()
                .map(|row| (row.path.clone(), tries(row)))
                .collect::<Vec<_>>()
        };
        let before = queue(&db);
        db.recover_leased(an_hour_later()).expect("a start");
        let after = queue(&db);
        let is_closed = |(path, _): &&(PathBuf, u32)| path.ends_with("closed.txt");
        let tries: Vec<u32> = after.iter().filter(is_closed).map(|row| row.1).collect();
        assert_eq!(tries, [tried + 3], "{}", published.version);
        assert_eq!(after.len() + 1, before.len(), "{}", published.version);
        let paths = |rows: &[(PathBuf, u32)]| {
            let paths = rows.iter().map(|(path, _)| path.clone());
            paths.collect::<BTreeSet<_>>()
        };
        assert_eq!(paths(&after), paths(&before), "{}", published.version);
    }
}

/// The first sync is where the version before stored it. With nothing stored, a
/// profile that synced is not in its first sync when few files are left. One with
/// no synced file is, and so is one with many files that never synced.
#[test]
fn a_profile_that_synced_goes_on_with_its_first_sync_only_with_many_files_left() {
    for published in Published::all() {
        for (profile, has_synced, of_alpha_3) in [
            ("home", true, "scanned"),
            ("camera", true, "ended"),
            ("inbox", false, "open"),
        ] {
            let database = &published.databases()[profile];
            let case = format!("{} {profile}", published.version);
            let recorded = !rows(database)["sync_index"].is_empty();
            assert_eq!(recorded, has_synced, "{case}: the recorded index");
            let stored = stored_first_sync(database);
            if published.version == "1.0.0-alpha.3" {
                assert_eq!(stored.as_deref(), Some(of_alpha_3), "{case}");
            }
            let goes_on = match stored.as_deref() {
                None => !has_synced,
                Some("open" | "scanned") => true,
                Some("ended") => false,
                Some(other) => panic!("{case}: the first sync is `{other}`"),
            };
            let mut opened =
                DurableStateDb::open_with_corruption_recovery(database, an_hour_later())
                    .expect("the database");
            for _ in 0..2 {
                let answer = opened.first_sync_goes_on(an_hour_later()).expect("a read");
                assert_eq!(answer, goes_on, "{case}");
            }
            opened
                .a_whole_scan_ended(an_hour_later())
                .expect("the scan of the start");
            let answer = opened.first_sync_goes_on(an_hour_later()).expect("a read");
            assert_eq!(answer, goes_on, "{case}: after the scan of the start");
            assert!(opened.first_sync_takes_full_speed().expect("a read"));
        }
    }

    // As many files as this version synced, and 200 more, were never sent.
    for published in Published::all() {
        let database = &published.databases()["home"];
        if stored_first_sync(database).is_some() {
            continue;
        }
        let mut opened = DurableStateDb::open_with_corruption_recovery(database, an_hour_later())
            .expect("the database");
        let left = opened.sync_index_count().expect("the index") + 200;
        for number in 0..left {
            let path = PathBuf::from(format!("/never-sent/{number}.txt"));
            opened
                .enqueue_intent(&path, PendingIntentKind::Upload, an_hour_later())
                .expect("a file that waits");
        }
        assert!(!opened.first_sync_goes_on(an_hour_later()).expect("a read"));
        assert!(
            opened
                .look_at_an_older_first_sync(an_hour_later())
                .expect("a look")
        );
        assert!(opened.first_sync_goes_on(an_hour_later()).expect("a read"));
    }
}

/// The recorded files are worth something only with something in each table.
#[test]
fn the_recorded_databases_hold_every_kind_of_state() {
    for published in Published::all() {
        let mut found: BTreeMap<String, usize> = BTreeMap::new();
        let mut leased = 0;
        for database in published.databases().values() {
            for (table, rows) in rows(database) {
                if table == "queue_intents" {
                    leased += (rows.iter())
                        .filter(|row| text(row, "state") == "leased")
                        .count();
                }
                *found.entry(table).or_default() += rows.len();
            }
        }
        for table in [
            "sync_index",
            "sync_folders",
            "queue_intents",
            "pending_decisions",
            "state_entries",
        ] {
            assert!(found[table] > 0, "{}: {table} is empty", published.version);
        }
        assert!(leased > 0, "{}: no work was in hand", published.version);
    }
}

#[test]
fn the_marker_of_a_sync_root_is_the_one_that_the_profile_adopted() {
    for published in Published::all() {
        let databases = published.databases();
        let folders = published.json(&published.folder.path().join("folders.json"));
        for (side, key) in [
            ("local", constants::state::LOCAL_ROOT_IDENTITY_KEY),
            ("cloud", constants::state::CLOUD_ROOT_IDENTITY_KEY),
        ] {
            let database =
                DurableStateDb::open_with_corruption_recovery(&databases["home"], an_hour_later())
                    .expect("the database");
            let adopted = (database.state(key).expect("an entry")).expect("an identity");
            // As it was in the folder: its name too.
            let name = ".vapor-root";
            let written = folders["home"][side]["files"][name]["text"]
                .as_str()
                .expect("the marker");
            let root = TempDir::new().expect("temp dir");
            std::fs::write(root.path().join(name), written).expect("a marker");
            let marker = (read_marker(root.path()).expect("a read")).expect("a marker");
            assert_eq!(
                marker.root_id, adopted.value,
                "{} {side}",
                published.version
            );
        }
    }
}

#[test]
fn the_settings_read_with_no_problem_and_no_key_that_this_build_does_not_know() {
    for published in Published::all() {
        let path = published
            .runtime()
            .join(constants::runtime::CONFIGURATION_FILE_NAME);
        let written = published.json(&path);
        let load = vapor_shared::config::load_from(&path);
        assert_eq!(load.load_issue, None, "{}", published.version);
        for (key, value) in written.as_object().expect("an object") {
            assert!(
                constants::config::ALL_KEYS.contains(&key.as_str()),
                "{}: {key} is no setting of this build",
                published.version
            );
            let unknown = vapor_shared::config::unknown_nested_keys(key, value);
            assert_eq!(unknown, Vec::<String>::new(), "{}", published.version);
        }

        assert_eq!(load.config.timeline_limit, 77);
        assert_eq!(load.config.trash.retention_days, 21);
        assert_eq!(load.config.resource_limits.cpu_percent, 40);
        assert_eq!(load.device_id.as_deref(), written["deviceId"].as_str());
        // The recorded folders are no absolute paths on Windows.
        if cfg!(windows) {
            continue;
        }
        let profiles = resolve_profile_set(&load);
        assert_eq!(profiles.problems, Vec::<String>::new());
        let read: Vec<[String; 4]> = (profiles.profiles.iter())
            .map(|profile| {
                assert_eq!(profile.invalid, None, "{}", published.version);
                [
                    profile.id.clone(),
                    (profile.scope.local_root.as_ref())
                        .map(|root| root.display().to_string())
                        .unwrap_or_default(),
                    profile.scope.cloud_root.as_str().to_string(),
                    profile.scope.sync_mode.as_config_value().to_string(),
                ]
            })
            .collect();
        let wanted: Vec<[String; 4]> = (written["profiles"].as_array().expect("profiles").iter())
            .map(|profile| {
                ["id", "localRoot", "cloudRoot", "syncMode"]
                    .map(|key| profile[key].as_str().unwrap_or_default().to_string())
            })
            .collect();
        assert_eq!(read, wanted, "{}", published.version);
    }
}

#[test]
fn the_statistics_keep_their_counts_and_go_on() {
    for published in Published::all() {
        let state = published.state();
        let file = state.join(constants::runtime::STATISTICS_DATABASE_FILE_NAME);
        let written = &rows(&file)["history"];
        assert!(!written.is_empty(), "{}", published.version);
        let read = read_history(&state).expect("the counts").rows;
        for row in written {
            let (profile, counts) = (text(row, "profile"), text(row, "counts"));
            let counts: Value = serde_json::from_str(&counts).expect("counts");
            let same = read.iter().any(|read| {
                read.profile == profile
                    && row["began"] == Cell::Integer(read.began_ms as i64)
                    && row["span"] == Cell::Integer(read.span_seconds as i64)
                    && serde_json::to_value(&read.counts).expect("counts") == counts
            });
            assert!(same, "{}: {profile} {counts}", published.version);
        }

        // The next daemon writes into the same file.
        let seen = read.iter().map(|row| row.began_ms).max().expect("a row");
        let next = SystemTime::UNIX_EPOCH + Duration::from_millis(seen + 3_600_000);
        let statistics = Statistics::new(&state, false);
        statistics.begin(next);
        statistics.end(next);
        let later = read_history(&state).expect("the counts").rows;
        for row in &read {
            assert!(later.contains(row), "{}: {row:?} went", published.version);
        }
        let names: Vec<String> = entries(&state).iter().map(|path| name_of(path)).collect();
        assert!(
            !names.iter().any(|name| name.ends_with(".old")),
            "{}: {names:?}",
            published.version
        );
    }
}

#[test]
fn the_trash_lists_what_it_held() {
    for published in Published::all() {
        let trash = published
            .runtime()
            .join(constants::runtime::TRASH_DIRECTORY_NAME);
        assert!(!entries(&trash).is_empty(), "{}", published.version);
        for folder in entries(&trash) {
            let profile = name_of(&folder);
            let mut written: Vec<Value> = entries(&folder)
                .into_iter()
                .map(|entry| entry.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME))
                .map(|meta| published.json(&meta))
                .collect();
            assert!(!written.is_empty(), "{}", published.version);
            let mut read: Vec<Value> = LocalTrash::open(&profile, folder)
                .list()
                .iter()
                .map(|entry| serde_json::to_value(entry).expect("an entry"))
                .collect();
            for list in [&mut written, &mut read] {
                list.sort_by_key(|entry| entry["id"].to_string());
            }
            assert_eq!(read.len(), written.len(), "{}", published.version);
            for (written, read) in written.iter().zip(&read) {
                assert!(keeps_every_key(written, read), "{written} reads as {read}");
            }
        }
    }
}

#[test]
fn a_removal_that_was_not_over_still_stands_with_what_it_knew() {
    for published in Published::all() {
        let state = published.state();
        let orders = entries(&state.join(constants::runtime::REMOVALS_DIRECTORY_NAME));
        assert!(!orders.is_empty(), "{}", published.version);
        for path in orders {
            let written = published.json(&path);
            let profile = name_of(&path).replace(".json", "");
            let order: RemovalOrder = read_order(&state, &profile).expect("an order");
            write_order(&state, &order).expect("a write");
            let read = published.json(&path);
            assert!(
                keeps_every_key(&written, &read),
                "{written} reads as {read}"
            );
        }
    }
}
