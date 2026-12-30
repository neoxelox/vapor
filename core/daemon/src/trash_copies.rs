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

use vapor_platform::read_only_copy::{self, Content};
use vapor_platform::volume_space::{VolumeSpace, VolumeSpaceReading};
use vapor_shared::constants;

use crate::logging;
use crate::trash::mark_of;

#[derive(Clone, Debug)]
pub struct TrashCopies {
    folder: PathBuf,
}

/// A copy, by the name of its folder: the item, when the copy was made, and
/// what the file held then.
#[derive(Debug)]
struct Kept {
    key: String,
    made: SystemTime,
    was: Content,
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
    /// The name is the one that the item had before it went to the trash. A
    /// second look at an item gets the copy that is there. The copies of the
    /// day before go first.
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
            // A link there leads to a folder that is none of Vapor.
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists || !self.is_there() => {
                return Err(error.into());
            }
            _ => {}
        }
        let key = key_of(of);
        let before = self
            .kept()
            .filter(|kept| kept.key == key)
            .find_map(|kept| read_only_copy::made_before(file, &kept.folder, name));
        if let Some(copy) = before {
            return Ok(copy);
        }
        let was = Content::of(&std::fs::symlink_metadata(file)?);
        let size = was.size;
        let missing = || missing_for(size, space.reading(&self.folder).ok()?);
        let moment = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let folder = self
            .folder
            .join(format!("{key}-{moment}-{}-{size}", was.modified_ms));
        let has_room = || match missing() {
            Some(_) => Err(io::ErrorKind::StorageFull.into()),
            None => Ok(()),
        };
        read_only_copy::make(file, &folder, name, has_room).map_err(|error| match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
                CopyRefusal::NoRoom(missing().unwrap_or(size))
            }
            _ => CopyRefusal::Failed(error),
        })
    }

    /// The folder is there, and it is no link.
    fn is_there(&self) -> bool {
        std::fs::symlink_metadata(&self.folder).is_ok_and(|found| found.is_dir())
    }

    /// The copies that are there. A folder with a name that is none of Vapor is
    /// none, and nothing removes it.
    fn kept(&self) -> impl Iterator<Item = Kept> + use<> {
        let listed = self.is_there().then(|| std::fs::read_dir(&self.folder));
        listed
            .into_iter()
            .flatten()
            .flatten()
            .flatten()
            .filter_map(|entry| Kept::read(&entry.path()))
    }

    /// The item left the trash.
    pub fn remove_of(&self, of: CopyOf<'_>) {
        let key = key_of(of);
        self.remove_where(|kept| kept.key == key);
    }

    pub fn remove_all(&self) {
        self.remove_where(|_| true);
        if !self.is_there() {
            return;
        }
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
        self.remove_where(|kept| now.duration_since(kept.made).is_ok_and(|age| age > day));
    }

    /// Removes the copies that `goes` names. One with an edit stays: somebody
    /// forced it into the copy, and it is nowhere else.
    fn remove_where(&self, goes: impl Fn(&Kept) -> bool) {
        for kept in self.kept().filter(goes) {
            match read_only_copy::remove(&kept.folder, kept.was) {
                Ok(true) => {}
                Ok(false) => {
                    logging::debug("Kept a copy of a file of the trash that was edited", &[])
                }
                // Another process was faster.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => logging::warning(
                    "A copy of a file of the trash could not be removed; it is tried again later",
                    &[("error", error.kind().to_string())],
                ),
            }
        }
    }
}

impl Kept {
    fn read(folder: &Path) -> Option<Self> {
        let mut parts = folder.file_name()?.to_str()?.split('-');
        let key = parts.next()?;
        let is_key = key.len() == 16 && key.bytes().all(|byte| byte.is_ascii_hexdigit());
        let mut number = || parts.next()?.parse::<u64>().ok();
        let (moment, modified_ms, size) = (number()?, number()?, number()?);
        (is_key && parts.next().is_none()).then(|| Self {
            key: key.to_string(),
            made: SystemTime::UNIX_EPOCH + Duration::from_millis(moment),
            was: Content { size, modified_ms },
            folder: folder.to_path_buf(),
        })
    }
}

fn key_of(of: CopyOf<'_>) -> String {
    // macOS changes the form of the accents in an argument.
    let id = vapor_shared::paths::compose_name(of.id);
    let parts = [of.profile_id, of.place, &id];
    // The order counts: a mark sorts its keys.
    mark_of(vec![parts.join("\0").into_bytes()])
}

/// The bytes that a copy of `size` bytes would take too many: a volume keeps
/// the room that a download leaves on it too.
fn missing_for(size: u64, room: VolumeSpaceReading) -> Option<u64> {
    let needed = size.saturating_add(crate::device_room::reserve_for(room.capacity_bytes));
    needed
        .checked_sub(room.available_bytes)
        .filter(|missing| *missing > 0)
}

/// Whether a person may open a copy of the item `stored`, which had the name
/// `name`: a document. A folder, a link, an alias, and what can be started when
/// somebody opens it are none. Vapor shows them in their place.
pub fn is_a_document(stored: &Path, name: &OsStr) -> bool {
    let Ok(found) = std::fs::symlink_metadata(stored) else {
        return false;
    };
    let starts = match Path::new(name).extension() {
        Some(extension) => constants::trash::PROGRAM_EXTENSIONS
            .iter()
            .any(|program| extension.eq_ignore_ascii_case(program)),
        None => read_only_copy::has_the_right_to_run(&found),
    };
    found.is_file() && !starts && !read_only_copy::is_an_alias(stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_platform::volume_space::InMemoryVolumeSpace;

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
        std::fs::write(&fixture.file, b"the next one").expect("write");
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
    fn a_document_is_no_folder_no_link_and_nothing_that_starts() {
        let fixture = Fixture::new();
        let is_a_document = |name: &str| is_a_document(&fixture.file, OsStr::new(name));
        for name in [
            "setup.EXE",
            "Backup.command",
            "a.b.sh",
            "Notes.app",
            "x.inetloc",
        ] {
            assert!(!is_a_document(name), "{name}");
        }
        for name in ["photo.jpg", "sh", ".sh", "plan.shell.txt", "exe"] {
            assert!(is_a_document(name), "{name}");
        }
        let folder = fixture.temp.path();
        assert!(!super::is_a_document(folder, OsStr::new("photos")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let link = folder.join("link");
            std::os::unix::fs::symlink(&fixture.file, &link).expect("link");
            assert!(!super::is_a_document(&link, OsStr::new("photo.jpg")));
            // A script has no end in its name. A disk of a camera gives each
            // file the right to run, so a name with an end says more.
            let rights = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&fixture.file, rights).expect("mode");
            assert!(!is_a_document("backup"));
            assert!(is_a_document("photo.jpg"));
        }
    }

    #[test]
    fn a_copy_leaves_the_room_that_a_download_leaves() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let room = |available_bytes| VolumeSpaceReading {
            available_bytes,
            capacity_bytes: 500 * GIB,
        };
        let reserve = crate::device_room::reserve_for(500 * GIB);
        assert!(reserve > 0);
        assert_eq!(missing_for(40 * GIB, room(40 * GIB + reserve)), None);
        assert_eq!(missing_for(40 * GIB, room(40 * GIB)), Some(reserve));
        assert_eq!(missing_for(u64::MAX, room(0)), Some(u64::MAX));
    }

    #[test]
    fn a_second_look_gets_the_copy_that_is_there_and_an_edit_of_the_item_a_new_one() {
        let fixture = Fixture::new();
        let first = fixture.copy(PLAN, at(1));
        assert_eq!(fixture.copy(PLAN, at(2)), first);
        std::fs::write(&fixture.file, b"another text").expect("write");
        let next = fixture.copy(PLAN, at(3));
        assert_ne!(next, first);
        assert_eq!(std::fs::read(&next).expect("read"), b"another text");
    }

    #[test]
    fn the_two_forms_of_an_accent_name_one_item() {
        let fixture = Fixture::new();
        let composed = CopyOf {
            id: "2026-12-06/caf\u{e9}.txt",
            ..PLAN
        };
        let copy = fixture.copy(composed, at(1));
        fixture.copies.remove_of(CopyOf {
            id: "2026-12-06/cafe\u{301}.txt",
            ..PLAN
        });
        assert!(!copy.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_among_the_copies_leads_to_no_change_of_a_file() {
        let fixture = Fixture::new();
        let copy = fixture.copy(PLAN, at(1));
        let (of_the_copy, folder) = (
            copy.parent().expect("its folder"),
            copy.ancestors().nth(2).expect("the folder"),
        );
        // A folder of a person that looks like one of a copy.
        let elsewhere = fixture.temp.path().join("elsewhere");
        let mine = elsewhere.join(of_the_copy.file_name().expect("a name"));
        std::fs::create_dir_all(&mine).expect("folder");
        let file = mine.join("a.txt");
        std::fs::write(&file, b"x").expect("write");
        let rights = || std::fs::metadata(&file).expect("mode").permissions();
        let before = rights();
        let name = format!("{}-7-7-1", key_of(PLAN));
        std::os::unix::fs::symlink(&mine, folder.join(name)).expect("link");
        fixture.copies.remove_all();
        assert!(!copy.exists());
        assert_eq!(rights(), before);
        assert_eq!(std::fs::read(&file).expect("read"), b"x");

        // The folder of the copies itself is a link: nothing goes in or out.
        let other = tempfile::TempDir::new().expect("temp");
        std::os::unix::fs::symlink(&elsewhere, other.path().join("trash-copies")).expect("link");
        let copies = TrashCopies::in_directory(other.path());
        let made = copies.make(PLAN, &fixture.file, OsStr::new("a"), &room(u64::MAX), at(1));
        assert!(matches!(made, Err(CopyRefusal::Failed(_))));
        copies.remove_all();
        assert_eq!(std::fs::read(&file).expect("read"), b"x");
        assert_eq!(std::fs::read_dir(&elsewhere).expect("list").count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_that_was_forced_into_a_copy_stays_and_the_next_look_gets_a_new_copy() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new();
        let copy = fixture.copy(PLAN, at(1));
        let set = |mode| {
            let rights = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&copy, rights).expect("mode");
        };
        set(0o600);
        std::fs::write(&copy, b"an edit").expect("write");
        set(0o400);
        let next = fixture.copy(PLAN, at(2));
        assert_ne!(next, copy);
        fixture.copies.remove_all();
        assert!(!next.exists());
        assert_eq!(std::fs::read(&copy).expect("read"), b"an edit");
    }
}
