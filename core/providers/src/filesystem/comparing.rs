//! The comparing area of the trash of a cloud folder on a disk.
//!
//! A compared deletion takes its object out of its name into an entry
//! of its own under `.vapor/cloud-trash/comparing/<install>/<profile>/`,
//! compares what left with what the engine saw, and only then moves it
//! into a day of the trash, puts it back, or removes it when the trash
//! is off. No reader of the trash looks in the comparing area: the
//! list, a restore, an empty, the purge, and a take of room see a file
//! only once its comparison ended. `<install>` is named after the device
//! id of the install, as its folder in the trash of a volume is. A
//! provider makes entries and sweeps in the folder of its own install
//! and profile only.
//!
//! An entry that a stop left ends at the next run of the same profile:
//! by its record, which the changes poll ends, or, with no record left,
//! at the first poll, by a move back to its path that replaces nothing.
//! A record comes from the database of its profile, so it ends its entry
//! in any install folder of that profile: the device id can change
//! between two runs. An entry of a provider that still lives in this
//! process (a runtime of the profile that still ends) is not one: its
//! deletion can still run. The move with no record needs a device id
//! that `vapor.json` holds. An install that could not store one has a
//! random id for each run, so the folder of an earlier run is another
//! one: an entry there with no record stays.

use std::collections::BTreeSet;
use std::collections::hash_map::RandomState;
use std::ffi::OsStr;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use vapor_shared::constants;

use super::cloud_trash::restored_name;
use super::taken_root::{OpenRoot, TakenRoot};
use super::{
    claim, cloud_trash_root, no_place_in_trash, place_in_trash, remove_empty_trash_folders,
};

/// The folder of one install and one profile in the comparing area of
/// a cloud folder, and the entries that this provider makes there.
pub(super) struct ComparingArea {
    /// The device id that names the folder of the install, and whether
    /// `vapor.json` holds it: the one of this process unless a test sets
    /// one.
    device_id: Option<(String, bool)>,
    install: OnceLock<Install>,
    profile: String,
    /// The first part of the name of each entry that this provider
    /// makes. It is random, so no other run makes an entry with it.
    run: String,
    next: AtomicU64,
    swept: AtomicBool,
}

impl ComparingArea {
    /// The area of `profile` for the install of this process.
    pub(super) fn of(profile: &str) -> Self {
        Self::with_device_id(None, profile)
    }

    /// The area of `profile` for the install whose device id is
    /// `device_id`, which `vapor.json` holds when `stored` is set.
    #[cfg(test)]
    pub(super) fn of_install(device_id: &str, stored: bool, profile: &str) -> Self {
        Self::with_device_id(Some((device_id.to_string(), stored)), profile)
    }

    fn with_device_id(device_id: Option<(String, bool)>, profile: &str) -> Self {
        let run = format!("{:016x}", RandomState::new().build_hasher().finish());
        lock(live_runs()).insert(run.clone());
        Self {
            device_id,
            install: OnceLock::new(),
            profile: profile.to_string(),
            run,
            next: AtomicU64::new(0),
            swept: AtomicBool::new(false),
        }
    }

    /// The folder of the install, read when a deletion or the sweep
    /// first needs it: the device id of this process is read once, and a
    /// caller that never deletes never reads it.
    fn install(&self) -> &Install {
        self.install.get_or_init(|| {
            let (device_id, stored) = self.device_id.clone().unwrap_or_else(|| {
                (
                    vapor_shared::device_id::for_process(),
                    vapor_shared::device_id::process_id_is_stored(),
                )
            });
            match vapor_shared::runtime_paths::volume_trash_scope(&device_id) {
                Some(folder) => Install { folder, stored },
                // An install with no device id has a folder for this run.
                None => Install {
                    folder: self.run.clone(),
                    stored: false,
                },
            }
        })
    }

    /// The comparing area of the cloud folder `root`.
    fn area(root: &Path) -> PathBuf {
        cloud_trash_root(root).join(constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY)
    }

    /// The folder of this install and profile in the comparing area of
    /// the cloud folder `root`.
    pub(super) fn folder(&self, root: &Path) -> PathBuf {
        Self::area(root)
            .join(&self.install().folder)
            .join(&self.profile)
    }

    /// Moves the object at `source` into a new entry of this provider,
    /// under `relative`, the path that it had in the cloud folder `root`.
    /// Nothing is replaced. Returns where the object is now. The error
    /// is `NotFound` only when the object is gone.
    pub(super) fn take_in(
        &self,
        root: &OpenRoot,
        source: &Path,
        relative: &Path,
    ) -> io::Result<PathBuf> {
        let folder = self.folder(root.path());
        for _ in 0..constants::provider::CLOUD_TRASH_PLACE_ATTEMPTS {
            root.make_folders(&folder)
                .map_err(|error| no_place_in_trash(&error))?;
            let entry = folder.join(format!(
                "{}-{}",
                self.run,
                self.next.fetch_add(1, Ordering::Relaxed)
            ));
            match root.make_folder(&entry) {
                Ok(()) => {
                    let place = entry.join(relative);
                    let rename = OpenRoot::rename_to_a_name_of_its_own;
                    return match place_in_trash(root, source, &place, rename) {
                        Ok(()) => Ok(place),
                        Err(error) => {
                            remove_empty_trash_folders(root.path(), &place);
                            Err(error)
                        }
                    };
                }
                // The name is taken, or the folder went with the end of
                // another deletion, which left it empty.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
                    ) => {}
                Err(error) => return Err(no_place_in_trash(&error)),
            }
        }
        Err(io::Error::other(
            "the comparing area of the cloud trash has no free place for the file",
        ))
    }

    /// The entry of this profile in the cloud folder `root` that holds
    /// `place`, or is `place`, with the path of `place` in it. The entry
    /// can be in the folder of any install: a record of the profile names
    /// the entry that an earlier device id made. `None` for a place
    /// anywhere else: in a day of the trash, in the folder of another
    /// profile, or on a path with a `..` in it.
    pub(super) fn entry_of(&self, root: &Path, place: &Path) -> Option<(PathBuf, PathBuf)> {
        let area = Self::area(root);
        let mut names = place.strip_prefix(&area).ok()?.components();
        let (
            Some(Component::Normal(install)),
            Some(Component::Normal(profile)),
            Some(Component::Normal(entry)),
        ) = (names.next(), names.next(), names.next())
        else {
            return None;
        };
        if profile != OsStr::new(&self.profile) {
            return None;
        }
        let inside = names.as_path().to_path_buf();
        inside
            .components()
            .all(|name| matches!(name, Component::Normal(_)))
            .then(|| (area.join(install).join(profile).join(entry), inside))
    }

    /// Removes the folders on the way from `taken`, in an entry of this
    /// profile, up to the cloud folder `root` that hold
    /// nothing, the entry too: a deletion leaves no folder of its own.
    /// A deletion that makes an entry at that moment makes its folders
    /// again.
    pub(super) fn remove_empty_folders(&self, root: &Path, taken: &Path) {
        if self.entry_of(root, taken).is_some() {
            remove_empty_trash_folders(root, taken);
        }
    }

    /// Whether this provider still has to sweep its folder, and the
    /// sweep is now its own. One sweep in the life of a provider, and
    /// none with a device id that `vapor.json` does not hold.
    pub(super) fn sweep_is_due(&self) -> bool {
        self.install().stored && !self.swept.swap(true, Ordering::SeqCst)
    }

    /// Whether `vapor.json` holds the device id that names the folder of
    /// this install. Without it, no entry of an earlier run is found.
    pub(super) fn install_is_stored(&self) -> bool {
        self.install().stored
    }

    /// Whether no entry of this install and profile waits in `root`, by
    /// a listing that was read to its end with no error. No folder there
    /// reads as no entry: the caller checks that `root` is still there.
    pub(super) fn holds_no_entry(&self, root: &Path) -> io::Result<bool> {
        let entries = match fs::read_dir(self.folder(root)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        for entry in entries {
            if entry?.file_type()?.is_dir() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The entries in the folder of this install and profile in `root`
    /// that earlier runs made: an entry of a provider that lives in this
    /// process, this one too, is never one.
    pub(super) fn entries_of_earlier_runs(&self, root: &Path) -> io::Result<Vec<PathBuf>> {
        let listed: Vec<fs::DirEntry> = match fs::read_dir(self.folder(root)) {
            Ok(entries) => entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .collect(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        // Read after the listing: a run is live before it makes its first
        // entry, so each entry listed of a run that still lives is known.
        let live = lock(live_runs()).clone();
        let mut entries: Vec<PathBuf> = listed
            .into_iter()
            .filter(|entry| {
                !entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.split_once('-'))
                    .is_some_and(|(run, _)| live.contains(run))
            })
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        Ok(entries)
    }
}

impl Drop for ComparingArea {
    fn drop(&mut self) {
        lock(live_runs()).remove(&self.run);
    }
}

/// The run of each comparing area that lives in this process.
fn live_runs() -> &'static Mutex<BTreeSet<String>> {
    static RUNS: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    RUNS.get_or_init(Mutex::default)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The folder of an install in the comparing area.
struct Install {
    folder: String,
    /// Whether `vapor.json` holds the device id that names it.
    stored: bool,
}

/// Moves what the entry folder `from` holds into the folder `to` of the
/// cloud folder: an object whose name is free there goes in one rename,
/// a folder whose name is a folder there goes into it the same way, and
/// anything else lands next to its name, as a restore names it, with
/// `day`. Nothing is replaced. Each path that an object went to is
/// added to `moved`. A link is no folder here, and is not followed.
/// `cloud` is the cloud folder, opened for each rename.
pub(super) fn put_back_into(
    cloud: &TakenRoot,
    from: &Path,
    to: &Path,
    day: &str,
    moved: &mut Vec<PathBuf>,
) -> io::Result<()> {
    for child in fs::read_dir(from)? {
        let child = child?;
        let source = child.path();
        let name = child.file_name();
        if name
            .to_str()
            .is_some_and(|name| name.starts_with(constants::provider::HOLD_FILE_PREFIX))
        {
            // A stop in a move into this entry left it.
            fs::remove_file(&source)?;
            continue;
        }
        let target = to.join(&name);
        if claim::metadata_at(&target).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
            match rename_to_a_free_name(cloud, &source, &target) {
                Ok(()) => {
                    moved.push(target);
                    continue;
                }
                // Taken, or claimed by another device at this moment.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::ResourceBusy
                    ) => {}
                Err(error) => return Err(error),
            }
        }
        let both_folders = child.file_type()?.is_dir()
            && fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.is_dir());
        if both_folders {
            put_back_into(cloud, &source, &target, day, moved)?;
            vapor_platform::fs_ops::remove_empty_folder(&source)?;
        } else {
            moved.push(place_beside(cloud, &source, to, &name, day)?);
        }
    }
    Ok(())
}

/// Gives the object at `source` its name `target` back, as [`put_back_into`]
/// does for one object, and says where it is then. With the name taken again,
/// the object lands next to it.
pub(super) fn put_one_back(
    cloud: &TakenRoot,
    source: &Path,
    target: &Path,
    day: &str,
) -> io::Result<PathBuf> {
    let (Some(folder), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    // The folder can be gone by now: it held this one object.
    cloud.open()?.make_folders(folder)?;
    match rename_to_a_free_name(cloud, source, target) {
        // Taken, or claimed by another device at this moment.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::ResourceBusy
            ) =>
        {
            place_beside(cloud, source, folder, name, day)
        }
        answer => answer.map(|()| target.to_path_buf()),
    }
}

fn rename_to_a_free_name(cloud: &TakenRoot, from: &Path, to: &Path) -> io::Result<()> {
    cloud.open()?.rename_to_a_free_name(from, to)
}

/// Moves `source` to a free name next to `name` in the folder `to`, as
/// a restore names it.
fn place_beside(
    cloud: &TakenRoot,
    source: &Path,
    to: &Path,
    name: &OsStr,
    day: &str,
) -> io::Result<PathBuf> {
    for attempt in 1..=constants::provider::CLOUD_TRASH_PLACE_ATTEMPTS {
        let target = to.join(restored_name(name, day, attempt));
        match rename_to_a_free_name(cloud, source, &target) {
            Ok(()) => return Ok(target),
            // Taken, or claimed by another device at this moment.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::ResourceBusy
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("no free name is left next to its path"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record of the profile reaches its entry in the folder of any
    /// install, and no place outside the entries of its profile.
    #[test]
    fn a_place_is_an_entry_of_the_profile_in_the_folder_of_any_install() {
        let root = Path::new("/cloud");
        let area = ComparingArea::of_install("device-a", true, "default");
        let comparing = ComparingArea::area(root);
        let own = area.folder(root).join("run-0");
        let earlier_id = comparing
            .join("0123456789abcdef")
            .join("default")
            .join("run-1");
        for (entry, inside) in [(&own, "a.txt"), (&earlier_id, "docs/b.txt")] {
            assert_eq!(
                area.entry_of(root, &entry.join(inside)),
                Some((entry.clone(), PathBuf::from(inside)))
            );
        }
        assert_eq!(
            area.entry_of(root, &own),
            Some((own.clone(), PathBuf::new()))
        );
        for place in [
            comparing
                .join("0123456789abcdef")
                .join("other")
                .join("run-1")
                .join("a.txt"),
            own.join("..").join("run-9").join("a.txt"),
            comparing.join("0123456789abcdef").join("default"),
            cloud_trash_root(root).join("2026-12-07").join("a.txt"),
        ] {
            assert_eq!(area.entry_of(root, &place), None, "{}", place.display());
        }
    }
}
