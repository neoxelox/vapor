//! An update of Vapor from the outside: the daemon of this build starts on
//! the runtime directory and the folders that a published version left,
//! with work in hand and questions that wait.
//!
//! The recording was made in a guest (`core/daemon/tests/published/`), so
//! its paths begin with the home of the user of that guest. The scenario
//! gives them a home in its sandbox, and writes the files anew, each with
//! the content, the time, and the tag that the index holds. An update leaves
//! every folder where it is, so the scenario also writes the numbers of the
//! new folders into the database. The numbers of the files go at the start,
//! and the daemon reads each file one time.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use vapor_platform::fs_caps::{FilesystemCapabilities, NativeFilesystemCapabilities};
use vapor_platform::fs_ops::what_tells_a_folder;
use vapor_providers::{FilesystemProvider, Provider, RemotePath};

use crate::cli::Cli;
use crate::daemon::DaemonKind;
use crate::db::StateDb;
use crate::host::Need;
use crate::sandbox::Home;
use crate::scenario::{Ctx, Expect, Scenario, write_file};
use crate::scenarios::cli::answer_with_its_mark;
use crate::wait::wait_until;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "S329",
        name: "state-of-a-published-version",
        proves: "this build starts on the state that each published version left in the middle of its work, sets no database aside, makes no conflict copy and no deletion of its own, sends no file again that was synced, ends the work that waited and the first sync, brings a file that only the cloud folder had, carries over a removal that the user made while no daemon ran, asks the same questions under the same numbers, but for the one of 1.0.0-alpha.2 about a file with a backslash in its name, whose place the question of its folder takes; a skip of the question about that name, given before the update, keeps it away; it does what an answer says, gives a file back from the trash, and ends a removal that was not over",
        needs: &[
            Need::NativeWatcher,
            Need::Filesystem,
            Need::Unix,
            Need::Xattr,
            Need::CaseInsensitiveFs,
        ],
        expect: Expect::Pass,
        run: state_of_a_published_version,
    }]
}

/// The states that the published versions left, in the repository. A guest
/// has no repository, so the harness of the guests brings this folder there.
pub const RECORDED: &str = "core/daemon/tests/published";

/// The home of the user of the guest in which the state was recorded.
const RECORDED_HOME: &str = "/Users/admin";
/// The profile with the synced files, the questions, and the work in hand.
const HOME: &str = "home";
/// The profile whose removal was not over.
const REMOVED: &str = "old";
const SETTLE: Duration = Duration::from_secs(120);

fn state_of_a_published_version(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.set_oracle(crate::scenario::OracleMode::Homes(Vec::new()));
    ctx.allow_warning("Local root is missing");
    ctx.allow_warning("type mismatch");
    ctx.allow_warning("has names that one side cannot hold");
    let recorded = ctx.paths.repo_root.join(RECORDED);
    let mut versions: Vec<PathBuf> = fs::read_dir(&recorded)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    versions.sort();
    ensure!(!versions.is_empty(), "no published version is recorded");
    for version in versions {
        let name = version.file_name().unwrap_or_default().to_string_lossy();
        ctx.note(format!("the state of {name}"));
        an_update_from(ctx, &version, &name)
            .and_then(|()| an_update_after_a_skip(ctx, &version, &name))
            .map_err(|failure| Failure::new(format!("from {name}: {failure}")))?;
    }
    Ok(())
}

/// The two folders of a profile, as the version left them.
struct Folders {
    local: PathBuf,
    cloud: PathBuf,
    /// What each held, by the path in it.
    held: [BTreeMap<String, Value>; 2],
}

impl Folders {
    fn roots(&self) -> [&Path; 2] {
        [&self.local, &self.cloud]
    }
}

/// The words of the question about one file with a backslash in its name, as
/// `1.0.0-alpha.2` asked it, and those of the question about its folder.
fn the_question_about_a_name(of_home: &Folders) -> (String, String) {
    let folder = of_home.local.display();
    let file = "with\\backslash.txt";
    (
        format!(" unsyncable-name {folder}/{file} cannot be synced: "),
        format!(
            " folder-names One name in {folder} cannot be synced. Vapor can rename: \"{file}\" to \
             \"with-backslash.txt\". "
        ),
    )
}

/// The questions that do not hold `words`.
fn without(questions: &[String], words: &str) -> Vec<String> {
    let others = questions.iter().filter(|one| !one.contains(words));
    others.cloned().collect()
}

/// A new home with what the version left.
fn what_it_left(
    ctx: &mut Ctx,
    version: &Path,
    home: &str,
) -> Result<(Home, BTreeMap<String, Folders>), Failure> {
    let home = ctx.new_home(home)?;
    let user = home.local.clone();
    fs::create_dir_all(&user)?;
    let user = vapor_shared::paths::canonicalize(&user)?;
    put_the_runtime_directory(&version.join("vapor-dir"), &home.dir, &user)?;
    let folders = put_the_folders(&version.join("folders.json"), &user)?;
    know_the_folders(&home, &folders)?;
    Ok((home, folders))
}

/// The user skipped the name before the update, so no question about it comes, and every other
/// question is there as before.
fn an_update_after_a_skip(ctx: &mut Ctx, version: &Path, name: &str) -> Result<(), Failure> {
    let (home, folders) = what_it_left(ctx, version, &format!("v{}-skip", name.replace('.', "-")))?;
    let of_home = &folders[HOME];
    let (of_the_file, of_the_folder) = the_question_about_a_name(of_home);
    let before = open_questions(&home)?;
    let asked = [of_the_file, of_the_folder].into_iter();
    let asked = asked.filter(|words| before.iter().any(|question| question.contains(words)));
    let [goes] = asked.collect::<Vec<_>>().try_into().map_err(|found| {
        Failure::new(format!(
            "the recording holds {found:?}, and not one question about a name"
        ))
    })?;
    let cli = ctx.cli_for(&home);
    let list = cli.json(&["decisions", "list", "--json"])?;
    let question = (list["decisions"].as_array().into_iter().flatten())
        .find(|question| {
            question["kind"] == "unsyncable-name" || question["kind"] == "folder-names"
        })
        .ok_or_else(|| Failure::new(format!("no question about a name: {list}")))?;
    let answer = answer_with_its_mark(&cli, question, "skip")?;
    ensure!(answer.success(), "the skip was refused: {answer:?}");

    let daemon = ctx.start_daemon_in(&home, DaemonKind::CliRun, false)?;
    wait_until(SETTLE, "the daemon to answer", || cli.status().is_some())?;
    ctx.settle_home_profile(&home, HOME, SETTLE)?;
    let now = open_questions(&home)?;
    ensure!(
        now == without(&before, &goes),
        "after a skip the open questions are {now:?}, before the update {before:?}"
    );
    ctx.stop_daemon(daemon)
}

fn an_update_from(ctx: &mut Ctx, version: &Path, name: &str) -> Result<(), Failure> {
    let (home, folders) = what_it_left(ctx, version, &format!("v{}", name.replace('.', "-")))?;
    let questions_before = open_questions(&home)?;
    let copies_before = conflict_copies(&folders)?;
    let numbers_before = numbers(&folders)?;
    let index_before = index_rows(&home, folders.keys())?;
    ensure!(
        !questions_before.is_empty() && !copies_before.is_empty(),
        "the recording holds no question or no conflict copy"
    );
    let database = StateDb::at(&home.profile_state_db(HOME));
    let waited =
        database.rows("SELECT path_text FROM queue_intents WHERE kind != 'reconcile_subtree'");
    ensure!(!waited.is_empty(), "the recording holds no work that waits");

    // The user removes a synced file before the new daemon starts. Only the
    // index that the version before wrote says that it is a removal.
    let removed = "notes/13/note-00013.txt";
    let of_home = &folders[HOME];
    fs::remove_file(of_home.local.join(removed))?;

    let daemon = ctx.start_daemon_in(&home, DaemonKind::CliRun, false)?;
    let cli = ctx.cli_for(&home);
    wait_until(SETTLE, "the daemon to answer", || cli.status().is_some())?;
    ctx.settle_home_profile(&home, HOME, SETTLE)?;

    // Nothing that was synced moved, went, or got a second version.
    let waits = |path: &Path| waited.iter().any(|waits| Path::new(waits) == path);
    let mut kept = 0;
    for (side, root) in of_home.roots().into_iter().enumerate() {
        for path in of_home.held[side].keys() {
            let on_both_sides = of_home.held[1 - side].contains_key(path);
            if waits(&of_home.local.join(path)) || !on_both_sides || path == removed {
                continue;
            }
            let there = root.join(path);
            ensure!(
                fs::read_to_string(&there).ok().as_deref()
                    == of_home.held[side][path]["text"].as_str(),
                "{} changed or went",
                there.display()
            );
            ensure!(
                number_of(&there)? == numbers_before[&there],
                "{} was written again",
                there.display()
            );
            kept += 1;
        }
    }
    ensure!(kept > 20, "only {kept} files were compared");
    ensure!(
        conflict_copies(&folders)? == copies_before,
        "the conflict copies are {:?}, before the update {copies_before:?}",
        conflict_copies(&folders)?
    );
    let log = fs::read_to_string(home.daemon_log())?;
    ensure!(
        !log.contains("setting it aside"),
        "a state database was set aside; see the log of the daemon"
    );
    let index = index_rows(&home, folders.keys())?;
    let lost: Vec<&String> = (index_before.difference(&index))
        .filter(|row| !row.ends_with(removed))
        .collect();
    ensure!(lost.is_empty(), "the sync index lost {lost:?}");

    ensure!(
        !of_home.cloud.join(removed).exists(),
        "the file that the user removed came back from the cloud"
    );

    // The work that waited is done.
    let waiting =
        |path: &str| -> [bool; 2] { of_home.roots().map(|root| root.join(path).exists()) };
    for path in &waited {
        let path = Path::new(path)
            .strip_prefix(&of_home.local)
            .unwrap_or(Path::new(path));
        let path = path.to_string_lossy();
        let [here, there] = waiting(&path);
        ensure!(
            here == there,
            "`{path}` is on one side only: here {here}, there {there}"
        );
        if here {
            let [here, there] = of_home.roots().map(|root| fs::read(root.join(&*path)));
            ensure!(here? == there?, "`{path}` differs between the two sides");
        }
    }
    // So is what no transfer waited for yet. What lies under a file of this device has a
    // question, and what Vapor keeps for itself stays in the cloud folder.
    let [held_here, held_there] = &of_home.held;
    let is_under_a_file = |path: &str| {
        let mut above = Path::new(path).ancestors().skip(1);
        above.any(|folder| held_here.contains_key(&*folder.to_string_lossy()))
    };
    let comes = (held_there.keys())
        .filter(|path| !held_here.contains_key(*path) && !path.starts_with(".vapor"))
        .filter(|path| !is_under_a_file(path));
    let comes: Vec<&String> = comes.collect();
    ensure!(!comes.is_empty(), "the recording holds no file that comes");
    for path in comes {
        let [here, there] = of_home.roots().map(|root| fs::read(root.join(path)));
        ensure!(
            here.is_ok_and(|here| there.is_ok_and(|there| here == there)),
            "`{path}`, which only the cloud folder had, did not come"
        );
    }
    wait_until(SETTLE, "the first sync to end", || {
        database.rows("SELECT value FROM state_entries WHERE key = 'first_sync'") == ["ended"]
    })?;

    // The questions are the same ones under the same numbers. But a version that asked about
    // the file with a backslash in its name has another one now: that one goes, and the one of
    // its folder comes in its place, with a name for the file. An answer does what it says.
    let questions = open_questions(&home)?;
    let (goes, comes) = the_question_about_a_name(of_home);
    let has = |all: &[String], words: &str| all.iter().filter(|one| one.contains(words)).count();
    let are_right = match has(&questions_before, &goes) {
        0 => questions == questions_before,
        asked => {
            has(&questions, &goes) == 0
                && has(&questions, &comes) == asked
                && without(&questions, &comes) == without(&questions_before, &goes)
        }
    };
    ensure!(
        are_right,
        "the open questions are {questions:?}, before the update {questions_before:?}"
    );
    keeps_the_cloud_version(ctx, &cli, of_home)?;
    gives_a_file_back(&cli, of_home)?;
    wait_until(SETTLE, "the removal that was not over to end", || {
        !home.profile_state_db(REMOVED).exists()
            && !(home
                .dir
                .join("state/removals")
                .join(format!("{REMOVED}.json")))
            .exists()
    })?;
    ctx.stop_daemon(daemon)
}

/// Answers the question about the file that is a folder in the cloud: the one
/// here goes to the trash, and the folder comes down.
fn keeps_the_cloud_version(ctx: &Ctx, cli: &Cli, folders: &Folders) -> Result<(), Failure> {
    let list = cli.json(&["decisions", "list", "--json"])?;
    let question = (list["decisions"].as_array().into_iter().flatten())
        .find(|question| question["kind"] == "type-mismatch")
        .ok_or_else(|| Failure::new(format!("no question of the kind type-mismatch: {list}")))?;
    let answer = answer_with_its_mark(cli, question, "prefer-cloud")?;
    ensure!(answer.success(), "the answer was refused: {answer:?}");
    ctx.wait_exists(&folders.local.join("report/page.txt"), SETTLE)?;
    ensure!(
        folders.cloud.join("report/page.txt").is_file(),
        "the folder that was kept left the cloud"
    );
    Ok(())
}

/// Restores a file that the version before put into the trash of this device.
fn gives_a_file_back(cli: &Cli, folders: &Folders) -> Result<(), Failure> {
    let list = cli.json(&["trash", "list", "--json"])?;
    let entry = (list["entries"].as_array().into_iter().flatten())
        .find(|entry| {
            let path = entry["originalPath"].as_str().unwrap_or_default();
            // Not what the answer above put there.
            entry["reason"] == "cloud-delete" && path.contains("/notes/")
        })
        .ok_or_else(|| Failure::new(format!("the trash holds no file of this device: {list}")))?;
    let (id, path) = (&entry["id"], &entry["originalPath"]);
    cli.ok(&["trash", "restore", id.as_str().unwrap_or_default()])?;
    let path = Path::new(path.as_str().unwrap_or_default());
    ensure!(path.is_file(), "{} is not back", path.display());
    let relative = path.strip_prefix(&folders.local).unwrap_or(path);
    let there = folders.cloud.join(relative);
    wait_until(SETTLE, "the restored file to reach the cloud", || {
        fs::read(&there).ok() == fs::read(path).ok()
    })
}

// -- What the version left ----------------------------------------------

fn put_the_runtime_directory(from: &Path, to: &Path, user: &Path) -> Result<(), Failure> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if source.is_dir() {
            put_the_runtime_directory(&source, &target, user)?;
            continue;
        }
        match source.extension().and_then(|extension| extension.to_str()) {
            Some("json") => {
                let text = fs::read_to_string(&source)?;
                fs::write(
                    &target,
                    text.replace(RECORDED_HOME, &user.to_string_lossy()),
                )?;
            }
            _ => {
                fs::copy(&source, &target)?;
            }
        }
    }
    // After the log of each database is next to it.
    for entry in fs::read_dir(to)?.flatten() {
        if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "sqlite")
        {
            move_the_paths(&entry.path(), user)?;
        }
    }
    Ok(())
}

/// Opens a database of the recording so that its log stays what it is after a
/// daemon that was killed: full, and not yet in the database.
fn with_its_log(database: &Path) -> rusqlite::Result<rusqlite::Connection> {
    let connection = rusqlite::Connection::open(database)?;
    connection.execute_batch("PRAGMA wal_autocheckpoint = 0;")?;
    connection.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )?;
    Ok(connection)
}

/// Writes the paths of `user` in the place of the recorded ones. The records
/// of the three uploads in hand go by a hash of the old path, so they say
/// nothing about a file here. The
/// scenario writes this database before the daemon starts, and only reads it
/// from then on.
fn move_the_paths(database: &Path, user: &Path) -> Result<(), Failure> {
    let failure = |error: rusqlite::Error| {
        Failure::new(format!("move the paths in {}: {error}", database.display()))
    };
    let user = user.to_string_lossy();
    let connection = with_its_log(database).map_err(failure)?;
    let columns: Vec<(String, String)> = connection
        .prepare(
            "SELECT m.name, c.name FROM sqlite_master m JOIN pragma_table_info(m.name) c
             WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%' AND c.type = 'TEXT'",
        )
        .and_then(|mut statement| {
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
        .map_err(failure)?;
    for (table, column) in columns {
        // A folded path is in small letters.
        for (from, to) in [
            (RECORDED_HOME.to_string(), user.to_string()),
            (RECORDED_HOME.to_lowercase(), user.to_lowercase()),
        ] {
            connection
                .execute(
                    &format!("UPDATE {table} SET {column} = replace({column}, ?1, ?2)"),
                    [&from, &to],
                )
                .map_err(failure)?;
        }
    }
    Ok(())
}

/// Writes what tells each synced folder, here and in the cloud folder, into
/// the database of its profile. With the recorded numbers, each folder is
/// another one that took the path, and its rows say nothing about its files.
fn know_the_folders(home: &Home, folders: &BTreeMap<String, Folders>) -> Result<(), Failure> {
    for (profile, folders) in folders {
        let database = home.profile_state_db(profile);
        let failure = |error: rusqlite::Error| {
            Failure::new(format!(
                "write the folders into {}: {error}",
                database.display()
            ))
        };
        let connection = with_its_log(&database).map_err(failure)?;
        let paths: Vec<String> = connection
            .prepare("SELECT path_text FROM sync_folders")
            .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
            .map_err(failure)?;
        let cloud = FilesystemProvider::new();
        (cloud.ensure_cloud_root(&folders.cloud.to_string_lossy()))
            .map_err(|error| Failure::new(error.message))?;
        for path in paths {
            let relative = Path::new(&path).strip_prefix(&folders.local);
            let relative = relative.map_err(|error| Failure::new(format!("{path}: {error}")))?;
            // The recording names the files only, and a folder can have none.
            for root in folders.roots() {
                fs::create_dir_all(root.join(relative))?;
            }
            let there = RemotePath::new(relative.to_string_lossy().into_owned())
                .map_err(|error| Failure::new(format!("{path}: {error}")))?;
            let there = (cloud.stat(&there)).map_err(|error| Failure::new(error.message))?;
            connection
                .execute(
                    "UPDATE sync_folders SET folder_here = ?1, remote_id = ?2 WHERE path_text = ?3",
                    rusqlite::params![
                        what_tells_a_folder(Path::new(&path)),
                        there.and_then(|folder| folder.id),
                        path
                    ],
                )
                .map_err(failure)?;
        }
    }
    Ok(())
}

fn put_the_folders(recorded: &Path, user: &Path) -> Result<BTreeMap<String, Folders>, Failure> {
    let caps = NativeFilesystemCapabilities::for_current_host();
    let recorded: Value = serde_json::from_slice(&fs::read(recorded)?)?;
    let mut found = BTreeMap::new();
    for (profile, sides) in recorded.as_object().into_iter().flatten() {
        let mut held = [BTreeMap::new(), BTreeMap::new()];
        let mut roots = [PathBuf::new(), PathBuf::new()];
        for (at, side) in ["local", "cloud"].into_iter().enumerate() {
            let side = &sides[side];
            roots[at] = user.join(side["folder"].as_str().unwrap_or_default());
            for (path, file) in side["files"].as_object().into_iter().flatten() {
                let target = roots[at].join(path);
                match (file["text"].as_str(), file["bytes"].as_u64()) {
                    (Some(text), _) => write_file(&target, text)?,
                    // A large file on its way: any bytes, since the index
                    // has no row of it.
                    (None, Some(_)) => write_file(&target, path.repeat(30_000))?,
                    // The file that nobody could read. Its user repaired it.
                    (None, None) => write_file(&target, "it can be read now\n")?,
                }
                if let Some(tag) = file["tag"].as_str() {
                    caps.write_tag(&target, "sh.arn.vapor.op-id", tag)?;
                }
                let millis = file["modifiedAtMs"].as_u64().unwrap_or_default();
                (fs::File::options().write(true).open(&target)?)
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_millis(millis))?;
                held[at].insert(path.clone(), file.clone());
            }
        }
        let [local, cloud] = roots;
        found.insert(profile.clone(), Folders { local, cloud, held });
    }
    Ok(found)
}

// -- What there is now ----------------------------------------------------

/// Each open question: its profile, its number, its kind, and its words.
fn open_questions(home: &Home) -> Result<Vec<String>, Failure> {
    let mut found = Vec::new();
    for profile in fs::read_dir(home.dir.join("state/profiles"))?.flatten() {
        let id = profile.file_name().to_string_lossy().into_owned();
        let rows = StateDb::at(&home.profile_state_db(&id)).rows(
            "SELECT id || ' ' || kind || ' ' || question FROM pending_decisions \
             WHERE resolved_at_ms IS NULL",
        );
        found.extend(rows.into_iter().map(|row| format!("{id} {row}")));
    }
    found.sort();
    Ok(found)
}

fn files_under(root: &Path) -> Result<Vec<PathBuf>, Failure> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            } else {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    Ok(found)
}

fn conflict_copies(folders: &BTreeMap<String, Folders>) -> Result<Vec<PathBuf>, Failure> {
    let mut found = Vec::new();
    for root in folders.values().flat_map(Folders::roots) {
        found.extend(files_under(root)?);
    }
    found.retain(|path| path.to_string_lossy().contains("~conflict-"));
    Ok(found)
}

fn numbers(folders: &BTreeMap<String, Folders>) -> Result<BTreeMap<PathBuf, u64>, Failure> {
    let mut found = BTreeMap::new();
    for root in folders.values().flat_map(Folders::roots) {
        for path in files_under(root)? {
            found.insert(path.clone(), number_of(&path)?);
        }
    }
    Ok(found)
}

#[cfg(unix)]
fn number_of(path: &Path) -> Result<u64, Failure> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::symlink_metadata(path)?.ino())
}

#[cfg(not(unix))]
fn number_of(_path: &Path) -> Result<u64, Failure> {
    Err(Failure::new("this host gives a file no number"))
}

/// The files that the sync index of each profile has a row for.
fn index_rows<'a>(
    home: &Home,
    profiles: impl Iterator<Item = &'a String>,
) -> Result<BTreeSet<String>, Failure> {
    let mut found = BTreeSet::new();
    for profile in profiles {
        let rows = StateDb::at(&home.profile_state_db(profile));
        let rows = rows.rows("SELECT path_text FROM sync_index");
        found.extend(rows.into_iter().map(|path| format!("{profile} {path}")));
    }
    ensure!(!found.is_empty(), "no profile has a sync index");
    Ok(found)
}
