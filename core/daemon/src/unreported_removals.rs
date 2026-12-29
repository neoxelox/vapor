//! The objects of a git repository whose removal nobody reports.
//!
//! macOS reports no removal of a file that had a second name once (a hard
//! link) and has one name left, and none for its folder either. git makes each
//! object and each pack under a temporary name, links it to its own name, and
//! removes the first one. So after a `git gc` the watcher tells of the new pack
//! and not of the old files, and these stayed in the cloud until the next scan
//! of everything.
//!
//! git removes objects after it wrote what holds them now. So when a pack or a
//! list of packs came, the daemon looks which synced files of that `objects/`
//! are gone, some of them per tick, and reports each as the watcher would.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use vapor_shared::constants;

use crate::state_db::{DurableStateDb, StateDbError};

/// The `objects/` folders to look through, each with the last path that was
/// looked at. Memory only: a start scans everything.
#[derive(Default)]
pub(crate) struct UnreportedRemovals {
    folders: BTreeMap<PathBuf, Option<PathBuf>>,
}

impl UnreportedRemovals {
    /// The file at `path` came or changed on this device.
    pub(crate) fn a_file_came(&mut self, path: &Path) {
        if let Some(objects) = objects_of_a_pack(path) {
            self.folders.insert(objects.to_path_buf(), None);
        }
    }

    /// The next synced files that are gone. `the_root_is_here` says whether the
    /// sync folder is the one that the profile has. It is asked after the look:
    /// while a disk is away, or another folder has its place, every file seems
    /// gone.
    pub(crate) fn find(
        &mut self,
        state_db: &DurableStateDb,
        the_root_is_here: impl FnOnce() -> bool,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let Some((objects, after)) = self.folders.pop_first() else {
            return Ok(Vec::new());
        };
        let at_once = constants::engine::UNREPORTED_REMOVALS_LOOKED_AT_PER_TICK;
        let synced = state_db.synced_paths_under(&objects, after.as_deref(), at_once)?;
        let last = (synced.len() == at_once).then(|| synced.last().cloned());
        let is_gone = |path: &PathBuf| {
            path.symlink_metadata()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        let gone: Vec<PathBuf> = synced.into_iter().filter(is_gone).collect();
        if !gone.is_empty() {
            // The watcher reports a folder that left, with all that was in it.
            let is_folder = |folder: std::fs::Metadata| folder.is_dir();
            if !objects.symlink_metadata().is_ok_and(is_folder) {
                return Ok(Vec::new());
            }
            if !the_root_is_here() {
                self.folders.insert(objects, after);
                return Ok(Vec::new());
            }
        }
        if let Some(last) = last {
            self.folders.insert(objects, last);
        }
        Ok(gone)
    }
}

/// The `objects/` folder of a repository, for a path in its `pack/` or `info/`.
fn objects_of_a_pack(path: &Path) -> Option<&Path> {
    let folder = path.parent()?;
    let objects = folder.parent()?;
    let is_pack = matches!(folder.file_name()?.to_str(), Some("pack" | "info"));
    let is_git = |name: &std::ffi::OsStr| name.eq_ignore_ascii_case(".git");
    (is_pack && objects.file_name()? == "objects" && objects.iter().any(is_git)).then_some(objects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn only_a_folder_that_is_here_says_what_is_gone() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let state = temp.path().join("vapor.sqlite");
        let mut state_db = DurableStateDb::open(state).expect("open the state");
        let objects = temp.path().join("app/.git/objects");
        std::fs::create_dir_all(objects.join("ab")).expect("folder");
        let at_once = constants::engine::UNREPORTED_REMOVALS_LOOKED_AT_PER_TICK;
        let rows: Vec<PathBuf> = (0..at_once + 2)
            .map(|n| objects.join(format!("ab/{n:05}")))
            .collect();
        for path in &rows {
            state_db
                .set_sync_index(path, "hash", 1, None, None, "op", SystemTime::UNIX_EPOCH)
                .expect("row");
        }
        std::fs::write(&rows[1], "an object").expect("write");
        let nothing: Vec<PathBuf> = Vec::new();
        let mut look = UnreportedRemovals::default();
        assert_eq!(look.find(&state_db, || true).expect("no look"), nothing);

        look.a_file_came(&objects.join("info/packs"));
        assert_eq!(look.find(&state_db, || false).expect("look"), nothing);
        // The root is back: the look goes on where it was.
        let mut gone = look.find(&state_db, || true).expect("look");
        assert_eq!(gone.len(), at_once - 1);
        gone.extend(look.find(&state_db, || true).expect("the rest"));
        let mut expected = rows.clone();
        expected.remove(1);
        assert_eq!(gone, expected);

        look.a_file_came(&objects.join("info/packs"));
        std::fs::remove_dir_all(&objects).expect("remove the folder");
        assert_eq!(look.find(&state_db, || true).expect("look"), nothing);
        assert!(look.folders.is_empty(), "the watcher reports the folder");
    }

    #[test]
    fn a_look_starts_with_a_pack_or_a_list_of_packs_only() {
        let objects = Some(Path::new("/s/app/.git/objects"));
        let of_a_submodule = Some(Path::new("/s/app/.git/modules/lib/objects"));
        for (path, is) in [
            ("/s/app/.git/objects/pack/pack-1.idx", objects),
            ("/s/app/.git/objects/info/packs", objects),
            (
                "/s/app/.git/modules/lib/objects/pack/pack-1.pack",
                of_a_submodule,
            ),
            ("/s/app/.git/objects/ab/cdef", None),
            ("/s/app/.git/refs/heads/pack/one", None),
            ("/s/app/objects/pack/one", None),
        ] {
            assert_eq!(objects_of_a_pack(Path::new(path)), is, "{path}");
        }
    }
}
