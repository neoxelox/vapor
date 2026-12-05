//! The path of a filesystem event, as the watcher of the OS reports it,
//! through the normalization of the daemon's watch bridge.

use std::path::{Component, Path, PathBuf};

use vapor_daemon::fs_events::normalize_event_path;

/// A root that need not exist: the normalization reads no disk.
fn watch_root() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\vapor-fuzz\root")
    } else {
        PathBuf::from("/vapor-fuzz/root")
    }
}

#[cfg(unix)]
fn path_of(data: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(data))
}

#[cfg(not(unix))]
fn path_of(data: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(data).into_owned())
}

/// Whether every component of `path` is a plain name.
fn plain(path: &Path) -> bool {
    path.components()
        .all(|component| matches!(component, Component::Normal(_)))
}

pub fn event_path(data: &[u8]) {
    let root = watch_root();
    let event = path_of(data);
    let normalized = normalize_event_path(&root, &event);

    if let Some(path) = &normalized {
        let inside = path
            .strip_prefix(&root)
            .unwrap_or_else(|_| panic!("{} is outside the root", path.display()));
        assert!(
            plain(inside),
            "{} keeps a step that is not a name",
            path.display()
        );
        assert!(path.to_str().is_some(), "{} is not UTF-8", path.display());
        assert_eq!(
            normalize_event_path(&root, path).as_ref(),
            Some(path),
            "a normalized path normalizes to something else"
        );
    }

    // A path of plain UTF-8 names under the root names a file that can
    // sync: dropping its event would hide a change until the next walk.
    let candidate = if event.is_absolute() {
        event.clone()
    } else {
        root.join(&event)
    };
    let syncable = candidate.to_str().is_some() && candidate.strip_prefix(&root).is_ok_and(plain);
    if syncable {
        assert_eq!(
            normalized.as_ref(),
            Some(&candidate),
            "the event for {} is dropped or moved",
            event.display()
        );
    }
}
