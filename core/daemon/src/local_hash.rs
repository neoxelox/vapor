//! Content checks of local files, read off the tick thread.
//!
//! The tick thread sometimes has to know whether a local file holds the
//! bytes the sync index recorded: before a cloud deletion removes the
//! file, when a download displaces it, and when a walk finds a file a
//! crash left set aside. Only a worker reads the file. The tick thread
//! uses the answer while the file still has the size, the modification
//! time, the number, and the time of the last change the worker saw,
//! which is the trust the quick check gives everywhere else. With no such answer the file counts as
//! changed, the side that keeps data.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use vapor_providers::HashAlgorithm;
use vapor_shared::constants;

use crate::local_version::LocalVersion;
use crate::state_db::SyncIndexEntry;

/// The size and the modification time of a regular file.
type FileState = (u64, SystemTime);

fn file_state(path: &Path) -> Option<FileState> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some((metadata.len(), metadata.modified().ok()?))
}

/// The size and the version of a regular file that is in `local_root` with no
/// link on the way to it, to compare with a row.
pub(crate) fn version_in(local_root: Option<&Path>, path: &Path) -> Option<(u64, LocalVersion)> {
    let metadata = crate::executor::entry_here(local_root, path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some((metadata.len(), LocalVersion::of(&metadata)?))
}

#[cfg(test)]
thread_local! {
    static CONTENT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Marks a read of file content on the calling thread. Every place in
/// the daemon that hashes a local file calls it, so a test that drives
/// the tick loop over worker threads can assert that the tick thread
/// read nothing.
pub(crate) fn note_content_read() {
    #[cfg(test)]
    CONTENT_READS.with(|reads| reads.set(reads.get() + 1));
}

/// File content reads the calling thread made since it started.
#[cfg(test)]
pub(crate) fn content_reads_on_this_thread() -> usize {
    CONTENT_READS.with(std::cell::Cell::get)
}

/// The hash of a local file, with the size and the version that the file
/// had when it was read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LocalFileHash {
    size_bytes: u64,
    version: LocalVersion,
    content_hash: String,
}

impl LocalFileHash {
    /// The hash, when the file still has the size and the version it was
    /// read with. Another file with its size and its time is not that file.
    pub fn of_file_with(&self, size_bytes: u64, version: Option<LocalVersion>) -> Option<&str> {
        (self.size_bytes == size_bytes && Some(self.version) == version)
            .then_some(self.content_hash.as_str())
    }

    /// The file is the version of `row`, so nobody has to read it.
    pub fn of_a_row(row: &SyncIndexEntry, size_bytes: u64, version: LocalVersion) -> Option<Self> {
        (row.is_the_version(size_bytes, Some(version))).then(|| Self {
            size_bytes,
            version,
            content_hash: row.content_hash.clone(),
        })
    }

    /// Whether the file held `content` when it was read.
    pub fn was(&self, content: &str) -> bool {
        self.content_hash == content
    }
}

/// Reads one regular file of at most one hash step. `None` when the
/// file is larger, cannot be read, or changed while it was read.
fn hash_small_file(path: &Path, algorithm: HashAlgorithm) -> Option<LocalFileHash> {
    let (size_bytes, version) = version_in(None, path)?;
    if size_bytes > constants::engine::HASH_STAGE_STEP_BYTES {
        return None;
    }
    note_content_read();
    vapor_platform::fs_ops::wait_for_the_next_change_time(&fs::File::open(path).ok()?);
    let content_hash = vapor_providers::filesystem::hash_hex_of_file_with(path, algorithm).ok()?;
    (file_state(path)? == (size_bytes, version.modified_at)).then_some(LocalFileHash {
        size_bytes,
        version,
        content_hash,
    })
}

/// Reads one regular file of any size, a hash step at a time. `may_read` is
/// asked before each step, and a read that has to stop begins again later.
/// `None` when the file cannot be read or changed while it was read.
pub(crate) fn hash_in_steps(
    path: &Path,
    algorithm: HashAlgorithm,
    may_read: &dyn Fn() -> bool,
) -> Result<Option<LocalFileHash>, HashingOnHold> {
    let Some((size_bytes, version)) = version_in(None, path) else {
        return Ok(None);
    };
    let Ok(mut hasher) = crate::executor::StreamingFileHash::open(path, algorithm) else {
        return Ok(None);
    };
    let content_hash = loop {
        if !may_read() {
            return Err(HashingOnHold);
        }
        match hasher.step(constants::engine::HASH_STAGE_STEP_BYTES) {
            Ok(Some(content_hash)) => break content_hash,
            Ok(None) => {}
            Err(_) => return Ok(None),
        }
    };
    let is_as_it_was = file_state(path) == Some((size_bytes, version.modified_at));
    Ok(is_as_it_was.then_some(LocalFileHash {
        size_bytes,
        version,
        content_hash,
    }))
}

/// A file here that a pair of two names rests on: it has the size and the time
/// of an index row, which another file can have too.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileOfAPair {
    pub path: PathBuf,
    /// The hash of the row.
    pub content_hash: String,
}

impl FileOfAPair {
    /// Whether the file has the content of its row. A file that cannot be read
    /// is not known to have it. `may_read` is asked before each step of a large
    /// file, and `None` says that it ended the read.
    pub fn is_the_synced_one(
        &self,
        algorithm: HashAlgorithm,
        may_read: &dyn Fn() -> bool,
    ) -> Option<bool> {
        let Ok(mut hash) = crate::executor::StreamingFileHash::open(&self.path, algorithm) else {
            return Some(false);
        };
        loop {
            if !may_read() {
                return None;
            }
            match hash.step(constants::engine::HASH_STAGE_STEP_BYTES) {
                Ok(None) => {}
                Ok(Some(found)) => {
                    return Some(found.eq_ignore_ascii_case(&self.content_hash));
                }
                Err(_) => return Some(false),
            }
        }
    }
}

/// What a worker read for one probe, by path.
#[derive(Debug, Default)]
pub(crate) struct LocalHashes {
    hashes: HashMap<PathBuf, LocalFileHash>,
    cut_short: bool,
}

impl LocalHashes {
    /// The reads stopped before every file had its answer, because
    /// hashing went on hold. A file with no answer here is not a file
    /// that changed: the caller asks again later.
    pub fn cut_short(&self) -> bool {
        self.cut_short
    }

    /// The hash of the file at `path`, when a worker read the file that
    /// has this size and version.
    pub fn hash_of(
        &self,
        path: &Path,
        size_bytes: u64,
        version: Option<LocalVersion>,
    ) -> Option<&str> {
        self.hashes.get(path)?.of_file_with(size_bytes, version)
    }
}

/// The synced files a cloud deletion is about to be checked against.
pub(crate) struct TouchedFileCheck {
    /// The folder that syncs. A file behind a link in it is not read:
    /// it is a file of another folder.
    pub local_root: Option<PathBuf>,
    /// The index row of the file, or every row under the folder.
    pub rows: Vec<SyncIndexEntry>,
    /// One more file, which is read in any case and whatever its size: its
    /// content has to stand for the one that goes.
    pub read_whole: Option<PathBuf>,
    pub algorithm: HashAlgorithm,
}

impl TouchedFileCheck {
    /// Reads each file that has the size its row recorded and another
    /// modification time: the one case where only the content says
    /// whether the file changed since the last sync. `may_read` is
    /// asked before each file: a folder can hold many such files, and
    /// the throttle state can put hashing on hold part of the way.
    pub fn run(&self, may_read: &dyn Fn() -> bool) -> LocalHashes {
        let mut hashes = HashMap::new();
        let mut cut_short = false;
        for row in &self.rows {
            let Some((size_bytes, version)) = version_in(self.local_root.as_deref(), &row.path)
            else {
                continue;
            };
            if size_bytes != row.size_bytes || row.is_the_version(size_bytes, Some(version)) {
                continue;
            }
            if !may_read() {
                cut_short = true;
                break;
            }
            if let Some(hash) = hash_small_file(&row.path, self.algorithm) {
                hashes.insert(row.path.clone(), hash);
            }
        }
        if let Some(path) = &self.read_whole
            && version_in(self.local_root.as_deref(), path).is_some()
        {
            match hash_in_steps(path, self.algorithm, may_read) {
                Ok(Some(hash)) => drop(hashes.insert(path.clone(), hash)),
                Ok(None) => {}
                Err(HashingOnHold) => cut_short = true,
            }
        }
        LocalHashes { hashes, cut_short }
    }
}

/// What a worker read next to a payload that came down.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DisplacedRead {
    /// The hash of the file that the download is about to displace, when only the
    /// content can say whether it equals the payload or the bytes last synced.
    pub hash: Option<LocalFileHash>,
    /// A copy that a landing made of the same payload before the daemon ended.
    pub copy: Option<(PathBuf, LocalFileHash)>,
    /// The payload is a ref of git, and `packed-refs` here has another commit for it.
    pub is_packed_here: bool,
    /// The payload is a ref of git, and this commit of it is not here.
    pub lacks_its_commit: Option<String>,
    /// The payload is a file of a git repository that both sides changed.
    pub met: Option<Box<crate::repository_landing::Met>>,
}

/// The local file a download is about to displace.
pub(crate) struct DisplacedFileCheck {
    /// The folder that syncs, as for a [`TouchedFileCheck`].
    pub local_root: Option<PathBuf>,
    pub local_path: PathBuf,
    /// The index row of the path when the download was dispatched.
    pub index: Option<SyncIndexEntry>,
    pub algorithm: HashAlgorithm,
    pub git_ref: Option<ComingRef>,
    pub comes: Option<Box<crate::repository_landing::Comes>>,
}

/// A ref of git that comes down.
#[derive(Clone, Debug)]
pub(crate) struct ComingRef {
    pub git: PathBuf,
    pub name: String,
    pub payload: PathBuf,
}

impl ComingRef {
    /// Whether git keeps another commit for it in `packed-refs` here.
    fn is_packed_with_another(&self) -> bool {
        let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
        let refs = read(&self.git.join("packed-refs"));
        crate::repository_state::a_pack_has_another(&refs, &self.name, &read(&self.payload))
    }

    fn commit(&self) -> Option<String> {
        let payload = std::fs::read_to_string(&self.payload).ok()?;
        let id = payload.trim();
        crate::git_objects::is_an_id(id).then(|| id.to_string())
    }

    /// git fails over a ref to a commit that it does not have.
    fn lacks_its_commit(&self) -> Option<String> {
        let objects = crate::git_objects::Objects::of(&self.git);
        let is_away = |id: &String| !objects.has(id) && !objects.are_at_another_place_too();
        self.commit().filter(is_away)
    }
}

/// Only the content of a file can answer, and the throttle puts
/// hashing on hold: the read did not begin, or did not come to its end.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct HashingOnHold;

impl DisplacedFileCheck {
    /// Reads the file when only its content can say that it equals the
    /// downloaded payload or the bytes last synced: the quick check
    /// does not clear it, and its size is the size of one of the two.
    /// A file of more than one hash step is read only when it has the size
    /// and the time of its row, as one that the user opened: any other one
    /// was edited, or is new. `may_read` is asked before each step.
    pub fn run(
        &self,
        incoming_size_bytes: u64,
        may_read: &dyn Fn() -> bool,
    ) -> Result<Option<LocalFileHash>, HashingOnHold> {
        let Some((size_bytes, version)) = version_in(self.local_root.as_deref(), &self.local_path)
        else {
            return Ok(None);
        };
        let index = self.index.as_ref();
        if index.is_some_and(|index| index.is_the_version(size_bytes, Some(version))) {
            return Ok(None);
        }
        let size_could_match = size_bytes == incoming_size_bytes
            || index.is_some_and(|index| index.size_bytes == size_bytes);
        let is_worth_a_long_read =
            index.is_some_and(|index| index.only_the_content_tells(size_bytes, Some(version)));
        let is_small = size_bytes <= constants::engine::HASH_STAGE_STEP_BYTES;
        if !size_could_match || !(is_small || is_worth_a_long_read) {
            return Ok(None);
        }
        hash_in_steps(&self.local_path, self.algorithm, may_read)
    }

    /// Whether the payload would hide the commit that this device has for the ref.
    pub fn is_packed_here(&self) -> bool {
        let has_no_file = self.local_path.symlink_metadata().is_err();
        has_no_file && (self.git_ref.as_ref()).is_some_and(ComingRef::is_packed_with_another)
    }

    /// Gives each commit a name that the file here is about to lose.
    pub fn meets(
        &self,
        payload_hash: &str,
        may_read: &dyn Fn() -> bool,
    ) -> Result<Option<Box<crate::repository_landing::Met>>, HashingOnHold> {
        let row = self.index.as_ref();
        let met = (self.comes.as_ref())
            .map(|comes| comes.meets((payload_hash, self.algorithm), row, may_read));
        Ok(met.transpose()?.map(Box::new))
    }

    pub fn lacks_its_commit(&self) -> Option<String> {
        (self.git_ref.as_ref()).and_then(ComingRef::lacks_its_commit)
    }

    /// The copy that a landing already made of the version of `outcome`. Its name
    /// says when that was written, and its content that it is the one.
    pub fn copy_of(
        &self,
        outcome: &vapor_providers::TransferOutcome,
        may_read: &dyn Fn() -> bool,
    ) -> Result<Option<(PathBuf, LocalFileHash)>, HashingOnHold> {
        let Some(written) = outcome.remote_modified_at.filter(|_| self.index.is_none()) else {
            return Ok(None);
        };
        let copy = crate::conflict::older_copy_path(&self.local_path, written, |_| false);
        let size = version_in(self.local_root.as_deref(), &copy).map(|(size, _)| size);
        if size != Some(outcome.bytes_total) {
            return Ok(None);
        }
        let hash = hash_in_steps(&copy, self.algorithm, may_read)?;
        Ok(hash
            .filter(|hash| hash.was(&outcome.content_hash))
            .map(|hash| (copy, hash)))
    }
}

/// A file or a folder that a reconcile walk found under a set-aside name.
pub(crate) struct SetAsideFile {
    pub aside: PathBuf,
    /// The name it had, when the set-aside name carries it.
    pub original_name: Option<String>,
}

/// A set-aside file, and whether a worker found its bytes equal to the
/// file now at its original name.
pub(crate) struct SetAsideVerdict {
    pub file: SetAsideFile,
    /// The states of the set-aside file and of the original when both
    /// were read and held the same bytes.
    same_as_original: Option<(FileState, FileState)>,
}

impl SetAsideVerdict {
    /// Whether the set-aside file can be dropped: a worker found its
    /// bytes at the original name, and neither file changed since.
    pub fn still_same_as(&self, original: &Path) -> bool {
        self.same_as_original
            .is_some_and(|(aside_state, original_state)| {
                file_state(&self.file.aside) == Some(aside_state)
                    && file_state(original) == Some(original_state)
            })
    }
}

/// The path a set-aside file gives its bytes back to.
pub(crate) fn set_aside_original_path(file: &SetAsideFile) -> PathBuf {
    file.aside.with_file_name(
        (file.original_name.as_deref())
            .unwrap_or(vapor_shared::constants::conflict::UNKNOWN_ORIGINAL),
    )
}

/// Compares each set-aside file with the file at its original name.
pub(crate) fn compare_set_aside_files(found: Vec<SetAsideFile>) -> Vec<SetAsideVerdict> {
    found
        .into_iter()
        .map(|file| {
            let same_as_original = file
                .original_name
                .is_some()
                .then(|| set_aside_original_path(&file))
                .and_then(|original| same_bytes(&file.aside, &original));
            SetAsideVerdict {
                file,
                same_as_original,
            }
        })
        .collect()
}

fn same_bytes(left: &Path, right: &Path) -> Option<(FileState, FileState)> {
    if file_state(left)?.0 != file_state(right)?.0 {
        return None;
    }
    let left = hash_small_file(left, HashAlgorithm::Sha256)?;
    let right = hash_small_file(right, HashAlgorithm::Sha256)?;
    (left.content_hash == right.content_hash).then_some((
        (left.size_bytes, left.version.modified_at),
        (right.size_bytes, right.version.modified_at),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use vapor_providers::filesystem::hash_hex_of_bytes;

    /// A program saves the file again in the step of the clock in which the reader noted
    /// its times. No time tells the two versions apart, so the read has to come after.
    #[test]
    fn a_hash_is_the_one_of_the_last_save_in_a_step_of_the_change_time() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("a.txt");
        for is_small in [false, true] {
            fs::write(&path, b"the first").expect("a save");
            let date = fs::metadata(&path).and_then(|file| file.modified());
            let (date, again) = (date.expect("its date"), path.clone());
            vapor_platform::fs_ops::step_of_the_change_time::at_the_next_wait(move || {
                fs::write(&again, b"the other").expect("the next save");
                let file = fs::File::options().write(true).open(&again);
                (file.and_then(|file| file.set_modified(date))).expect("the same date");
            });
            let sha256 = HashAlgorithm::Sha256;
            let hash = match is_small {
                true => hash_small_file(&path, sha256).map(|hash| hash.content_hash),
                false => crate::executor::StreamingFileHash::open(&path, sha256)
                    .and_then(|mut hash| hash.step(u64::MAX))
                    .expect("the read"),
            };
            assert_eq!(hash, Some(hash_hex_of_bytes(b"the other")), "{is_small}");
        }
    }

    fn index_row(
        path: &Path,
        body: &[u8],
        local_modified_at: Option<SystemTime>,
    ) -> SyncIndexEntry {
        SyncIndexEntry {
            path: path.to_path_buf(),
            content_hash: hash_hex_of_bytes(body),
            size_bytes: body.len() as u64,
            local_modified_at,
            local_number: None,
            local_changed_at: None,
            was_compared: true,
            remote_modified_at: None,
            last_op_id: String::new(),
            updated_at: SystemTime::UNIX_EPOCH,
            remote_id: None,
        }
    }

    fn state_of(path: &Path) -> (u64, Option<LocalVersion>) {
        let metadata = fs::symlink_metadata(path).expect("metadata");
        (metadata.len(), LocalVersion::of(&metadata))
    }

    fn set_modified(path: &Path, modified_at: SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(modified_at)
            .expect("set mtime");
    }

    #[test]
    fn a_touched_file_is_read_and_a_file_the_quick_check_clears_is_not() {
        let temp = tempfile::TempDir::new().expect("temp");
        let touched = temp.path().join("touched.txt");
        let untouched = temp.path().join("untouched.txt");
        let resized = temp.path().join("resized.txt");
        fs::write(&touched, b"same bytes").expect("seed");
        fs::write(&untouched, b"same bytes").expect("seed");
        fs::write(&resized, b"more bytes than before").expect("seed");
        let synced_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_modified(&untouched, synced_at);

        let check = TouchedFileCheck {
            local_root: None,
            rows: vec![
                index_row(&touched, b"same bytes", Some(synced_at)),
                index_row(&untouched, b"same bytes", Some(synced_at)),
                index_row(&resized, b"same bytes", Some(synced_at)),
                index_row(
                    &temp.path().join("gone.txt"),
                    b"same bytes",
                    Some(synced_at),
                ),
            ],
            read_whole: None,
            algorithm: HashAlgorithm::Sha256,
        };
        let reads_before = content_reads_on_this_thread();
        let hashes = check.run(&|| true);
        assert_eq!(
            content_reads_on_this_thread() - reads_before,
            1,
            "only the touched file is read"
        );
        assert!(!hashes.cut_short());

        // With hashing on hold nothing is read, and the answer says so.
        let reads_before = content_reads_on_this_thread();
        let held = check.run(&|| false);
        assert_eq!(content_reads_on_this_thread() - reads_before, 0);
        assert!(held.cut_short());

        let (size, version) = state_of(&touched);
        assert_eq!(
            hashes.hash_of(&touched, size, version),
            Some(hash_hex_of_bytes(b"same bytes").as_str())
        );
        let (size, version) = state_of(&untouched);
        assert_eq!(hashes.hash_of(&untouched, size, version), None);
        let (size, version) = state_of(&resized);
        assert_eq!(hashes.hash_of(&resized, size, version), None);
    }

    /// A file behind a link is a file of another folder, so its content
    /// says nothing about the synced one that had the path.
    #[cfg(unix)]
    #[test]
    fn no_file_behind_a_link_is_hashed() {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let outside = temp.path().join("outside");
        for folder in [&root, &outside] {
            fs::create_dir(folder).expect("folder");
        }
        fs::write(outside.join("a.txt"), b"same bytes").expect("seed");
        std::os::unix::fs::symlink(&outside, root.join("Docs")).expect("link");
        let behind = root.join("Docs").join("a.txt");

        let reads_before = content_reads_on_this_thread();
        let hashes = TouchedFileCheck {
            local_root: Some(root.clone()),
            rows: vec![index_row(&behind, b"same bytes", None)],
            read_whole: None,
            algorithm: HashAlgorithm::Sha256,
        }
        .run(&|| true);
        let (size, version) = state_of(&outside.join("a.txt"));
        assert_eq!(hashes.hash_of(&behind, size, version), None);
        let displaced = DisplacedFileCheck {
            local_root: Some(root),
            local_path: behind,
            index: None,
            algorithm: HashAlgorithm::Sha256,
            git_ref: None,
            comes: None,
        }
        .run(size, &|| true);
        assert!(matches!(displaced, Ok(None)));
        assert_eq!(
            content_reads_on_this_thread(),
            reads_before,
            "nothing was read"
        );
    }

    #[test]
    fn a_hash_is_not_used_for_a_file_that_changed_after_it_was_read() {
        let temp = tempfile::TempDir::new().expect("temp");
        let file = temp.path().join("notes.txt");
        fs::write(&file, b"first").expect("seed");
        let hashes = TouchedFileCheck {
            local_root: None,
            rows: vec![index_row(&file, b"first", None)],
            read_whole: None,
            algorithm: HashAlgorithm::Sha256,
        }
        .run(&|| true);
        let (size, version) = state_of(&file);
        assert!(hashes.hash_of(&file, size, version).is_some());

        // Same size, later time: the bytes may be other bytes now.
        let version = version.expect("mtime");
        let first = version;
        let later = LocalVersion {
            modified_at: version.modified_at + Duration::from_secs(5),
            ..version
        };
        assert_eq!(hashes.hash_of(&file, size, Some(later)), None);
        assert_eq!(hashes.hash_of(&file, size, None), None);

        // Another file with its size and its time took the path since.
        let other = temp.path().join("other");
        fs::write(&other, b"other").expect("another file");
        set_modified(&other, version.modified_at);
        fs::rename(&other, &file).expect("it takes the path");
        let (size, version) = state_of(&file);
        // Windows gives a file no number, and can give a new one the creation
        // time of the file that had its name.
        let is_told_apart = version != Some(first);
        assert!(is_told_apart || cfg!(windows));
        assert_eq!(
            hashes.hash_of(&file, size, version).is_none(),
            is_told_apart
        );
    }

    #[test]
    fn a_displaced_file_is_read_only_when_its_size_could_match() {
        let temp = tempfile::TempDir::new().expect("temp");
        let file = temp.path().join("report.md");
        fs::write(&file, b"local edit").expect("seed");
        let check = |index| DisplacedFileCheck {
            local_root: None,
            local_path: file.clone(),
            index,
            algorithm: HashAlgorithm::Sha256,
            git_ref: None,
            comes: None,
        };

        let read = |check: DisplacedFileCheck, incoming| {
            check.run(incoming, &|| true).expect("hashing is allowed")
        };
        // Another size than the payload and no index row: it diverged,
        // and nobody has to read it to know.
        assert!(read(check(None), 4).is_none());
        // The size of the payload: only the content can say.
        assert!(read(check(None), 10).is_some());
        // The size the index recorded, touched since.
        let row = index_row(&file, b"last sync!", None);
        assert!(read(check(Some(row)), 4).is_some());
        // Untouched since the last sync: the quick check clears it.
        let version = state_of(&file).1.expect("a time");
        let row = index_row(&file, b"last sync!", Some(version.modified_at));
        assert!(read(check(Some(row)), 10).is_none());
    }

    /// The Finder gave a large file a tag. Only that file gets a long read: a
    /// large one with another time was edited.
    #[test]
    fn a_large_displaced_file_is_read_when_only_its_content_can_say() {
        let temp = tempfile::TempDir::new().expect("temp");
        let file = temp.path().join("movie.bin");
        let step = constants::engine::HASH_STAGE_STEP_BYTES;
        fs::write(&file, vec![b'x'; step as usize + 1]).expect("seed");
        let (size, version) = state_of(&file);
        let version = version.expect("a time");
        let row = |modified_at, changed_at| {
            let mut row = index_row(&file, b"", Some(modified_at));
            row.size_bytes = size;
            row.local_changed_at = Some(changed_at);
            row
        };
        let now = version.changed_at.unwrap_or(version.modified_at);
        let earlier = now - Duration::from_secs(5);
        let check = |row| DisplacedFileCheck {
            local_root: None,
            local_path: file.clone(),
            index: Some(row),
            algorithm: HashAlgorithm::Sha256,
            git_ref: None,
            comes: None,
        };
        let opened = check(row(version.modified_at, earlier));
        let steps = std::cell::Cell::new(0);
        let read = opened.run(4, &|| {
            steps.set(steps.get() + 1);
            true
        });
        let hash = read.expect("hashing is allowed").expect("a hash");
        let whole =
            vapor_providers::filesystem::hash_hex_of_file_with(&file, HashAlgorithm::Sha256);
        assert!(hash.was(&whole.expect("the hash of the file")));
        assert!(steps.get() > 1, "the hold is asked for between two steps");
        // The hold comes in the middle of the read.
        steps.set(0);
        let held = opened.run(4, &|| {
            steps.set(steps.get() + 1);
            steps.get() < 2
        });
        assert_eq!(held, Err(HashingOnHold));

        let edited = check(row(version.modified_at - Duration::from_secs(5), earlier));
        assert_eq!(edited.run(4, &|| true), Ok(None));
    }

    #[test]
    fn a_displaced_file_is_not_read_while_hashing_is_on_hold() {
        let temp = tempfile::TempDir::new().expect("temp");
        let file = temp.path().join("report.md");
        fs::write(&file, b"local edit").expect("seed");
        let check = |index| DisplacedFileCheck {
            local_root: None,
            local_path: file.clone(),
            index,
            algorithm: HashAlgorithm::Sha256,
            git_ref: None,
            comes: None,
        };

        // Only the content can say, and nothing may be read.
        let reads_before = content_reads_on_this_thread();
        assert_eq!(check(None).run(10, &|| false), Err(HashingOnHold));
        assert_eq!(content_reads_on_this_thread() - reads_before, 0);
        // A file that needs no read is no reason to wait.
        assert_eq!(check(None).run(4, &|| false), Ok(None));
        let version = state_of(&file).1.expect("a time");
        let row = index_row(&file, b"last sync!", Some(version.modified_at));
        assert_eq!(check(Some(row)).run(10, &|| false), Ok(None));
    }

    #[test]
    fn a_set_aside_file_is_dropped_only_while_it_equals_the_original() {
        let temp = tempfile::TempDir::new().expect("temp");
        let original = temp.path().join("plan.md");
        let same = temp.path().join(".vapor-tmp-aside-same");
        let other = temp.path().join(".vapor-tmp-aside-other");
        fs::write(&original, b"the plan").expect("seed");
        fs::write(&same, b"the plan").expect("seed");
        fs::write(&other, b"the edit").expect("seed");

        let verdicts = compare_set_aside_files(vec![
            SetAsideFile {
                aside: same.clone(),
                original_name: Some("plan.md".to_string()),
            },
            SetAsideFile {
                aside: other,
                original_name: Some("plan.md".to_string()),
            },
            SetAsideFile {
                aside: same,
                original_name: None,
            },
        ]);

        assert!(verdicts[0].still_same_as(&original));
        assert!(!verdicts[1].still_same_as(&original));
        assert!(!verdicts[2].still_same_as(&original));

        // The original is written again after the comparison.
        fs::write(&original, b"new plan").expect("rewrite");
        set_modified(&original, SystemTime::now() + Duration::from_secs(5));
        assert!(!verdicts[0].still_same_as(&original));
    }
}
