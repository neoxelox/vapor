//! The daemon opens the state database of a profile a second time while
//! the runtime of that profile has it open. The first connection keeps
//! its locks. Without them, a `vapor` command that looks at the database
//! takes itself for its last user and removes the write-ahead log. What
//! the daemon writes after that reaches no one, and a crash loses it.
//!
//! Not every SQLite shows the fault. Version 3.54.1 looks for a live
//! connection of another process before it removes the log
//! (`unixIsSharingShmNode` in `os_unix.c`), and with the SQLite of macOS
//! the test passes with the fault too. So a green run on a Mac proves
//! nothing about the fault; the run on Ubuntu does.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use vapor_daemon::state_db::DurableStateDb;
use vapor_shared::constants::env::{VAPOR_DIR, VAPOR_ENV};

const DATABASE: &str = "STATE_DB_LOCKS_DATABASE";
const KEY: &str = "written-after-the-look";

fn database_of_the_child() -> PathBuf {
    std::env::var_os(DATABASE)
        .map(PathBuf::from)
        .expect("the parent names the database")
}

/// Runs one of the children below in a process of its own, as a `vapor`
/// command is one: locks between processes say nothing inside one.
fn run_child(name: &str, database: &Path) {
    let directory = database.parent().expect("parent");
    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--ignored", "--exact", name])
        .env(DATABASE, database)
        .env(VAPOR_DIR, directory)
        .env(VAPOR_ENV, "dev")
        .output()
        .expect("the child runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "a child of the test below"]
fn the_child_looks_at_the_database_and_goes() {
    DurableStateDb::open(database_of_the_child()).expect("open");
}

#[test]
#[ignore = "a child of the test below"]
fn the_child_reads_what_was_written_last() {
    let database = DurableStateDb::open(database_of_the_child()).expect("open");
    assert!(
        database.state(KEY).expect("read").is_some(),
        "the write of the daemon is not in the database"
    );
}

#[test]
fn what_the_daemon_writes_after_a_second_connection_went_reaches_a_command() {
    let temp = tempfile::TempDir::new().expect("temp");
    let path = temp.path().join("state/vapor.sqlite");
    let mut daemon = DurableStateDb::open(&path).expect("open");
    drop(DurableStateDb::open(&path).expect("a second connection"));

    run_child("the_child_looks_at_the_database_and_goes", &path);
    daemon
        .set_state(KEY, "yes", SystemTime::now())
        .expect("write");
    run_child("the_child_reads_what_was_written_last", &path);
}
