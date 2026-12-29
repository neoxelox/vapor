//! A process that ends keeps its watches. That is for the whole process, so
//! this test has a program of its own.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use vapor_platform::fs_watch::{keep_watches, start_native_watcher};

/// To end the watch, macOS would ask a service that can be late.
#[test]
fn a_watcher_that_drops_at_the_end_of_the_process_keeps_its_watch() {
    let folder = tempfile::tempdir().expect("a folder");
    let root = vapor_shared::paths::canonicalize(folder.path()).expect("its path");
    let (sender, events) = mpsc::channel();
    let watcher = start_native_watcher(root.clone(), sender).expect("it starts");

    keep_watches();
    drop(watcher);
    std::fs::write(root.join("after.txt"), b"x").expect("a file");
    let limit = Instant::now() + Duration::from_secs(30);
    loop {
        let event = events
            .recv_timeout(limit.saturating_duration_since(Instant::now()))
            .expect("the watch goes on");
        if event.path.ends_with("after.txt") {
            return;
        }
    }
}
