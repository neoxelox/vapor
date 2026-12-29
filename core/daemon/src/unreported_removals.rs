//! The objects of a git repository whose removal nobody reports.
//!
//! macOS reports no removal of a file that had a second name once (a hard
//! link) and has one name left, and no change of its folder either. git makes each
//! object and each pack under a temporary name, links it to its own name, and
//! removes the first one. So after a `git gc` the watcher tells of the new pack
//! and not of the old files, and these stayed in the cloud until the next scan
//! of everything.
//!
//! git removes objects after it wrote what holds them now. So when a pack or a
//! list of packs came, the daemon looks which synced files of that `objects/`
//! are gone, some of them per tick. It begins when the new pack is in the
//! cloud: until then the old files hold the history there.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_shared::constants;

use crate::state_db::{DurableStateDb, StateDbError};

/// The looks to make. Memory only: a start scans everything.
#[derive(Default)]
pub(crate) struct UnreportedRemovals {
    looks: VecDeque<Look>,
}

struct Look {
    /// The `objects/` folder of a repository.
    objects: PathBuf,
    /// The last path that was looked at.
    after: Option<PathBuf>,
    /// Another pack came since the look began, so one more look follows it.
    again: bool,
    asked_at: SystemTime,
}

/// A look that still waits after this long ends: a scan of everything found by
/// then what it would find.
const LASTS_AT_MOST: Duration =
    Duration::from_secs(2 * constants::engine::WHOLE_SCOPE_RECONCILE_INTERVAL_SECONDS);

impl Look {
    fn at(objects: PathBuf, asked_at: SystemTime) -> Self {
        Self {
            objects,
            after: None,
            again: false,
            asked_at,
        }
    }
}

impl UnreportedRemovals {
    /// The file at `path` came or changed on this device.
    pub(crate) fn a_file_came(&mut self, path: &Path, now: SystemTime) {
        let Some(objects) = objects_of_a_pack(path) else {
            return;
        };
        match self.looks.iter_mut().find(|look| look.objects == objects) {
            Some(look) => look.again = look.after.is_some(),
            None => self.looks.push_back(Look::at(objects.to_path_buf(), now)),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.looks.is_empty()
    }

    /// The next synced files that are gone, in the first repository whose packs
    /// are all in the cloud. `the_root_is_here` says whether the sync folder is
    /// the one that the profile has. While a disk is away, or another folder has
    /// its place, every file seems gone, so it is asked before the look and
    /// after it.
    pub(crate) fn find(
        &mut self,
        state_db: &DurableStateDb,
        the_root_is_here: impl Fn() -> bool,
        now: SystemTime,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        if self.looks.is_empty() || !the_root_is_here() {
            return Ok(Vec::new());
        }
        for _ in 0..self.looks.len() {
            let Some(look) = self.looks.pop_front() else {
                break;
            };
            let is_old = (now.duration_since(look.asked_at)).is_ok_and(|age| age > LASTS_AT_MOST);
            // The watcher reports a folder that left, with all that was in it.
            if is_old || !is_a_folder(&look.objects) {
                continue;
            }
            if are_in_the_cloud(state_db, &look.objects)? {
                return self.go_on(look, state_db, the_root_is_here, now);
            }
            self.looks.push_back(look);
        }
        Ok(Vec::new())
    }

    fn go_on(
        &mut self,
        mut look: Look,
        state_db: &DurableStateDb,
        the_root_is_here: impl Fn() -> bool,
        now: SystemTime,
    ) -> Result<Vec<PathBuf>, StateDbError> {
        let at_once = constants::engine::UNREPORTED_REMOVALS_LOOKED_AT_PER_TICK;
        let synced = state_db.synced_paths_under(&look.objects, look.after.as_deref(), at_once)?;
        let last = synced.last().cloned();
        let is_over = synced.len() < at_once;
        let is_gone = |path: &PathBuf| {
            path.symlink_metadata()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        let gone: Vec<PathBuf> = synced.into_iter().filter(is_gone).collect();
        if !gone.is_empty() {
            if !is_a_folder(&look.objects) {
                return Ok(Vec::new());
            }
            // git can have written another pack since the look began, and
            // removed the one that was in the cloud.
            if !the_root_is_here() || !are_in_the_cloud(state_db, &look.objects)? {
                self.looks.push_back(look);
                return Ok(Vec::new());
            }
        }
        if !is_over {
            look.after = last;
            self.looks.push_back(look);
        } else if look.again {
            self.looks.push_back(Look::at(look.objects, now));
        }
        Ok(gone)
    }
}

fn is_a_folder(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|found| found.is_dir())
}

/// Whether each pack of the repository of `objects` synced with its index, and
/// nothing in their folder is owed to the cloud. A file with no row counts as
/// owed, whatever keeps it here: a report that did not settle, a scan that has
/// still to list the folder, or a rule.
fn are_in_the_cloud(state_db: &DurableStateDb, objects: &Path) -> Result<bool, StateDbError> {
    let packs = objects.join("pack");
    if state_db.an_upload_is_owed_under(&packs)? {
        return Ok(false);
    }
    let files = match std::fs::read_dir(packs) {
        Ok(files) => files,
        Err(error) => return Ok(error.kind() == std::io::ErrorKind::NotFound),
    };
    for file in files {
        let Ok(file) = file else {
            return Ok(false);
        };
        // The names of a pack differ: `pack-*`, and `loose-*` of `git
        // maintenance`. git writes one under a name that starts with a dot.
        let name = file.file_name();
        let name = name.to_string_lossy();
        let is_a_pack =
            !name.starts_with('.') && [".pack", ".idx"].iter().any(|end| name.ends_with(end));
        if is_a_pack && state_db.sync_index(&file.path())?.is_none() {
            return Ok(false);
        }
    }
    Ok(true)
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
    use crate::event_intents::PendingIntentKind;
    use crate::retry::RetryFailureKind;
    use std::time::SystemTime;

    const NOW: SystemTime = SystemTime::UNIX_EPOCH;
    const AT_ONCE: usize = constants::engine::UNREPORTED_REMOVALS_LOOKED_AT_PER_TICK;

    struct Device {
        temp: tempfile::TempDir,
        state_db: DurableStateDb,
        removals: UnreportedRemovals,
    }

    impl Device {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let state = temp.path().join("vapor.sqlite");
            Self {
                state_db: DurableStateDb::open(state).expect("open the state"),
                removals: UnreportedRemovals::default(),
                temp,
            }
        }

        /// A repository with `count` synced objects, none of them here.
        fn repository(&mut self, name: &str, count: usize) -> (PathBuf, Vec<PathBuf>) {
            let objects = self.temp.path().join(name).join(".git/objects");
            for folder in ["ab", "pack"] {
                std::fs::create_dir_all(objects.join(folder)).expect("folder");
            }
            let gone: Vec<PathBuf> = (0..count)
                .map(|n| objects.join(format!("ab/{n:05}")))
                .collect();
            for path in &gone {
                self.state_db
                    .set_sync_index(path, "hash", 1, None, None, "op", NOW)
                    .expect("row");
            }
            (objects, gone)
        }

        fn a_list_came(&mut self, objects: &Path) {
            self.removals.a_file_came(&objects.join("info/packs"), NOW);
        }

        fn find(&mut self, the_root_is_here: bool) -> Vec<PathBuf> {
            self.removals
                .find(&self.state_db, || the_root_is_here, NOW)
                .expect("look")
        }
    }

    #[test]
    fn only_a_folder_that_is_here_says_what_is_gone() {
        let mut device = Device::new();
        let (objects, mut gone) = device.repository("app", AT_ONCE + 2);
        std::fs::write(gone.remove(1), "an object").expect("write");
        assert_eq!(device.find(true).len(), 0, "no pack came");

        device.a_list_came(&objects);
        assert_eq!(device.find(false).len(), 0, "the root is away");
        // It leaves during the look.
        let asked = std::cell::Cell::new(0);
        let leaves = || asked.replace(asked.get() + 1) == 0;
        let found = device.removals.find(&device.state_db, leaves, NOW);
        assert_eq!(found.expect("look").len(), 0);
        assert_eq!(asked.get(), 2);

        // The root is back, and the look starts where it was.
        let mut found = device.find(true);
        assert_eq!(found.len(), AT_ONCE - 1);
        found.extend(device.find(true));
        assert_eq!(found, gone);
        assert!(device.removals.is_empty());

        device.a_list_came(&objects);
        std::fs::remove_dir_all(&objects).expect("remove the folder");
        assert_eq!(device.find(true).len(), 0);
        assert!(device.removals.is_empty(), "the watcher reports the folder");
    }

    /// Until then the old packs hold the history in the cloud.
    #[test]
    fn nothing_is_gone_before_the_new_pack_is_in_the_cloud() {
        let mut device = Device::new();
        let (objects, gone) = device.repository("app", 2);
        let (_, others) = device.repository("other", 1);
        let pack = objects.join("pack/pack-2.pack");
        std::fs::write(&pack, "a pack").expect("write");
        // A rule hides this one, and it never gets a row.
        std::fs::write(objects.join("pack/.DS_Store"), "of Finder").expect("write");
        device.removals.a_file_came(&pack, NOW);
        assert_eq!(device.find(true).len(), 0, "nothing says that it is there");

        device
            .state_db
            .enqueue_intent(&pack, PendingIntentKind::Upload, NOW)
            .expect("enqueue");
        assert_eq!(device.find(true).len(), 0, "its upload waits");
        let upload = device.state_db.lease_next_ready(NOW).expect("lease");
        let upload = upload.expect("the upload").id;
        assert_eq!(device.find(true).len(), 0, "its upload runs");
        // Another repository does not wait for it.
        device.a_list_came(&device.temp.path().join("other/.git/objects"));
        assert_eq!(device.find(true), others);

        device
            .state_db
            .finalize_leased_failure(upload, RetryFailureKind::Permanent, "refused", NOW)
            .expect("fail");
        assert_eq!(device.find(true).len(), 0, "its upload failed for good");
        let packs = [pack.as_path()];
        device.state_db.end_failures_at(&packs).expect("a new try");
        assert_eq!(device.find(true).len(), 0, "it has no row yet");
        device
            .state_db
            .set_sync_index(&pack, "hash", 6, None, None, "op", NOW)
            .expect("it synced");
        assert_eq!(device.find(true), gone);
    }

    /// The second run of `git maintenance` packs what is loose, and removes what
    /// the pack of the first one holds.
    #[test]
    fn a_pack_with_another_name_counts_and_one_that_comes_during_the_look_too() {
        let mut device = Device::new();
        let (objects, gone) = device.repository("app", 2);
        let loose = objects.join("pack/loose-1.pack");
        std::fs::write(&loose, "a pack").expect("write");
        std::fs::write(objects.join("pack/.tmp-7-pack-2.pack"), "half").expect("write");
        device.a_list_came(&objects);
        assert_eq!(device.find(true).len(), 0, "a pack is not in the cloud");
        let row = |device: &mut Device, path: &Path| {
            let state_db = &mut device.state_db;
            (state_db.set_sync_index(path, "hash", 6, None, None, "op", NOW)).expect("it synced");
        };
        row(&mut device, &loose);

        // The root is asked before the look and after it.
        let next = objects.join("pack/pack-3.pack");
        let asked = std::cell::Cell::new(0);
        let git_goes_on = || {
            if asked.replace(asked.get() + 1) == 1 {
                std::fs::write(&next, "a pack").expect("write");
            }
            true
        };
        let found = device
            .removals
            .find(&device.state_db, git_goes_on, NOW)
            .expect("look");
        assert_eq!((found.len(), asked.get()), (0, 2));
        assert_eq!(device.find(true).len(), 0);
        row(&mut device, &next);
        assert_eq!(device.find(true), gone);
    }

    #[test]
    fn a_look_that_waits_ends_after_a_scan_of_everything() {
        let mut device = Device::new();
        let (objects, _) = device.repository("app", 1);
        std::fs::write(objects.join("pack/pack-1.pack"), "a pack").expect("write");
        device.a_list_came(&objects);
        for (after, waits) in [(LASTS_AT_MOST, true), (LASTS_AT_MOST * 2, false)] {
            let found = (device.removals).find(&device.state_db, || true, NOW + after);
            assert_eq!(found.expect("look").len(), 0);
            assert_eq!(!device.removals.is_empty(), waits);
        }
    }

    #[test]
    fn a_pack_that_comes_during_a_look_starts_one_more_and_ends_the_first() {
        let mut device = Device::new();
        let (objects, gone) = device.repository("app", AT_ONCE + 1);
        let (other, others) = device.repository("other", 1);
        device.a_list_came(&objects);
        device.a_list_came(&objects);
        device.a_list_came(&other);
        let mut found = device.find(true);
        device.a_list_came(&objects);
        assert_eq!(device.find(true), others, "the repositories take turns");
        found.extend(device.find(true));
        assert_eq!(found, gone);
        assert_eq!(
            device.find(true).len() + device.find(true).len(),
            gone.len()
        );
        assert!(device.removals.is_empty());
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
