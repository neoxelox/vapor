//! The root identity marker: a hidden `.vapor-root` file written once
//! into a sync root when a profile adopts it. Its id is what the
//! profile records and checks at every start, so a folder that merely
//! has the same path (a fresh mount, a re-created folder, another
//! profile's root) is told apart from the one the sync index
//! describes. The local root and a filesystem-backed cloud root carry
//! the same marker; Drive-style backends use their folder id instead.
//! Design: `docs/architecture/data-flow.md` §Root identity.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use vapor_platform::fs_ops;
use vapor_shared::constants;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RootMarker {
    pub root_id: String,
    pub created_at_ms: u64,
    /// The device that adopted the root; informational.
    pub created_by: String,
}

pub fn marker_path(root: &Path) -> PathBuf {
    root.join(constants::provider::ROOT_MARKER_FILE_NAME)
}

/// The marker in `root`, `Ok(None)` when there is none or it is
/// unreadable as a marker. A foreign file of that name is not an
/// identity, and neither is a marker with an empty id: any folder with
/// no marker would pass for its root.
pub fn read_marker(root: &Path) -> io::Result<Option<RootMarker>> {
    match std::fs::read(marker_path(root)) {
        Ok(bytes) => Ok(marker_in(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The marker that the content of a marker file holds, as [`read_marker`]
/// takes it.
pub(crate) fn marker_in(bytes: &[u8]) -> Option<RootMarker> {
    serde_json::from_slice::<RootMarker>(bytes)
        .ok()
        .filter(|marker| !marker.root_id.is_empty())
}

/// How the disk of a sync root takes names. `None` for what the disk did
/// not say, which says nothing about the disk. A copy of the root on a disk
/// that takes names in another way can hold one file of two, and what the
/// engine knows of the root is not true for it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiskNames {
    /// Whether it takes two names that differ in capitals for one.
    pub joins_capitals: Option<bool>,
    /// The type of its file system. Two disks that both join capitals can
    /// differ in rarer names: `Maße` and `Masse` are two on exFAT and one
    /// on APFS.
    pub file_system: Option<String>,
    /// Whether "nothing has that name" is no proof there: a network share. A
    /// Mac can say it from its memory for a minute and more of a file that it
    /// finds before and after. So a share that joined capitals one time still
    /// joins them when it seems to keep them apart, until the server says it
    /// too ([`Self::with_the_word_of_the_server`]). No note holds this.
    pub can_miss_a_name: bool,
}

impl DiskNames {
    /// Asks the disk of `root`, about the root marker: a disk that left
    /// has none. Reads no content. It finds that file under other capitals,
    /// or it finds nothing there.
    pub fn of(root: &Path) -> Self {
        Self::at_a_look(root).with_an_open(|name| std::fs::File::open(root.join(name)))
    }

    /// Has the server say that a share keeps capitals apart that joined them
    /// `before`: a copy of the folder can be on another share of the same type.
    /// That answer ends the state in which it is asked, because the note says
    /// the same then. With another answer, or none, the share still joins
    /// them. `ask` is [`the_server_joins_capitals`].
    pub fn with_the_word_of_the_server(
        mut self,
        before: &Self,
        ask: impl FnOnce() -> io::Result<bool>,
    ) -> Self {
        if self.can_miss_a_name
            && self.joins_capitals == Some(false)
            && before.joins_capitals == Some(true)
        {
            self.can_miss_a_name = !matches!(ask(), Ok(false));
        }
        self
    }

    /// [`Self::of`] with no open of a file. On a share it can say of one that
    /// joins capitals that it keeps them apart ([`Self::can_miss_a_name`]).
    pub fn at_a_look(root: &Path) -> Self {
        let marker = marker_path(root);
        let in_capitals = root.join(constants::provider::ROOT_MARKER_IN_CAPITALS);
        let joins_capitals = joins_capitals(&marker, &in_capitals);
        let volume = fs_ops::volume_at(&marker);
        Self {
            joins_capitals,
            file_system: volume.kind.ok().flatten(),
            can_miss_a_name: volume.is_shared && joins_capitals == Some(false),
        }
    }

    /// Asks a share again that seems to keep capitals apart. An open found
    /// the file on SMB each time that a look by its name was wrong. The
    /// provider asks with an open too: two ways to ask that disagree would
    /// take the root for lost again and again. `open` opens a name in the
    /// root.
    fn with_an_open(mut self, open: impl Fn(&str) -> io::Result<std::fs::File>) -> Self {
        if self.can_miss_a_name && self.joins_capitals == Some(false) {
            let in_capitals = open(constants::provider::ROOT_MARKER_IN_CAPITALS);
            // The share can leave between the two. So the marker comes last.
            self.joins_capitals = open(constants::provider::ROOT_MARKER_FILE_NAME)
                .and_then(|marker| match in_capitals {
                    Ok(found) => Ok(is_one_file(&found.metadata()?, &marker.metadata()?)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                })
                .ok();
        }
        self
    }

    /// The names in the state value `text`: the word about capitals, a space,
    /// and the type of the file system as the host spells it.
    pub fn read(text: &str) -> Self {
        let (capitals, file_system) = text.split_once(' ').unwrap_or((text, ""));
        let is_said = !["", constants::state::NAMES_NOT_SAID].contains(&file_system);
        Self {
            joins_capitals: match capitals {
                constants::state::NAMES_JOINED => Some(true),
                constants::state::NAMES_APART => Some(false),
                _ => None,
            },
            file_system: is_said.then(|| file_system.to_string()),
            can_miss_a_name: false,
        }
    }

    pub fn text(&self) -> String {
        let not_said = constants::state::NAMES_NOT_SAID;
        let capitals = match self.joins_capitals {
            Some(true) => constants::state::NAMES_JOINED,
            Some(false) => constants::state::NAMES_APART,
            None => not_said,
        };
        let file_system = self.file_system.as_deref().unwrap_or(not_said);
        format!("{capitals} {file_system}")
    }

    /// Whether `now` is another answer than this one. What one of the two
    /// did not say is no difference.
    pub fn differs_from(&self, now: &Self) -> bool {
        let capitals = self.joins_capitals.zip(now.capitals_after(self));
        let file_systems = self.file_system.as_ref().zip(now.file_system.as_ref());
        capitals.is_some_and(|(before, now)| before != now)
            || file_systems.is_some_and(|(before, now)| before != now)
    }

    /// These names, with what they do not say from `before`.
    pub fn or(self, before: Self) -> Self {
        Self {
            joins_capitals: self.capitals_after(&before),
            file_system: self.file_system.or(before.file_system),
            can_miss_a_name: self.can_miss_a_name,
        }
    }

    /// What these names say about capitals to one who knows `before`.
    fn capitals_after(&self, before: &Self) -> Option<bool> {
        match self.joins_capitals {
            Some(false) if self.can_miss_a_name => before.joins_capitals.or(Some(false)),
            None => before.joins_capitals,
            said => said,
        }
    }
}

/// Asks the server of a share whether the root marker has its name in capitals
/// too. A root with no marker is an error: the share left, and an empty folder
/// is in its place. A disk that does not know the question (FUSE) says it with
/// an open.
pub fn the_server_joins_capitals(root: &Path) -> io::Result<bool> {
    let folder = fs_ops::OpenFolder::open(root)?;
    let mut asked = fs_ops::Asked::default();
    let mut look = |name: &str| match folder.look_at(Path::new(name), &mut asked) {
        Err(error) if fs_ops::volume_knows_no_question(&error) => {
            folder.open_file(Path::new(name))?.metadata()
        }
        looked => looked.map(|(_, metadata)| metadata),
    };
    let in_capitals = look(constants::provider::ROOT_MARKER_IN_CAPITALS);
    let marker = look(constants::provider::ROOT_MARKER_FILE_NAME)?;
    match in_capitals {
        Ok(found) => Ok(is_one_file(&found, &marker)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether the names `marker` and `in_capitals` lead to one file. Another file
/// under the second name says that the disk keeps the two apart.
fn joins_capitals(marker: &Path, in_capitals: &Path) -> Option<bool> {
    let there = std::fs::symlink_metadata(marker).ok()?;
    let joins = match std::fs::symlink_metadata(in_capitals) {
        Ok(found) => is_one_file(&found, &there),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(_) => return None,
    };
    // The disk can leave between two looks.
    let still_there = || std::fs::symlink_metadata(marker).ok();
    (joins || is_one_file(&still_there()?, &there)).then_some(joins)
}

/// Whether two looks at a marker found one file. A mount can give one file
/// another number under each spelling of its name (`sshfs`, a share that hides
/// the numbers of its server), so the size and the time say it too. They are
/// all there is where the system gives no number (Windows).
pub(crate) fn is_one_file(one: &std::fs::Metadata, other: &std::fs::Metadata) -> bool {
    let number = fs_ops::node_of_metadata(one);
    (number.is_some() && number == fs_ops::node_of_metadata(other))
        || (one.len() == other.len() && one.modified().ok() == other.modified().ok())
}

fn marker_with_id(root_id: String, created_by: &str, now: SystemTime) -> RootMarker {
    RootMarker {
        root_id,
        created_at_ms: now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        created_by: created_by.to_string(),
    }
}

/// The name of the file that holds the marker with the id `root_id`
/// before the marker gets its name. The name holds the id: two adopters
/// of one root, in one process or on two devices, never share it.
pub fn staging_name(root_id: &str) -> String {
    format!("{}root-{root_id}", constants::provider::TEMP_FILE_PREFIX)
}

/// Writes the whole marker to a file of its own under the internal
/// temp prefix ([`staging_name`]).
fn stage_marker(root: &Path, marker: &RootMarker) -> io::Result<PathBuf> {
    let bytes = serde_json::to_vec_pretty(marker).map_err(io::Error::other)?;
    let staging = root.join(staging_name(&marker.root_id));
    // On disk before it gets its name: the profile records the id, and
    // a marker that a power loss left empty would read as another
    // folder at the next start.
    let written = std::fs::File::create(&staging).and_then(|mut file| {
        file.write_all(&bytes)?;
        file.sync_all()
    });
    if let Err(error) = written {
        // A full drive leaves the folder as it was.
        let _ = std::fs::remove_file(&staging);
        return Err(error);
    }
    Ok(staging)
}

/// Writes a fresh marker into `root` (which must exist) and returns it.
/// It takes the place of a marker that is there. Atomic: staged under
/// the internal temp prefix, then renamed.
pub fn write_marker(root: &Path, created_by: &str, now: SystemTime) -> io::Result<RootMarker> {
    let marker = marker_with_id(new_root_id(now), created_by, now);
    let staging = stage_marker(root, &marker)?;
    std::fs::rename(&staging, marker_path(root))?;
    Ok(marker)
}

/// Reads the marker or writes one: the adoption step.
///
/// Two adopters can find no marker at the same moment: two profiles of
/// one daemon on one cloud folder, or two devices on a shared one. The
/// first marker stays and both get its id. With a marker for each, the
/// one whose marker was replaced would find another identity at its
/// next check and take the root for a folder that was replaced.
pub fn adopt(root: &Path, created_by: &str, now: SystemTime) -> io::Result<RootMarker> {
    adopt_with_id(root, new_root_id(now), created_by, now)
}

/// [`adopt`], with `root_id` as the id of a marker that it writes. The
/// caller records the id before the marker is written, so a folder
/// with it is known as one that the caller made.
pub fn adopt_with_id(
    root: &Path,
    root_id: String,
    created_by: &str,
    now: SystemTime,
) -> io::Result<RootMarker> {
    if let Some(marker) = read_marker(root)? {
        return Ok(marker);
    }
    let marker = marker_with_id(root_id, created_by, now);
    if std::fs::File::open(root).is_ok_and(|root| fs_ops::is_on_a_shared_volume(&root)) {
        return adopt_on_a_share(root, marker, &UNFINISHED);
    }
    let staging = stage_marker(root, &marker)?;
    let target = marker_path(root);
    // A hard link fails when the name is taken, and what it publishes
    // is the whole file.
    if std::fs::hard_link(&staging, &target).is_ok() {
        let _ = std::fs::remove_file(&staging);
        return Ok(marker);
    }
    // The name is taken, or the volume has no hard links. A marker that
    // another adopter published in the meantime is the identity of the
    // root.
    match read_marker(root) {
        Ok(Some(first)) => {
            let _ = std::fs::remove_file(&staging);
            Ok(first)
        }
        // A file under the name that is no marker, or a volume with no
        // hard links: the rename takes the name. Of two adopters that
        // reach this step at the same moment the last one wins.
        Ok(None) => {
            std::fs::rename(&staging, &target)?;
            Ok(marker)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&staging);
            Err(error)
        }
    }
}

/// The marker files that hold no marker, by their folder: the bytes that a
/// look found, and when they were seen first.
type Unfinished = Mutex<BTreeMap<PathBuf, (Vec<u8>, Instant)>>;
static UNFINISHED: Unfinished = Mutex::new(BTreeMap::new());

/// How long a marker file may hold no marker before the device that made it
/// counts as stopped.
const LONGEST_WRITE: Duration = Duration::from_secs(60);

/// [`adopt_with_id`] on a network share, where two devices can adopt one new
/// folder at the same moment. SMB has no hard link, and NFS can say that it
/// made one under a taken name. The exclusive create is the one call that
/// both servers answer rightly, so the file is made under its name and gets
/// its content there. The marker that is there after that is the one for
/// both devices.
///
/// The error is [`io::ErrorKind::ResourceBusy`] while the file holds no
/// marker: the other device writes it at this moment. A file that stays so
/// for a minute is replaced.
fn adopt_on_a_share(
    root: &Path,
    marker: RootMarker,
    unfinished: &Unfinished,
) -> io::Result<RootMarker> {
    let target = marker_path(root);
    match std::fs::File::create_new(&target) {
        Ok(mut file) => {
            let written = serde_json::to_vec_pretty(&marker)
                .map_err(io::Error::other)
                .and_then(|bytes| file.write_all(&bytes))
                .and_then(|()| fs_ops::make_durable(&file));
            if let Err(error) = written {
                let _ = std::fs::remove_file(&target);
                return Err(error);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let is_written = || {
        io::Error::new(
            io::ErrorKind::ResourceBusy,
            "another device writes the marker of the cloud folder at this moment",
        )
    };
    let (mut file, _) = fs_ops::OpenFolder::open(root)?
        .look_at_file(Path::new(constants::provider::ROOT_MARKER_FILE_NAME))
        .map_err(|error| match error.kind() {
            io::ErrorKind::WouldBlock => is_written(),
            _ => error,
        })?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    // On SMB nobody can replace the file while it is open here.
    drop(file);
    if let Some(there) = marker_in(&bytes) {
        return Ok(there);
    }
    let since = {
        let mut unfinished = unfinished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match unfinished.get(root) {
            Some((content, since)) if *content == bytes => *since,
            _ => {
                let now = Instant::now();
                unfinished.insert(root.to_path_buf(), (bytes, now));
                now
            }
        }
    };
    if since.elapsed() < LONGEST_WRITE {
        return Err(is_written());
    }
    std::fs::rename(stage_marker(root, &marker)?, &target)?;
    Ok(marker)
}

/// A 128-bit id, hex: a hash of the time, the process, the thread, and
/// a counter. Unique on one machine by construction and wide enough
/// that two machines do not collide in practice.
pub fn new_root_id(now: SystemTime) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let material = format!(
        "{nanos}:{}:{counter}:{:?}",
        std::process::id(),
        std::thread::current().id()
    );
    let digest = crate::filesystem::hash_hex_of_bytes(material.as_bytes());
    digest[..32].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_joins_capitals_when_both_names_lead_to_one_file() {
        let temp = tempfile::TempDir::new().expect("temp");
        adopt(temp.path(), "dev-a", SystemTime::UNIX_EPOCH).expect("adopt");
        let marker = marker_path(temp.path());
        let other = temp.path().join("the other name");
        assert_eq!(joins_capitals(&marker, &marker), Some(true));
        let asked = the_server_joins_capitals(temp.path()).expect("an answer");
        assert_eq!(Some(asked), DiskNames::of(temp.path()).joins_capitals);
        assert_eq!(joins_capitals(&marker, &other), Some(false), "no such name");
        std::fs::write(&other, b"{}").expect("write");
        assert_eq!(joins_capitals(&marker, &other), Some(false), "another file");
        // The marker of another root has the same size.
        std::fs::copy(&marker, &other).expect("copy");
        let time = std::fs::metadata(&marker).and_then(|marker| marker.modified());
        let time = time.expect("time");
        let made_at = |at: SystemTime| {
            let file = std::fs::File::options().write(true).open(&other);
            file.and_then(|file| file.set_modified(at)).expect("time");
        };
        made_at(time - Duration::from_secs(60));
        assert_eq!(joins_capitals(&marker, &other), Some(false), "another time");
        // One file with another number under each name.
        made_at(time);
        assert_eq!(joins_capitals(&marker, &other), Some(true));
        std::fs::remove_file(&marker).expect("remove");
        assert_eq!(joins_capitals(&marker, &other), None, "no marker");
        the_server_joins_capitals(temp.path()).expect_err("no marker");
    }

    /// A look by the name that found nothing on a share is no answer yet. An
    /// open that fails, or a marker that left, is none either.
    #[test]
    fn only_an_open_says_that_a_share_keeps_capitals_apart() {
        let temp = tempfile::TempDir::new().expect("temp");
        let [marker, other] = ["marker", "other"].map(|name| {
            std::fs::write(temp.path().join(name), name).expect("write");
            temp.path().join(name)
        });
        let looked = |joins_capitals, can_miss_a_name| DiskNames {
            joins_capitals: Some(joins_capitals),
            file_system: Some("smbfs".to_string()),
            can_miss_a_name,
        };
        let refused = Err(io::ErrorKind::PermissionDenied);
        let nothing = Err(io::ErrorKind::NotFound);
        for (in_capitals, by_its_own_name, joins) in [
            (Ok(&marker), Ok(&marker), Some(true)),
            (Ok(&other), Ok(&marker), Some(false)),
            (nothing, Ok(&marker), Some(false)),
            (refused, Ok(&marker), None),
            (nothing, nothing, None),
            (nothing, refused, None),
        ] {
            let found = looked(false, true).with_an_open(|name| {
                let is_the_marker = name == constants::provider::ROOT_MARKER_FILE_NAME;
                let there = [in_capitals, by_its_own_name][usize::from(is_the_marker)];
                std::fs::File::open(there.map_err(io::Error::from)?)
            });
            let case = format!("{in_capitals:?}, {by_its_own_name:?}");
            assert_eq!(found.joins_capitals, joins, "{case}");
            assert_eq!(found.file_system.as_deref(), Some("smbfs"), "{case}");
        }
        // A disk of this device, and a share that found the name, are sure.
        for sure in [looked(false, false), looked(true, false)] {
            let found = sure.clone().with_an_open(|name| panic!("opens {name}"));
            assert_eq!(found, sure);
        }
    }

    /// Only a share that joined capitals and seems to keep them apart costs a
    /// question to the server.
    #[test]
    fn only_the_server_says_that_a_share_stopped_to_join_capitals() {
        let names = |joins_capitals, can_miss_a_name| DiskNames {
            joins_capitals,
            file_system: Some("smbfs".to_string()),
            can_miss_a_name,
        };
        let joined = names(Some(true), false);
        let missed = names(Some(false), true);
        for (answer, differs) in [
            (Ok(false), true),
            (Ok(true), false),
            (Err(io::ErrorKind::NotFound), false),
            (Err(io::ErrorKind::TimedOut), false),
        ] {
            let asked = missed
                .clone()
                .with_the_word_of_the_server(&joined, || answer.map_err(io::Error::from));
            assert_eq!(joined.differs_from(&asked), differs, "{answer:?}");
        }
        for (now, before) in [
            (&missed, &names(Some(false), false)),
            (&missed, &DiskNames::default()),
            (&joined, &joined),
            (&names(Some(false), false), &joined),
            (&names(None, true), &joined),
        ] {
            let ask = || panic!("asks for {now:?} after {before:?}");
            assert_eq!(&now.clone().with_the_word_of_the_server(before, ask), now);
        }
    }

    #[test]
    fn adopt_writes_once_and_reads_the_same_id_afterwards() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path();
        assert_eq!(read_marker(root).expect("read"), None);
        let first = adopt(root, "dev-a", SystemTime::UNIX_EPOCH).expect("adopt");
        assert_eq!(first.root_id.len(), 32);
        let again = adopt(root, "dev-b", SystemTime::UNIX_EPOCH).expect("adopt again");
        assert_eq!(again, first, "a second adoption keeps the marker");
        assert!(marker_path(root).is_file());
        assert!(
            !root.read_dir().expect("list").flatten().any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(constants::provider::TEMP_FILE_PREFIX)),
            "no staging file is left behind"
        );
    }

    /// The file of a device that stopped before it wrote its marker, or of
    /// one that writes it at this moment, is not taken for a minute.
    #[test]
    fn on_a_share_the_first_marker_stays_and_an_empty_file_waits() {
        let temp = tempfile::TempDir::new().expect("temp");
        let (root, unfinished) = (temp.path(), Unfinished::default());
        let adopt = |id: &str| {
            let marker = marker_with_id(id.to_string(), id, SystemTime::UNIX_EPOCH);
            adopt_on_a_share(root, marker, &unfinished).map(|marker| marker.root_id)
        };
        assert_eq!(adopt("one").expect("a new folder"), "one");
        assert_eq!(adopt("two").expect("the marker of the first"), "one");

        std::fs::write(marker_path(root), "").expect("no marker yet");
        let error = adopt("two").expect_err("another device writes it");
        assert_eq!(error.kind(), io::ErrorKind::ResourceBusy);
        // Another folder with the same fault does not start the minute again.
        let second = tempfile::TempDir::new().expect("temp");
        std::fs::write(marker_path(second.path()), "").expect("no marker yet");
        let marker = marker_with_id("three".to_string(), "three", SystemTime::UNIX_EPOCH);
        adopt_on_a_share(second.path(), marker, &unfinished).expect_err("a wait of its own");
        for (_, since) in unfinished.lock().expect("look").values_mut() {
            *since = since.checked_sub(LONGEST_WRITE).expect("a minute ago");
        }
        assert_eq!(adopt("two").expect("the device has stopped"), "two");
        assert_eq!(
            read_marker(root).expect("read").expect("one").root_id,
            "two"
        );
    }

    #[test]
    fn adopters_of_one_root_at_the_same_moment_get_one_identity() {
        // Two profiles of one daemon on one cloud folder reach it in
        // the same tick. Each must end with the id the marker holds, or
        // one of them finds "another folder" at its next check.
        for _ in 0..50 {
            let temp = tempfile::TempDir::new().expect("temp");
            let root = temp.path().to_path_buf();
            let gate = std::sync::Arc::new(std::sync::Barrier::new(4));
            let adopters: Vec<_> = (0..4)
                .map(|n| {
                    let (root, gate) = (root.clone(), gate.clone());
                    std::thread::spawn(move || {
                        gate.wait();
                        adopt(&root, &format!("dev-{n}"), SystemTime::UNIX_EPOCH)
                            .expect("adopt")
                            .root_id
                    })
                })
                .collect();
            let ids: Vec<String> = adopters
                .into_iter()
                .map(|adopter| adopter.join().expect("thread"))
                .collect();
            let on_disk = read_marker(&root).expect("read").expect("a marker").root_id;
            assert!(
                ids.iter().all(|id| id == &on_disk),
                "every adopter holds the id of the marker: {ids:?} against {on_disk}"
            );
            assert_eq!(
                root.read_dir().expect("list").count(),
                1,
                "no staging file is left behind"
            );
        }
    }

    #[test]
    fn adoption_takes_the_place_of_a_foreign_file_under_the_marker_name() {
        let temp = tempfile::TempDir::new().expect("temp");
        std::fs::write(marker_path(temp.path()), b"not json").expect("seed");
        let marker = adopt(temp.path(), "dev", SystemTime::UNIX_EPOCH).expect("adopt");
        assert_eq!(read_marker(temp.path()).expect("read"), Some(marker));
    }

    #[test]
    fn a_marker_with_an_empty_id_is_no_identity_and_adoption_replaces_it() {
        let temp = tempfile::TempDir::new().expect("temp");
        std::fs::write(
            marker_path(temp.path()),
            br#"{"rootId":"","createdAtMs":0,"createdBy":"x"}"#,
        )
        .expect("seed");
        assert_eq!(read_marker(temp.path()).expect("read"), None);
        let marker = adopt(temp.path(), "dev", SystemTime::UNIX_EPOCH).expect("adopt");
        assert_eq!(marker.root_id.len(), 32);
        assert_eq!(read_marker(temp.path()).expect("read"), Some(marker));
    }

    #[test]
    fn a_foreign_file_under_the_marker_name_is_not_an_identity() {
        let temp = tempfile::TempDir::new().expect("temp");
        std::fs::write(marker_path(temp.path()), b"not json").expect("seed");
        assert_eq!(read_marker(temp.path()).expect("read"), None);
    }

    #[test]
    fn two_markers_written_back_to_back_differ() {
        let temp = tempfile::TempDir::new().expect("temp");
        let a = write_marker(temp.path(), "dev", SystemTime::UNIX_EPOCH).expect("a");
        let b = write_marker(temp.path(), "dev", SystemTime::UNIX_EPOCH).expect("b");
        assert_ne!(a.root_id, b.root_id);
    }
}
