//! Copies of files of the trash, for a person who opens one. The file in the
//! trash is what a restore brings back, so no other program gets that file.
//!
//! A copy can only be read ([`vapor_platform::read_only_copy`]). Nothing in
//! Vapor reads one again, so each copy can go at any moment. It goes when its
//! item leaves the trash, with the oldest of them after a day, and at each
//! start and end of the daemon: a copy never outlives a file that a person
//! deleted for good.
//!
//! The copies lie in the runtime directory. No sync root holds that directory,
//! unless it has the name that never syncs.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_platform::read_only_copy;
use vapor_platform::volume_space::VolumeSpace;
use vapor_shared::constants;

use crate::logging;
use crate::trash::mark_of;

pub struct TrashCopies {
    folder: PathBuf,
}

/// An item of a trash: the profile, the place (`device` or `cloud`), and the
/// id of the item there.
#[derive(Clone, Copy, Debug)]
pub struct CopyOf<'a> {
    pub profile_id: &'a str,
    pub place: &'a str,
    pub id: &'a str,
}

#[derive(Debug)]
pub enum CopyRefusal {
    /// The volume of the copies has too little room, by so many bytes.
    NoRoom(u64),
    Failed(io::Error),
}

impl From<io::Error> for CopyRefusal {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

impl TrashCopies {
    pub fn in_the_runtime_directory() -> Self {
        Self::in_directory(&vapor_shared::runtime_paths::vapor_directory())
    }

    pub fn in_directory(runtime_directory: &Path) -> Self {
        Self {
            folder: runtime_directory.join(constants::runtime::TRASH_COPIES_DIRECTORY_NAME),
        }
    }

    /// The copies next to `trash_root`, the folder with one trash for each
    /// profile.
    pub fn next_to(trash_root: &Path) -> Option<Self> {
        trash_root.parent().map(Self::in_directory)
    }

    /// Copies `file`, which is the item `of`, and returns the path of the copy.
    /// The name is the one that the item had before it went to the trash. The
    /// copies of the day before go first.
    pub fn make(
        &self,
        of: CopyOf<'_>,
        file: &Path,
        name: &OsStr,
        space: &dyn VolumeSpace,
        now: SystemTime,
    ) -> Result<PathBuf, CopyRefusal> {
        self.remove_old(now);
        match read_only_copy::make_private_folder(&self.folder) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error.into()),
            _ => {}
        }
        let size = std::fs::symlink_metadata(file)?.len();
        let missing = || {
            let room = space.reading(&self.folder).ok()?;
            size.checked_sub(room.available_bytes)
                .filter(|missing| *missing > 0)
        };
        // On its own volume the copy can share the blocks of the file, so only
        // the copy itself tells whether there is room.
        if !vapor_platform::fs_ops::same_volume(file, &self.folder).unwrap_or(false)
            && let Some(missing) = missing()
        {
            return Err(CopyRefusal::NoRoom(missing));
        }
        let moment = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let folder = self.folder.join(format!("{}-{moment}", key_of(of)));
        read_only_copy::make(file, &folder, name).map_err(|error| match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
                CopyRefusal::NoRoom(missing().unwrap_or(size))
            }
            _ => CopyRefusal::Failed(error),
        })
    }

    /// The item left the trash.
    pub fn remove_of(&self, of: CopyOf<'_>) {
        let key = key_of(of);
        self.remove_where(|name, _| name.starts_with(&key));
    }

    pub fn remove_all(&self) {
        self.remove_where(|_, _| true);
        match vapor_platform::fs_ops::remove_empty_folder(&self.folder) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => logging::debug(
                "Kept the folder for copies of the trash",
                &[("error", error.to_string())],
            ),
            _ => {}
        }
    }

    pub fn remove_old(&self, now: SystemTime) {
        let day = Duration::from_secs(constants::trash::COPY_SECONDS);
        self.remove_where(|_, made| now.duration_since(made).is_ok_and(|age| age > day));
    }

    /// Removes the copies that `goes` names by the name of their folder and by
    /// the time that is in it.
    fn remove_where(&self, goes: impl Fn(&str, SystemTime) -> bool) {
        for entry in std::fs::read_dir(&self.folder)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name();
            let Some(made) = name.to_str().and_then(made_at) else {
                continue;
            };
            if goes(name.to_str().unwrap_or_default(), made)
                && let Err(error) = read_only_copy::remove(&entry.path())
            {
                logging::warning(
                    "A copy of a file of the trash could not be removed; it is tried again later",
                    &[("error", error.to_string())],
                );
            }
        }
    }
}

fn key_of(of: CopyOf<'_>) -> String {
    let parts = [of.profile_id, of.place, of.id];
    // The order counts: a mark sorts its keys.
    mark_of(vec![parts.join("\0").into_bytes()])
}

/// When the copy in a folder of this name was made. `None` for a name that is
/// none of Vapor: nothing removes that one.
fn made_at(name: &str) -> Option<SystemTime> {
    let (key, moment) = name.split_once('-')?;
    let is_key = key.len() == 16 && key.bytes().all(|byte| byte.is_ascii_hexdigit());
    let moment: u64 = moment.parse().ok()?;
    is_key.then(|| SystemTime::UNIX_EPOCH + Duration::from_millis(moment))
}

/// Whether a program of the OS can start `name` when a person opens it. Vapor
/// shows such a file and never opens it.
pub fn can_be_started(name: &OsStr) -> bool {
    let extension = Path::new(name).extension().and_then(OsStr::to_str);
    extension.is_some_and(|extension| {
        constants::trash::PROGRAM_EXTENSIONS
            .iter()
            .any(|program| extension.eq_ignore_ascii_case(program))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_platform::volume_space::{InMemoryVolumeSpace, VolumeSpaceReading};

    const PLAN: CopyOf<'static> = CopyOf {
        profile_id: "work",
        place: "device",
        id: "1-0000",
    };

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn room(available_bytes: u64) -> InMemoryVolumeSpace {
        InMemoryVolumeSpace::new(VolumeSpaceReading {
            available_bytes,
            capacity_bytes: u64::MAX,
        })
    }

    struct Fixture {
        temp: tempfile::TempDir,
        copies: TrashCopies,
        file: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp");
            let file = temp.path().join("payload");
            std::fs::write(&file, b"the text").expect("write");
            let copies = TrashCopies::in_directory(temp.path());
            Self { temp, copies, file }
        }

        fn copy(&self, of: CopyOf<'_>, now: SystemTime) -> PathBuf {
            self.copies
                .make(of, &self.file, OsStr::new("plan.txt"), &room(u64::MAX), now)
                .expect("a copy")
        }
    }

    #[test]
    fn a_copy_goes_with_its_item_and_the_others_stay() {
        let fixture = Fixture::new();
        let first = fixture.copy(PLAN, at(1));
        let again = fixture.copy(PLAN, at(2));
        let in_the_cloud = CopyOf {
            place: "cloud",
            ..PLAN
        };
        let other = fixture.copy(in_the_cloud, at(3));
        assert_eq!(std::fs::read(&first).expect("read"), b"the text");
        assert_eq!(first.file_name(), Some(OsStr::new("plan.txt")));

        fixture.copies.remove_of(PLAN);
        assert_eq!(
            (first.exists(), again.exists(), other.exists()),
            (false, false, true)
        );
        fixture.copies.remove_all();
        assert!(!fixture.temp.path().join("trash-copies").exists());
        assert!(fixture.file.exists());
    }

    #[test]
    fn a_copy_stays_for_a_day_and_nothing_of_a_person_goes_with_it() {
        let fixture = Fixture::new();
        let copy = fixture.copy(PLAN, at(1_000));
        let mine = copy.ancestors().nth(2).expect("the folder").join("mine");
        std::fs::create_dir(&mine).expect("a folder of a person");
        fixture.copies.remove_old(at(1_000 + 86_400));
        assert!(copy.exists());
        fixture.copies.remove_old(at(1_002 + 86_400));
        assert!(!copy.exists());
        fixture.copies.remove_all();
        assert!(mine.exists());
    }

    #[test]
    fn a_clock_that_went_back_takes_no_copy() {
        let fixture = Fixture::new();
        let copy = fixture.copy(PLAN, at(1_000_000));
        fixture.copies.remove_old(at(1));
        assert!(copy.exists());
    }

    #[test]
    fn the_file_of_the_trash_is_the_one_that_no_program_got() {
        let fixture = Fixture::new();
        let copy = fixture.copy(PLAN, at(1));
        assert!(std::fs::write(&copy, b"an edit").is_err());
        assert_eq!(std::fs::read(&fixture.file).expect("read"), b"the text");
    }

    #[test]
    fn a_program_is_known_by_its_name() {
        for name in ["setup.EXE", "Backup.command", "a.b.sh", "Notes.app"] {
            assert!(can_be_started(OsStr::new(name)), "{name}");
        }
        for name in ["photo.jpg", "sh", ".sh", "plan.shell.txt", "exe"] {
            assert!(!can_be_started(OsStr::new(name)), "{name}");
        }
    }
}
