//! A test binary never writes under the runtime directory of the person
//! who runs it, whatever its environment. With neither `VAPOR_DIR` nor
//! `VAPOR_ENV`, a debug build uses the `.vapor` of the checkout, never
//! the one in the home folder.

#![cfg(debug_assertions)]

use std::process::Command;

use vapor_shared::constants::env::{VAPOR_DIR, VAPOR_ENV};

const CHILD: &str = "the_child_logs_one_line";

/// Run by the test below, in a process of its own: one line through the
/// logger of the daemon, with the environment that the parent gave.
#[test]
#[ignore = "the child of the test below"]
fn the_child_logs_one_line() {
    vapor_daemon::logging::info("a test binary logs a line", &[]);
}

#[test]
fn a_test_binary_with_no_runtime_directory_writes_nothing_in_the_home_folder() {
    let home = tempfile::TempDir::new().expect("home");
    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--ignored", "--exact", CHILD])
        .env_remove(VAPOR_DIR)
        .env_remove(VAPOR_ENV)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .expect("the child runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let written = home.path().join(".vapor");
    assert!(
        !written.exists(),
        "the child wrote under the home folder: {}",
        written.display()
    );
}
