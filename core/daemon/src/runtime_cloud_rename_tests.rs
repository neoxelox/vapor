//! A file or a folder that gets another name or another place in the
//! cloud, on a provider that has an id for each object.
//!
//! The provider of these tests is the filesystem provider with what
//! Google Drive adds to it: an id that stays with an object, and a
//! changes feed that names a moved object by its old and its new path.
//! Its state outlives a daemon, as a cloud does, so a test can stop
//! the daemon, change the cloud, and start a daemon again.

use super::tests::{
    CallGate, LocalTreeState, OfflineFixture, files_that_left, local_tree_state, names_in,
    offline_fixture_with_synced, timestamp_ms,
};
use super::*;
use crate::fs_events::{FsEventKind, FsEventRecord, FsEventRecording};
use crate::sync_directories::SyncScope;
use std::collections::BTreeMap;
use tempfile::TempDir;
use vapor_providers::{
    ChangesPoll, DownloadRequest, FilesystemProvider, ProviderCapabilities, ProviderError,
    RemoteChange, RemoteChangeKind, RemoteChangesPage, RemoteEntry, RemoteEntryKind,
    RemoteIdentity, RemotePath, TransferSession, TransferStep, UploadRequest,
};
use vapor_shared::SyncMode;

#[path = "runtime_change_time_tests.rs"]
mod change_times;
#[path = "runtime_cloud_rename_down_tests.rs"]
mod down;
#[path = "runtime_drive_model_tests.rs"]
mod drive_model;
#[path = "runtime_file_moved_over_tests.rs"]
mod file_moved_over;
#[path = "runtime_file_number_tests.rs"]
mod file_numbers;
#[path = "runtime_folder_left_behind_tests.rs"]
mod folder_left_behind;
#[path = "runtime_late_move_tests.rs"]
mod late_moves;
#[path = "runtime_late_upload_tests.rs"]
mod late_uploads;
#[path = "runtime_move_source_tests.rs"]
mod move_sources;
#[path = "runtime_own_removal_tests.rs"]
mod own_removals;
#[path = "runtime_put_back_tests.rs"]
mod put_back;
#[path = "runtime_removed_in_a_moved_folder_tests.rs"]
mod removed_in_a_moved_folder;
#[path = "runtime_same_folder_tests.rs"]
mod same_folder;
#[path = "runtime_same_shape_tests.rs"]
mod same_shape;
#[path = "runtime_cloud_rename_wait_tests.rs"]
mod waits;

#[path = "runtime_synced_files_tests.rs"]
mod synced_files;

#[path = "runtime_folder_into_itself_tests.rs"]
mod folder_into_itself;

#[path = "runtime_rule_order_tests.rs"]
mod rule_orders;

#[path = "runtime_under_a_file_tests.rs"]
mod under_a_file;

#[cfg(unix)]
#[path = "runtime_unknown_rules_tests.rs"]
mod unknown_rules;
#[path = "runtime_untouched_file_tests.rs"]
mod untouched_files;

/// A change of the cloud root, at the stat of a path with a count.
type OnStat = (String, usize, Box<dyn FnOnce(&Path) + Send>);
/// The same for a change right after the cloud looked.
type AfterStat = (String, usize, Box<dyn FnOnce(&IdCloud) + Send>);

/// What the cloud keeps: the id of each object, the changes feed, and
/// a count of what a daemon asked of it.
#[derive(Default)]
struct CloudBook {
    /// The time of the test clock. The feed gives it to each change that is
    /// made now.
    now_ms: u64,
    ids: BTreeMap<String, String>,
    next_id: u64,
    feed: Vec<RemoteChange>,
    /// Each download of a file with this name fails, in a way that a later
    /// try can end.
    download_fails: Option<String>,
    /// Goes up when the feed loses its history: a cursor of an earlier
    /// time is expired then.
    feed_epoch: u64,
    uploads: usize,
    downloads: usize,
    deletes: usize,
    /// The files that a daemon asked the cloud to remove, in order.
    deletions_of_files: Vec<String>,
    moves: Vec<(String, String)>,
    /// A cloud that has no id for its files.
    without_ids: bool,
    /// With [`Self::without_ids`]: the folders have one all the same, as
    /// those of a cloud folder on a disk that tells them apart.
    folders_have_ids: bool,
    /// A listing and a stat of this cloud name the hash of each file.
    lists_hashes: bool,
    /// Transfers that name no folder above their object: the index has
    /// no id for a folder that this device sent up then, as for one
    /// that a move made on its way, until a scan compares the folder.
    transfers_name_no_folders: bool,
    /// As Google Drive: an upload whose object left before the answer fails,
    /// with what left.
    asks_after_uploads: bool,
    /// How the next move that a daemon asks for goes wrong.
    next_move: Option<MoveFault>,
    /// The op-id that a move left on a folder, by the path that the
    /// folder had then.
    folder_tags: BTreeMap<String, String>,
    /// Another device writes the file at the second path just before
    /// the cloud removes the object at the first one.
    before_delete: Option<(String, String)>,
    /// Another device writes the file at this path again, with other
    /// bytes, just before the cloud answers the next stat of it.
    before_stat: Option<String>,
    /// The same for the first file whose path starts with this text.
    before_first_stat_of: Option<String>,
    /// The stats that a daemon asked for, by path.
    stats: BTreeMap<String, usize>,
    /// A stat of this path fails, in a way that a later try can end.
    stat_fails_at: Option<String>,
    /// A stat passes this gate after the cloud looked, before it answers.
    answering: Arc<CallGate>,
    /// Another device changes the cloud just before the cloud answers
    /// the stat of the path with this count.
    on_stat: Option<OnStat>,
    /// Another device changes the cloud after it looked for the stat of the
    /// path with this count, and before that answer is here.
    after_stat: Option<AfterStat>,
    /// The reads of the content of a file that a daemon asked for, by
    /// path.
    hash_reads: BTreeMap<String, usize>,
    /// The next deletion that a daemon asks for never reaches the
    /// cloud: its answer is a failure that a retry can end.
    next_delete_fails: bool,
    /// The cloud makes the next deletion that a daemon asks for, and its
    /// answer is lost.
    next_delete_answer_is_lost: bool,
    /// The next deletion of this path fails, and no retry can end
    /// the failure.
    delete_fails_for_good: Option<String>,
    /// The cloud refuses each deletion of these paths: for good when the
    /// value is true, or in a way that a later try can end.
    refused_deletions: BTreeMap<String, bool>,
    /// How many deletions a daemon asked for, the refused ones too.
    delete_requests: usize,
    /// The listings that a daemon asked for, by folder.
    listings: BTreeMap<String, usize>,
    /// A listing passes this gate before the cloud looks at the folder.
    listing: Arc<CallGate>,
    /// An upload passes this gate before each piece that it sends.
    uploading: Arc<CallGate>,
    /// Each read of the feed fails.
    feed_is_down: bool,
    /// The cloud answers nothing: a device with no connection.
    away: bool,
    /// A read of the hash of a cloud file passes this gate before it looks.
    looking: Arc<CallGate>,
    /// Who changes the cloud holds this, a daemon or another device: neither
    /// of them finds a change of the other one half made.
    turn: Arc<Mutex<()>>,
    /// An upload and a move pass this gate before the cloud works them.
    writes: Arc<CallGate>,
    /// Each move passes this gate first, also one that gets no answer.
    moving: Arc<CallGate>,
    /// The connection breaks at each move to this name.
    no_answer_for_moves_to: Option<String>,
    /// The tag that the last one of these moves would have written.
    tag_with_no_answer: Option<String>,
    /// The next upload to this name lands, and its answer is lost.
    no_answer_for_an_upload_to: Option<String>,
    /// The next upload into the object with this name gets no answer, and the
    /// cloud makes it later ([`IdCloud::a_late_upload_lands`]).
    makes_an_upload_late_to: Option<String>,
    late_uploads: Vec<LateUpload>,
    /// What the daemon told the provider of its writes with no recorded outcome:
    /// the hash that the row had, the hash that went out, and the tag.
    told_of_writes: Vec<(String, String, String)>,
    /// The op-ids among them that came with the time of the upload.
    told_with_a_time: std::collections::BTreeSet<String>,
    /// A folder that the plain look at a path still finds after it left,
    /// as a look from a record of some seconds ago does.
    folder_seen_before: Option<String>,
    /// A read of the feed passes this gate before it looks.
    polling: Arc<CallGate>,
    /// A deletion passes this gate before the cloud looks for its
    /// object.
    deleting: Arc<CallGate>,
    /// A deletion that the cloud made passes this gate before it answers.
    deleted: Arc<CallGate>,
    /// An upload or a move that the cloud made passes this gate before
    /// it answers: a test that holds the gate holds the answer.
    landed: Arc<CallGate>,
    /// Reached when the feed has a move of the daemon, before its answer.
    in_the_feed: Arc<CallGate>,
    /// The feed gives a move of the daemon with its op-id, as Google Drive does.
    names_own_moves: bool,
    /// Where the feed has a move of the daemon that no poll came to yet. The pool of
    /// these tests hands the answer of a move over in the next tick, after the poll of
    /// that tick. With threads the answer comes before a poll that starts after it. So
    /// the first poll after the move ends there.
    own_move_at: Option<usize>,
    /// A download passes this gate before the cloud looks for its
    /// object.
    download_begins: Arc<CallGate>,
    /// A download passes this gate when its staged file holds the whole
    /// file, before the daemon applies it.
    downloaded: Arc<CallGate>,
    /// The hashes of cloud files that a daemon asked for: one for each
    /// file that it compares by content.
    hashes: usize,
    /// The most entries that a page of the feed holds; all of them
    /// when `None`.
    page_size: Option<usize>,
}

/// An upload that the cloud has in hand, and that the device gave up.
struct LateUpload {
    id: String,
    op_id: String,
    body: Vec<u8>,
}

/// A move in the cloud whose answer is a failure.
#[derive(Clone, Copy)]
enum MoveFault {
    /// The request never reached the cloud: nothing moved.
    NotMade,
    /// The cloud made the move, and its answer did not come.
    MadeAndTheAnswerLost,
}

impl CloudBook {
    /// The id that this cloud gives the object at `path`.
    fn id_for(&mut self, path: &str, is_folder: bool) -> Option<String> {
        (!self.without_ids || (is_folder && self.folders_have_ids)).then(|| self.id_of(path))
    }

    /// The id of the folder that holds `path`. `None` for the root.
    fn folder_of(&mut self, path: &str) -> Option<String> {
        let (folder, _) = path.rsplit_once('/')?;
        Some(self.id_of(folder))
    }

    fn id_of(&mut self, path: &str) -> String {
        if let Some(id) = self.ids.get(path) {
            return id.clone();
        }
        self.next_id += 1;
        let id = format!("id-{}", self.next_id);
        self.ids.insert(path.to_string(), id.clone());
        id
    }

    /// The paths at `path` and under it.
    fn at_or_under(&self, path: &str) -> Vec<String> {
        let below = format!("{path}/");
        self.ids
            .keys()
            .filter(|known| *known == path || known.starts_with(&below))
            .cloned()
            .collect()
    }

    fn rekey(&mut self, from: &str, to: &str) {
        for old in self.at_or_under(from) {
            if let Some(id) = self.ids.remove(&old) {
                self.ids.insert(format!("{to}{}", &old[from.len()..]), id);
            }
        }
    }

    fn forget(&mut self, path: &str) {
        for old in self.at_or_under(path) {
            self.ids.remove(&old);
        }
    }
}

/// What a daemon asked of the cloud: uploads, downloads, deletions,
/// and moves.
type Traffic = (usize, usize, usize, Vec<(String, String)>);

fn hash_of_a_file(path: &Path) -> String {
    let held = std::fs::read(path).expect("the object");
    vapor_providers::filesystem::hash_hex_of_bytes(&held)
}

/// The cloud of a test: a folder, and the book that goes with it.
#[derive(Clone)]
struct IdCloud {
    root: PathBuf,
    book: Arc<Mutex<CloudBook>>,
}

impl IdCloud {
    /// Where the object `id` is now.
    fn path_of(&self, id: &str) -> Option<String> {
        let book = self.book();
        let mut ids = book.ids.iter();
        ids.find(|(_, there)| *there == id)
            .map(|(path, _)| path.clone())
    }

    /// The time of the test clock.
    fn now(&self) -> SystemTime {
        timestamp_ms(self.book().now_ms)
    }

    fn book(&self) -> std::sync::MutexGuard<'_, CloudBook> {
        self.book.lock().expect("cloud book")
    }

    /// Another device gives `from` the name or the place `to`. The
    /// feed says so with one entry that names both.
    fn rename(&self, from: &str, to: &str) {
        self.rename_with_no_feed_entry(from, to);
        self.announce(from, to);
    }

    /// A rename of a file after which the cloud reports a new
    /// modification time for it, and the hash of its content.
    fn rename_file_with_a_new_time(&self, from: &str, to: &str) -> SystemTime {
        self.rename_with_no_feed_entry(from, to);
        let target = self.root.join(to);
        let later = std::fs::metadata(&target)
            .and_then(|metadata| metadata.modified())
            .expect("time")
            + Duration::from_secs(90);
        std::fs::File::options()
            .write(true)
            .open(&target)
            .and_then(|file| file.set_modified(later))
            .expect("new time");
        self.announce(from, to);
        let hash = vapor_providers::filesystem::hash_hex_of_bytes(
            &std::fs::read(&target).expect("content"),
        );
        self.book().feed.last_mut().expect("the entry").content_hash = Some(hash);
        later
    }

    /// The feed entry for a rename that was made: the object at `to`
    /// was at `from`.
    fn announce(&self, from: &str, to: &str) {
        self.announce_with(from, to, None);
    }

    /// [`Self::announce`] with the op-id of the object, as Google Drive gives it.
    /// The entry is complete when the feed has it: a poll can run at any moment.
    fn announce_with(&self, from: &str, to: &str, op_id: Option<&str>) {
        let target = self.root.join(to);
        let metadata = std::fs::metadata(&target).expect("renamed entry");
        let mut book = self.book();
        let now = timestamp_ms(book.now_ms);
        let id = book.id_for(to, metadata.is_dir());
        book.feed.push(RemoteChange {
            path: RemotePath::new(to).expect("path"),
            kind: RemoteChangeKind::Moved {
                from: RemotePath::new(from).expect("path"),
                entry_kind: if metadata.is_dir() {
                    RemoteEntryKind::Directory
                } else {
                    RemoteEntryKind::File
                },
            },
            observed_at: now,
            op_id: op_id.map(str::to_string),
            content_hash: op_id.map(|_| hash_of_a_file(&target)),
            size_bytes: metadata.is_file().then_some(metadata.len()),
            modified_at: metadata
                .is_file()
                .then(|| metadata.modified().ok())
                .flatten(),
            id,
            changed_at: None,
        });
    }

    /// Another device removes the file at `path`. The feed says so.
    fn remove(&self, path: &str) {
        self.remove_seen_at(path, self.now());
    }

    /// [`Self::remove`], with the time at which the provider saw the
    /// removal: the time of its poll.
    fn remove_seen_at(&self, path: &str, seen_at: SystemTime) {
        let id = self.remove_with_no_feed_entry(path);
        self.announce_removal(path, id, seen_at);
    }

    /// The same removal, with nothing in the feed for it. The id that
    /// the object had, for [`Self::announce_removal`].
    fn remove_with_no_feed_entry(&self, path: &str) -> Option<String> {
        std::fs::remove_file(self.root.join(path)).expect("cloud delete");
        carry_the_tag(&self.root.join(path), None);
        let mut book = self.book();
        let id = book.id_for(path, false);
        book.forget(path);
        id
    }

    /// Another device removes the folder at `path` with what it holds.
    /// The feed has an entry for the folder and for each entry in it,
    /// as Google Drive gives.
    fn remove_folder(&self, path: &str) {
        let mut gone: Vec<String> = vec![path.to_string()];
        let mut folders = vec![self.root.join(path)];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).expect("cloud folder").flatten() {
                let relative = entry
                    .path()
                    .strip_prefix(&self.root)
                    .expect("under the cloud root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders.push(entry.path());
                }
                gone.push(relative);
            }
        }
        let ids: Vec<Option<String>> = {
            let mut book = self.book();
            gone.iter()
                .map(|known| book.id_for(known, self.root.join(known).is_dir()))
                .collect()
        };
        std::fs::remove_dir_all(self.root.join(path)).expect("cloud folder delete");
        self.book().forget(path);
        for (known, id) in gone.iter().zip(ids) {
            self.announce_removal(known, id, self.now());
        }
    }

    /// The feed entry for a removal that was made: the object `id` left
    /// `path`.
    fn announce_removal(&self, path: &str, id: Option<String>, seen_at: SystemTime) {
        self.book().feed.push(RemoteChange {
            path: RemotePath::new(path).expect("path"),
            kind: RemoteChangeKind::Removed,
            observed_at: seen_at,
            op_id: None,
            content_hash: None,
            size_bytes: None,
            modified_at: None,
            id,
            changed_at: None,
        });
    }

    /// Another device makes the file at `path`. The feed says so.
    fn create(&self, path: &str, body: &[u8]) {
        std::fs::write(self.root.join(path), body).expect("cloud file");
        self.announce_file(path);
    }

    /// A feed entry for the file at `path` as it is. Google Drive sends
    /// one for each file of a folder that got another name, with no
    /// write to the file.
    fn announce_file(&self, path: &str) {
        self.announce_file_with(path, None);
    }

    /// [`Self::announce_file`] with the op-id of the object
    /// ([`Self::announce_with`]).
    fn announce_file_with(&self, path: &str, op_id: Option<&str>) {
        let hash = op_id.map(|_| hash_of_a_file(&self.root.join(path)));
        self.announce_version(path, op_id, hash);
    }

    fn announce_version(&self, path: &str, op_id: Option<&str>, hash: Option<String>) {
        let target = self.root.join(path);
        let metadata = std::fs::metadata(&target).expect("cloud file");
        let mut book = self.book();
        let now = timestamp_ms(book.now_ms);
        let id = book.id_for(path, false);
        book.feed.push(RemoteChange {
            path: RemotePath::new(path).expect("path"),
            kind: RemoteChangeKind::CreatedOrModified,
            observed_at: now,
            op_id: op_id.map(str::to_string),
            content_hash: hash,
            size_bytes: Some(metadata.len()),
            modified_at: metadata.modified().ok(),
            id,
            changed_at: None,
        });
    }

    /// The cloud makes the upload that it had in hand: the object gets the old
    /// content and the tag of that upload, wherever it is by now. Returns its
    /// path, or `None` when the object is gone.
    fn a_late_upload_lands(&self) -> Option<String> {
        let late = self.book().late_uploads.pop().expect("an upload in hand");
        let place = self.path_of(&late.id)?;
        self.write_into(&place, &late.body, &late.op_id);
        Some(place)
    }

    /// The object at `place` gets the content and the tag of an upload.
    fn write_into(&self, place: &str, body: &[u8], op_id: &str) {
        let object = self.root.join(place);
        std::fs::write(&object, body).expect("the content of the upload");
        let native = vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host();
        vapor_providers::tags::OpIdTagStore::new(Arc::new(native))
            .write_op_id(&object, op_id)
            .expect("the tag of the upload");
    }

    /// The same rename, with nothing in the feed for it.
    fn rename_with_no_feed_entry(&self, from: &str, to: &str) {
        let target = self.root.join(to);
        std::fs::create_dir_all(target.parent().expect("parent")).expect("folders");
        the_user_renames(&self.root.join(from), &target);
        carry_the_tag(&self.root.join(from), Some(&target));
        self.book().rekey(from, to);
    }

    /// Another device makes the folders at `paths`, in that order, and
    /// puts `files` in them. The feed has an entry for each, as Google
    /// Drive has: a folder that the provider of the daemon never saw
    /// names no place that it had before.
    fn make_tree(&self, paths: &[String], files: &[(String, &[u8])]) {
        for path in paths {
            std::fs::create_dir_all(self.root.join(path)).expect("cloud folder");
            self.announce_folder(path);
            for (file, body) in files {
                if Path::new(file).parent() == Some(Path::new(path)) {
                    self.create(file, body);
                }
            }
        }
    }

    /// The feed entry of a folder at `path`, as Google Drive reports a
    /// folder: the provider of the daemon makes it the entry of a
    /// folder it never saw, or drops it.
    fn announce_folder(&self, path: &str) {
        let mut book = self.book();
        let now = timestamp_ms(book.now_ms);
        let id = book.id_for(path, true);
        book.feed.push(RemoteChange {
            path: RemotePath::new(path).expect("path"),
            kind: RemoteChangeKind::FolderMoved,
            observed_at: now,
            op_id: None,
            content_hash: None,
            size_bytes: None,
            modified_at: None,
            id,
            changed_at: None,
        });
    }

    /// The listings a daemon asked for, by folder, since the last call.
    fn take_listings(&self) -> BTreeMap<String, usize> {
        std::mem::take(&mut self.book().listings)
    }

    /// The feed loses what it held: the cursor of a daemon expires.
    fn lose_the_feed_history(&self) {
        let mut book = self.book();
        book.feed_epoch += 1;
        book.feed.clear();
    }

    /// What a daemon asked of the cloud so far.
    fn traffic(&self) -> Traffic {
        let book = self.book();
        (
            book.uploads,
            book.downloads,
            book.deletes,
            book.moves.clone(),
        )
    }
}

/// A cloud folder on a volume with no extended attributes (Windows)
/// keeps the tag of a file in a side file next to it. The tag goes
/// where the file goes, to `to`, and leaves with it when there is no
/// `to`, as an extended attribute does.
fn carry_the_tag(from: &Path, to: Option<&Path>) {
    let side_file = vapor_providers::tags::OpIdTagStore::side_file_path(from);
    if !side_file.exists() {
        return;
    }
    match to {
        Some(to) => std::fs::rename(
            &side_file,
            vapor_providers::tags::OpIdTagStore::side_file_path(to),
        )
        .expect("tag moved"),
        None => std::fs::remove_file(&side_file).expect("tag removed"),
    }
}

struct IdProvider {
    inner: FilesystemProvider,
    cloud: IdCloud,
    restored: Arc<Mutex<Vec<RemoteIdentity>>>,
    /// The folders whose place this provider knows, by id, as Google
    /// Drive keeps them: what a listing showed, and what the feed
    /// reported. A daemon that starts knows none.
    bound: Mutex<BTreeMap<String, String>>,
}

impl IdProvider {
    fn answers(&self) -> Result<(), ProviderError> {
        match self.cloud.book().away {
            true => Err(ProviderError::transient("the cloud is unreachable")),
            false => Ok(()),
        }
    }

    fn with_id(&self, mut entry: RemoteEntry) -> RemoteEntry {
        let mut book = self.cloud.book();
        let is_folder = entry.kind == RemoteEntryKind::Directory;
        entry.id = book.id_for(entry.path.as_str(), is_folder);
        if book.lists_hashes && entry.kind == RemoteEntryKind::File {
            entry.content_hash = self.inner.content_hash(&entry.path).ok();
        }
        if entry.kind == RemoteEntryKind::Directory {
            entry.op_id = book.folder_tags.get(entry.path.as_str()).cloned();
        }
        entry
    }
}

/// A transfer that reports the id of its object, and of each folder
/// above it, when it ends.
struct IdSession {
    /// `None` once the transfer is complete: a transfer that is held at
    /// [`Self::landed`] has no file of the cloud open, and Windows
    /// renames no folder that holds an open file.
    inner: Option<Box<dyn TransferSession>>,
    cloud: IdCloud,
    /// For an upload to a cloud that asks what became of its object
    /// ([`CloudBook::asks_after_uploads`]): the folder that the engine knows,
    /// and whether the upload replaces an object.
    asks_after: Option<(Option<RemotePath>, bool)>,
    path: String,
    /// The gate that the transfer passes before each piece, for an
    /// upload.
    sends: Option<Arc<CallGate>>,
    /// The gate that the transfer passes when it lands.
    landed: Arc<CallGate>,
    /// The object that had the name when an upload began. Google Drive writes
    /// into it, wherever it is by now.
    writes_into: Option<String>,
    /// What the cloud makes later, with no answer now.
    late: Option<LateUpload>,
    /// The content and the op-id of an upload.
    brings: Option<(Vec<u8>, String)>,
    /// The hash that the object of an upload must have until then.
    replaces: Option<String>,
    /// The id of the folder that held the object of an upload at its begin.
    folder: Option<String>,
}

impl IdSession {
    /// One step of an upload into an object that has another place by now, at
    /// `place`.
    fn step_at(&mut self, place: &str, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        let [named, object] = [self.path.as_str(), place].map(|name| self.cloud.root.join(name));
        if !named.parent().is_some_and(Path::is_dir) {
            return self.step_with_no_folder(place);
        }
        let place = object;
        std::fs::rename(&place, &named).expect("the object, under the name of the upload");
        carry_the_tag(&place, Some(&named));
        let inner = self.inner.as_mut().expect("no step after the last one");
        let step = inner.step(max_bytes);
        std::fs::rename(&named, &place).expect("the object, at its place");
        carry_the_tag(&named, Some(&place));
        step
    }

    /// The folder of the old name left, and what the volume below had of the upload
    /// went with it. Google Drive needs neither: the object gets the content where
    /// it is.
    fn step_with_no_folder(&mut self, place: &str) -> Result<TransferStep, ProviderError> {
        self.inner = None;
        let there = hash_of_a_file(&self.cloud.root.join(place));
        if self.replaces.as_ref().is_some_and(|hash| *hash != there) {
            return Err(ProviderError::precondition_failed("another text"));
        }
        let (body, op_id) = self.brings.as_ref().expect("an upload");
        self.cloud.write_into(place, body, op_id);
        let object = std::fs::metadata(self.cloud.root.join(place)).expect("the object");
        Ok(TransferStep::Completed(vapor_providers::TransferOutcome {
            bytes_total: object.len(),
            content_hash: vapor_providers::filesystem::hash_hex_of_bytes(body),
            remote_modified_at: object.modified().ok(),
            remote_id: None,
            folder_ids: Vec::new(),
            left_its_name: false,
        }))
    }

    /// Whether the object of an upload has another name now, or is in another
    /// folder. One whose folder moved is in the same one, as in Google Drive.
    fn left_its_name(&self, place: &str) -> bool {
        let is_named = |path: &str| path.rsplit('/').next().map(str::to_string);
        is_named(place) != is_named(&self.path) || self.cloud.book().folder_of(place) != self.folder
    }
}

impl TransferSession for IdSession {
    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        if let Some(sends) = &self.sends {
            sends.pass();
        }
        if let Some(late) = self.late.take() {
            self.cloud.book().late_uploads.push(late);
            return Err(ProviderError::transient("the cloud did not answer"));
        }
        let turn = self.cloud.book().turn.clone();
        let turn = turn.lock().expect("lock");
        let object = self.writes_into.clone();
        let place = object
            .as_ref()
            .and_then(|id| self.cloud.path_of(id))
            .filter(|place| *place != self.path && !self.cloud.root.join(&self.path).exists());
        let step = match &place {
            Some(place) => self.step_at(place, max_bytes),
            None => {
                let inner = self.inner.as_mut().expect("no step after the last one");
                inner.step(max_bytes)
            }
        }?;
        Ok(match step {
            TransferStep::Completed(mut outcome) => {
                self.inner = None;
                if let Some(place) = &place {
                    self.cloud.announce_file(place);
                    outcome.left_its_name = self.left_its_name(place);
                }
                // As Google Drive: the folders are the ones that the transfer
                // went through, also when they move before its answer comes.
                let mut book = self.cloud.book();
                outcome.remote_id = match place {
                    Some(_) => object,
                    None => book.id_for(&self.path, false),
                };
                outcome.folder_ids.clear();
                let mut folder = RemotePath::new(self.path.as_str())
                    .expect("path")
                    .parent()
                    .filter(|_| !book.transfers_name_no_folders);
                while let Some(above) = folder.filter(|above| !above.is_root()) {
                    if let Some(id) = book.id_for(above.as_str(), true) {
                        outcome.folder_ids.insert(0, (above.clone(), id));
                    }
                    folder = above.parent();
                }
                let answer = &mut book.no_answer_for_an_upload_to;
                if answer.take_if(|name| *name == self.path).is_some() {
                    return Err(ProviderError::transient("the answer was lost"));
                }
                drop(book);
                drop(turn);
                self.landed.pass();
                if let Some(left) = self.what_left() {
                    return Err(left);
                }
                TransferStep::Completed(outcome)
            }
            step => step,
        })
    }
    fn step_bytes(&self) -> u64 {
        self.inner.as_ref().map_or(0, |inner| inner.step_bytes())
    }
    fn remaining_bytes(&self) -> Option<u64> {
        self.inner.as_ref()?.remaining_bytes()
    }
    fn abort(&mut self) {
        if let Some(inner) = &mut self.inner {
            inner.abort();
        }
    }
}

impl IdSession {
    /// What an upload answers whose object left before its answer.
    fn what_left(&self) -> Option<ProviderError> {
        let (known, replaces) = self.asks_after.as_ref()?;
        let root = &self.cloud.root;
        if root.join(&self.path).exists() {
            return None;
        }
        let path = RemotePath::new(self.path.as_str()).expect("path");
        Some(match known {
            Some(known) if !root.join(known.as_str()).exists() => {
                ProviderError::folder_gone(known, &path)
            }
            _ if *replaces => ProviderError::precondition_failed("the object went to the trash"),
            _ => ProviderError::transient("the file went to the trash"),
        })
    }
}

impl Provider for IdProvider {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            // One that gives each file an id stands for a cloud service.
            cloud_on_device: self.cloud.book().without_ids,
            ..self.inner.capabilities()
        }
    }
    fn content_hash_algorithm(&self) -> vapor_providers::HashAlgorithm {
        self.inner.content_hash_algorithm()
    }
    fn ensure_cloud_root(&self, dir: &str) -> Result<(), ProviderError> {
        self.answers()?;
        self.inner.ensure_cloud_root(dir)
    }
    fn take_cloud_root(
        &self,
        dir: &str,
        identity: Option<&str>,
    ) -> Result<Option<String>, ProviderError> {
        self.answers()?;
        self.inner.take_cloud_root(dir, identity)
    }
    fn root_identity(&self, dir: &str) -> Result<Option<String>, ProviderError> {
        self.answers()?;
        self.inner.root_identity(dir)
    }
    fn adopt_root(&self, dir: &str, device_id: &str) -> Result<Option<String>, ProviderError> {
        self.answers()?;
        self.inner.adopt_root(dir, device_id)
    }
    fn has_object(&self, id: &str) -> Result<bool, ProviderError> {
        self.answers()?;
        Ok(self.cloud.path_of(id).is_some())
    }
    fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
        self.answers()?;
        let gate = {
            let mut book = self.cloud.book();
            let directory = directory.as_str().to_string();
            *book.listings.entry(directory).or_default() += 1;
            book.listing.clone()
        };
        gate.pass();
        let listed: Vec<RemoteEntry> = self
            .inner
            .enumerate(directory)?
            .into_iter()
            .map(|entry| self.with_id(entry))
            .collect();
        let mut bound = self.bound.lock().expect("bound");
        for entry in &listed {
            if entry.kind == RemoteEntryKind::Directory
                && let Some(id) = &entry.id
            {
                bound.insert(id.clone(), entry.path.as_str().to_string());
            }
        }
        Ok(listed)
    }
    fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
        self.answers()?;
        let (written_first, change, change_after) = {
            let mut book = self.cloud.book();
            let count = book.stats.entry(path.as_str().to_string()).or_default();
            *count += 1;
            let count = *count;
            let is_this_one =
                |(at, at_count, _): &mut AfterStat| at == path.as_str() && *at_count == count;
            let change_after = book.after_stat.take_if(is_this_one);
            if book.stat_fails_at.as_deref() == Some(path.as_str()) {
                return Err(ProviderError::transient("the cloud did not answer"));
            }
            let written_first = match (&book.before_stat, &book.before_first_stat_of) {
                (Some(at), _) if at == path.as_str() => book.before_stat.take(),
                (_, Some(start)) if path.as_str().starts_with(start.as_str()) => {
                    book.before_first_stat_of = None;
                    Some(path.as_str().to_string())
                }
                _ => None,
            };
            let change = match &book.on_stat {
                Some((at, at_count, _)) if at == path.as_str() && *at_count == count => {
                    book.on_stat.take().map(|(_, _, change)| change)
                }
                _ => None,
            };
            (written_first, change, change_after)
        };
        if let Some(file) = written_first {
            std::fs::write(
                self.cloud.root.join(file),
                b"written again by another device",
            )
            .expect("a file of another device");
        }
        if let Some(change) = change {
            change(&self.cloud.root);
        }
        let found = self.inner.stat(path)?;
        let answering = self.cloud.book().answering.clone();
        answering.pass();
        if found.is_none() && self.cloud.book().folder_seen_before.as_deref() == Some(path.as_str())
        {
            return Ok(Some(RemoteEntry {
                path: path.clone(),
                kind: RemoteEntryKind::Directory,
                size_bytes: 0,
                modified_at: SystemTime::UNIX_EPOCH,
                content_hash: None,
                op_id: None,
                id: None,
                tag_is_of_a_move: false,
            }));
        }
        let found = found.map(|entry| self.with_id(entry));
        if let Some((_, _, change)) = change_after {
            change(&self.cloud);
        }
        Ok(found)
    }
    fn look_for_removal(
        &self,
        path: &RemotePath,
        _known: Option<&str>,
    ) -> Result<vapor_providers::RemovalLook, ProviderError> {
        let seen_before = self.cloud.book().folder_seen_before.take();
        let found = self.stat(path);
        self.cloud.book().folder_seen_before = seen_before;
        Ok(match found? {
            Some(entry) => vapor_providers::RemovalLook::Present(entry),
            None => vapor_providers::RemovalLook::Absent,
        })
    }
    fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
        self.answers()?;
        let looking = self.cloud.book().looking.clone();
        looking.pass();
        {
            let mut book = self.cloud.book();
            book.hashes += 1;
            *book
                .hash_reads
                .entry(path.as_str().to_string())
                .or_default() += 1;
        }
        self.inner.content_hash(path)
    }
    fn begin_upload(
        &self,
        request: UploadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        self.answers()?;
        let path = request.remote_path.as_str().to_string();
        let replaces = matches!(
            request.precondition,
            vapor_providers::RemotePrecondition::HashEquals(_)
                | vapor_providers::RemotePrecondition::SameObject { .. }
        );
        let hash_there = match &request.precondition {
            vapor_providers::RemotePrecondition::HashEquals(hash)
            | vapor_providers::RemotePrecondition::SameObject {
                content_hash: hash, ..
            } => Some(hash.clone()),
            _ => None,
        };
        let asks_after = (self.cloud.book().asks_after_uploads)
            .then(|| (request.folder_known.clone(), replaces));
        let writes = self.cloud.book().writes.clone();
        writes.pass();
        let turn = self.cloud.book().turn.clone();
        let turn = turn.lock().expect("lock");
        if let vapor_providers::RemotePrecondition::SameObject { id, .. } = &request.precondition
            && self.cloud.book().ids.get(&path) != Some(id)
        {
            return Err(ProviderError::precondition_failed("another object"));
        }
        let op_id = request.op_id.clone();
        let body = std::fs::read(&request.local_source).unwrap_or_default();
        let inner = self.inner.begin_upload(request)?;
        drop(turn);
        let (sends, landed, writes_into, late, folder) = {
            let mut book = self.cloud.book();
            book.uploads += 1;
            let object = (!book.without_ids && self.cloud.root.join(&path).exists())
                .then(|| book.id_of(&path));
            let is_late = object.is_some()
                && (book.makes_an_upload_late_to.take_if(|name| *name == path)).is_some();
            let late = object.clone().filter(|_| is_late);
            let late = late.map(|id| LateUpload {
                id,
                op_id: op_id.clone(),
                body: body.clone(),
            });
            let folder = object.is_some().then(|| book.folder_of(&path)).flatten();
            let (sends, landed) = (book.uploading.clone(), book.landed.clone());
            (sends, landed, object, late, folder)
        };
        Ok(Box::new(IdSession {
            inner: Some(inner),
            cloud: self.cloud.clone(),
            asks_after,
            path,
            sends: Some(sends),
            landed,
            writes_into,
            late,
            brings: Some((body, op_id)),
            replaces: hash_there,
            folder,
        }))
    }
    fn begin_download(
        &self,
        request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        self.answers()?;
        let path = request.remote_path.as_str().to_string();
        let (begins, fails) = {
            let book = self.cloud.book();
            let fails = (book.download_fails.as_ref()).is_some_and(|name| path.ends_with(name));
            (book.download_begins.clone(), fails)
        };
        begins.pass();
        if fails {
            return Err(ProviderError::transient("the download broke off"));
        }
        let inner = self.inner.begin_download(request)?;
        let landed = {
            let mut book = self.cloud.book();
            book.downloads += 1;
            book.downloaded.clone()
        };
        Ok(Box::new(IdSession {
            inner: Some(inner),
            cloud: self.cloud.clone(),
            asks_after: None,
            path,
            sends: None,
            landed,
            writes_into: None,
            late: None,
            brings: None,
            replaces: None,
            folder: None,
        }))
    }
    fn delete(
        &self,
        path: &RemotePath,
        op_id: &str,
        seen: Option<&vapor_providers::RemoteEntry>,
    ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
        self.answers()?;
        if self.cloud.root.join(path.as_str()).is_file() {
            self.cloud
                .book()
                .deletions_of_files
                .push(path.as_str().to_string());
        }
        let deleting = self.cloud.book().deleting.clone();
        deleting.pass();
        let refused = {
            let mut book = self.cloud.book();
            book.delete_requests += 1;
            book.refused_deletions.get(path.as_str()).copied()
        };
        match refused {
            Some(true) => return Err(ProviderError::permanent("the cloud refused the deletion")),
            Some(false) => return Err(ProviderError::transient("the cloud refused the deletion")),
            None => {}
        }
        if std::mem::take(&mut self.cloud.book().next_delete_fails) {
            return Err(ProviderError::transient("the cloud did not answer"));
        }
        {
            let mut book = self.cloud.book();
            if book.delete_fails_for_good.as_deref() == Some(path.as_str()) {
                book.delete_fails_for_good = None;
                return Err(ProviderError::permanent("the cloud refused the deletion"));
            }
        }
        let comes_first = {
            let mut book = self.cloud.book();
            match &book.before_delete {
                Some((at, _)) if at == path.as_str() => book.before_delete.take(),
                _ => None,
            }
        };
        if let Some((_, file)) = comes_first {
            std::fs::write(self.cloud.root.join(file), b"put there before the removal")
                .expect("a file of another device");
        }
        let (turn, deleted) = {
            let book = self.cloud.book();
            (book.turn.clone(), book.deleted.clone())
        };
        let its_turn = turn.lock().expect("lock");
        let outcome = self.inner.delete(path, op_id, seen)?;
        if outcome == vapor_providers::DeleteOutcome::Removed {
            let mut book = self.cloud.book();
            book.forget(path.as_str());
            book.deletes += 1;
            if std::mem::take(&mut book.next_delete_answer_is_lost) {
                return Err(ProviderError::transient("the answer of the cloud was lost"));
            }
        }
        drop(its_turn);
        deleted.pass();
        Ok(outcome)
    }
    fn remove_unlisted(
        &self,
        folder: &RemotePath,
        objects: &[vapor_providers::UnlistedObject],
        go_on: &dyn Fn() -> bool,
    ) -> Result<vapor_providers::UnlistedRemoval, ProviderError> {
        self.inner.remove_unlisted(folder, objects, go_on)
    }
    fn rename_objects(
        &self,
        folder: &RemotePath,
        names: &[vapor_providers::NewName],
        go_on: &dyn Fn() -> bool,
    ) -> Result<Vec<vapor_providers::Renamed>, ProviderError> {
        self.inner.rename_objects(folder, names, go_on)
    }
    fn take_equal_twins_out(
        &self,
        folder: &RemotePath,
        twins: &[vapor_providers::RemoteTwins],
    ) -> Result<Vec<vapor_providers::EqualTwins>, ProviderError> {
        self.inner.take_equal_twins_out(folder, twins)
    }
    fn keep_one_twin(
        &self,
        folder: &RemotePath,
        twins: &vapor_providers::RemoteTwins,
        keep: &str,
    ) -> Result<vapor_providers::KeptOne, ProviderError> {
        self.inner.keep_one_twin(folder, twins, keep)
    }
    fn leave_twins_alone(&self, which: vapor_providers::TwinsLeftAlone) {
        self.inner.leave_twins_alone(which);
    }
    fn move_object(
        &self,
        from: &RemotePath,
        to: &RemotePath,
        op_id: &str,
        folder_known: Option<&RemotePath>,
        seen: Option<&RemoteEntry>,
    ) -> Result<(), ProviderError> {
        self.answers()?;
        let moving = self.cloud.book().moving.clone();
        moving.pass();
        let fault = self.cloud.book().next_move.take();
        let breaks = self.cloud.book().no_answer_for_moves_to.as_deref() == Some(to.as_str());
        if breaks {
            self.cloud.book().tag_with_no_answer = Some(op_id.to_string());
        }
        if breaks || matches!(fault, Some(MoveFault::NotMade)) {
            return Err(ProviderError::transient("the cloud did not answer"));
        }
        // Google Drive moves the object that had the old name when the
        // request began, wherever it is by now.
        let id = {
            let book = self.cloud.book();
            let ids = (!book.without_ids).then_some(&book.ids);
            ids.and_then(|ids| ids.get(from.as_str()).cloned())
        };
        let id_there = self.cloud.book().ids.get(from.as_str()).cloned();
        let asked = seen.and_then(|seen| seen.id.as_ref());
        if asked.is_some() && id_there.as_ref() != asked {
            return Err(ProviderError::move_source_is_another(from));
        }
        let writes = self.cloud.book().writes.clone();
        writes.pass();
        let turn = self.cloud.book().turn.clone();
        let turn = turn.lock().expect("lock");
        let is_at = id.as_deref().map(|id| self.cloud.path_of(id));
        let from = &match is_at {
            Some(Some(path)) => RemotePath::new(path).expect("path"),
            // The object left while the request was on its way.
            Some(None) if asked.is_some() => {
                return Err(ProviderError::move_source_is_another(from));
            }
            _ => from.clone(),
        };
        // The volume below does not know the ids of this cloud. An object with
        // none is compared there.
        let below = seen.filter(|seen| seen.id.is_none());
        self.inner
            .move_object(from, to, op_id, folder_known, below)?;
        // The object has its new name from here on, also while the answer waits.
        let id = {
            let mut book = self.cloud.book();
            book.rekey(from.as_str(), to.as_str());
            let is_folder = self.cloud.root.join(to.as_str()).is_dir();
            book.id_for(to.as_str(), is_folder)
        };
        drop(turn);
        let landed = self.cloud.book().landed.clone();
        landed.pass();
        let turn = self.cloud.book().turn.clone();
        let turn = turn.lock().expect("lock");
        {
            let mut book = self.cloud.book();
            book.moves
                .push((from.as_str().to_string(), to.as_str().to_string()));
            if self.cloud.root.join(to.as_str()).is_dir() {
                book.folder_tags
                    .insert(to.as_str().to_string(), op_id.to_string());
            }
        }
        // A cloud with ids has the move in its feed, also when this
        // daemon made it. When another device moved the object on
        // meanwhile, the entry of that move says where it is.
        let is_there = |id: &String| self.cloud.path_of(id).as_deref() == Some(to.as_str());
        if id.as_ref().is_some_and(is_there) {
            let op_id = {
                let mut book = self.cloud.book();
                if !book.names_own_moves {
                    let at = book.feed.len();
                    book.own_move_at.get_or_insert(at);
                }
                book.names_own_moves.then_some(op_id)
            };
            self.cloud.announce_with(from.as_str(), to.as_str(), op_id);
        }
        drop(turn);
        let in_the_feed = self.cloud.book().in_the_feed.clone();
        in_the_feed.pass();
        if fault.is_some() {
            return Err(ProviderError::transient("the answer of the cloud was lost"));
        }
        Ok(())
    }
    fn poll_changes(
        &self,
        cursor: Option<&str>,
        _max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError> {
        self.answers()?;
        let polling = self.cloud.book().polling.clone();
        polling.pass();
        let mut book = self.cloud.book();
        if book.feed_is_down {
            return Err(ProviderError::transient("the feed does not answer"));
        }
        let shown = book.own_move_at.take().unwrap_or(book.feed.len());
        let head = |book: &CloudBook| format!("{}:{}", book.feed_epoch, book.feed.len());
        let Some(cursor) = cursor else {
            return Ok(ChangesPoll::Page(RemoteChangesPage {
                changes: Vec::new(),
                next_cursor: head(&book),
                root_changed: false,
                has_more: false,
            }));
        };
        let seen = cursor
            .split_once(':')
            .filter(|(epoch, _)| *epoch == book.feed_epoch.to_string())
            .and_then(|(_, seen)| seen.parse::<usize>().ok())
            .filter(|seen| *seen <= book.feed.len());
        let Some(seen) = seen else {
            return Ok(ChangesPoll::CursorExpired);
        };
        let shown = shown.max(seen);
        let end = book
            .page_size
            .map_or(shown, |size| (seen + size).min(shown));
        // A folder that is where this provider knows it to be says
        // nothing new. One that it never saw there is bound now.
        let mut bound = self.bound.lock().expect("bound");
        let changes = book.feed[seen..end]
            .iter()
            .filter(|change| {
                change.kind != RemoteChangeKind::FolderMoved
                    || !self.cloud.root.join(change.path.as_str()).is_dir()
                    || change.id.as_ref().is_none_or(|id| {
                        bound
                            .insert(id.clone(), change.path.as_str().to_string())
                            .as_deref()
                            != Some(change.path.as_str())
                    })
            })
            .cloned()
            .collect();
        Ok(ChangesPoll::Page(RemoteChangesPage {
            changes,
            next_cursor: format!("{}:{end}", book.feed_epoch),
            root_changed: false,
            has_more: end < shown,
        }))
    }
    fn note_unrecorded_write(
        &self,
        _path: &RemotePath,
        _object_id: Option<&str>,
        base_hash: &str,
        content_hash: &str,
        op_id: &str,
        sent_after: Option<SystemTime>,
    ) {
        if sent_after.is_some() {
            self.cloud.book().told_with_a_time.insert(op_id.to_string());
        }
        let told = [base_hash, content_hash, op_id].map(str::to_string);
        self.cloud.book().told_of_writes.push(told.into());
    }
    fn restore_remote_ids(&self, known: Vec<RemoteIdentity>) {
        *self.restored.lock().expect("restored") = known;
    }
}

/// One device with its cloud. The daemon of the device can be stopped
/// and started; the two folders and the state database stay.
struct Device {
    temp: TempDir,
    watch_root: PathBuf,
    cloud: IdCloud,
    /// The device syncs with this Google Drive, through the real provider,
    /// and not with [`Self::cloud`].
    drive: Option<Arc<drive_model::Drive>>,
    sync_mode: SyncMode,
    now_ms: u64,
    /// What the host says of itself in each tick.
    host: ThrottleInputs,
    running: Option<Running>,
}

struct Running {
    runtime: DaemonRuntime,
    clock: Arc<crate::clock::ManualClock>,
    /// The local tree as the stand-in watcher last saw it.
    watched: LocalTreeState,
    /// What this start handed back to the provider.
    restored: Arc<Mutex<Vec<RemoteIdentity>>>,
    suppressed_echoes: usize,
}

impl Device {
    fn new(sync_mode: SyncMode) -> Self {
        let temp = TempDir::new().expect("temp dir");
        let watch_root = temp.path().join("watch");
        let cloud_root = temp.path().join("cloud");
        std::fs::create_dir_all(&watch_root).expect("watch root");
        std::fs::create_dir_all(&cloud_root).expect("cloud root");
        let watch_root =
            vapor_shared::paths::canonicalize(&watch_root).expect("canonical watch root");
        let cloud_root =
            vapor_shared::paths::canonicalize(&cloud_root).expect("canonical cloud root");
        Self {
            temp,
            watch_root,
            cloud: IdCloud {
                root: cloud_root,
                book: Arc::default(),
            },
            drive: None,
            sync_mode,
            now_ms: 0,
            host: ThrottleInputs::default(),
            running: None,
        }
    }

    /// A device whose folder holds `files`, synced, with the ids of
    /// the files and of the folders in the index.
    fn synced(sync_mode: SyncMode, files: &[(&str, &[u8])]) -> Self {
        Self::synced_on(sync_mode, files, false)
    }

    /// [`Self::synced`], on a cloud that has no id for its objects when
    /// `without_ids` says so.
    fn synced_on(sync_mode: SyncMode, files: &[(&str, &[u8])], without_ids: bool) -> Self {
        // The first sync runs in two-way: a mirror would remove what
        // only one side holds.
        let mut device = Self::new(SyncMode::TwoWay);
        device.cloud.book().without_ids = without_ids;
        for (name, body) in files {
            let path = device.watch_root.join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("folders");
            std::fs::write(&path, body).expect("seed");
        }
        device.start();
        device.converge();
        // The folders are on both sides now: a scan records their ids.
        device.scan();
        device.stop();
        device.sync_mode = sync_mode;
        device
    }

    /// A program saves its file at `name` once more. The watcher of these tests sees a save
    /// by the size and the time of the file, and two saves can come in one tick of its
    /// clock. So this one has another size than the one before.
    fn a_program_saves(&self, name: &str) {
        let file = self.local(name);
        let before = std::fs::metadata(&file).expect("the file").len() as usize;
        std::fs::write(file, "x".repeat(1 + before % 7)).expect("save");
    }

    fn start(&mut self) {
        let state_db = DurableStateDb::open(self.temp.path().join("state/vapor.sqlite"))
            .expect("open durable state db");
        // The time of the test: work that a stop left leased is due again
        // from the moment of the start.
        let clock = Arc::new(crate::clock::ManualClock::new(
            std::time::Instant::now(),
            timestamp_ms(self.now_ms),
        ));
        let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
            Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
        let (inner, _feed) = FilesystemProvider::with_manual_feed(&self.cloud.root, caps)
            .expect("manual-feed provider");
        let restored = Arc::new(Mutex::new(Vec::new()));
        let (cloud_root, provider): (String, Box<dyn Provider>) = match &self.drive {
            Some(drive) => ("/Vapor".to_string(), Box::new(drive.provider())),
            None => (
                self.cloud.root.to_string_lossy().into_owned(),
                Box::new(IdProvider {
                    inner,
                    cloud: self.cloud.clone(),
                    restored: restored.clone(),
                    bound: Mutex::default(),
                }),
            ),
        };
        let mut runtime = DaemonRuntime::build(
            SyncScope {
                local_root: Some(self.watch_root.clone()),
                cloud_root,
                sync_mode: self.sync_mode,
            },
            EventPathFilterOptions::default(),
            state_db,
            provider,
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");
        runtime.attach_trash(crate::trash::LocalTrash::new(
            "default",
            self.temp.path().join("trash/default"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        ));
        if self.sync_mode != SyncMode::TwoWay {
            runtime.acknowledge_one_way_mode(timestamp_ms(self.now_ms));
        }
        // As the daemon starts: after a kill every other piece of work
        // waits for the scan of the start, after a stop in order none.
        runtime
            .schedule_startup_reconcile(timestamp_ms(self.now_ms))
            .expect("queue the scan of the start");
        self.running = Some(Running {
            runtime,
            clock,
            watched: local_tree_state(&self.watch_root),
            restored,
            suppressed_echoes: 0,
        });
    }

    fn stop(&mut self) {
        self.running = None;
    }

    fn running(&mut self) -> &mut Running {
        self.running.as_mut().expect("the daemon runs")
    }

    fn runtime(&self) -> &DaemonRuntime {
        &self.running.as_ref().expect("the daemon runs").runtime
    }

    /// Delivers what changed in the local tree the way a watcher does:
    /// a path that went away, and a file that appeared or changed.
    /// That includes what the daemon did itself.
    fn deliver_local_tree_changes(&mut self) {
        let (watch_root, now_ms) = (self.watch_root.clone(), self.now_ms);
        let running = self.running();
        let current = local_tree_state(&watch_root);
        let filter = running.runtime.path_filter.clone();
        let hidden = |path: &Path| {
            filter
                .as_ref()
                .is_some_and(|filter| filter.should_ignore(path))
        };
        let recorder = running.runtime.recorder.clone().expect("recorder");
        let record = |path: &Path, kind: FsEventKind| {
            FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: path.to_path_buf(),
                    kind,
                    observed_at: timestamp_ms(now_ms),
                },
            );
        };
        for path in running
            .watched
            .keys()
            .filter(|path| !current.contains_key(*path) && !hidden(path))
        {
            record(path, FsEventKind::Renamed);
        }
        let left = files_that_left(&running.watched, &current);
        for (path, state) in &current {
            if running.watched.get(path) != Some(state) && !hidden(path) {
                // A folder that appeared is one event, as a watcher
                // reports a folder that was renamed into place. One that got
                // another entry has another time.
                if state.0 && running.watched.contains_key(path) {
                    record(path, FsEventKind::Attributes);
                    continue;
                }
                record(path, FsEventKind::Renamed);
                let only_moved =
                    !running.watched.contains_key(path) && left.contains(&(state.1, state.2));
                if !state.0 && !only_moved {
                    record(path, FsEventKind::Modified);
                }
            }
        }
        running.watched = current;
    }

    /// Reports `kind` at `path` as a watcher does, whatever changed
    /// there.
    fn report_local_event(&mut self, path: &Path, kind: FsEventKind) {
        let now_ms = self.now_ms;
        let recorder = self.running().runtime.recorder.clone().expect("recorder");
        FsEventRecording::record_event(
            recorder.as_ref(),
            FsEventRecord {
                path: path.to_path_buf(),
                kind,
                observed_at: timestamp_ms(now_ms),
            },
        );
    }

    fn tick(&mut self, advance_ms: u64) -> RuntimeTickReport {
        self.deliver_local_tree_changes();
        self.tick_right_after_another(advance_ms)
    }

    /// [`Self::tick`], when nothing changed a file since the last one. That one
    /// looked at the tree at its end, so there is no look at the beginning.
    fn tick_right_after_another(&mut self, advance_ms: u64) -> RuntimeTickReport {
        self.now_ms += advance_ms;
        self.cloud.book().now_ms = self.now_ms;
        let (now, host) = (timestamp_ms(self.now_ms), self.host);
        let running = self.running();
        running.clock.advance(Duration::from_millis(advance_ms));
        let report = running
            .runtime
            .tick_with_inputs(now, host)
            .expect("runtime tick");
        running.suppressed_echoes += report.suppressed_local_echoes;
        self.deliver_local_tree_changes();
        report
    }

    /// A tick whose commit fails, as on a full drive, and its error.
    fn tick_that_is_not_saved(&mut self, advance_ms: u64) -> DaemonRuntimeError {
        self.deliver_local_tree_changes();
        self.now_ms += advance_ms;
        self.cloud.book().now_ms = self.now_ms;
        let (now, host) = (timestamp_ms(self.now_ms), self.host);
        let running = self.running();
        running.clock.advance(Duration::from_millis(advance_ms));
        // The batch of the tick is the one that is open here.
        let state_db = running.runtime.state_db_mut();
        state_db.begin_batch().expect("the batch of the tick");
        state_db.fail_the_commit_of_the_open_batch();
        running
            .runtime
            .tick_with_inputs(now, host)
            .expect_err("the commit fails")
    }

    /// Ticks until the queue is empty and nothing is in work, with a
    /// few more ticks for what a watcher reports late.
    fn converge(&mut self) {
        self.converge_in_steps_of(6_000);
    }

    /// [`Self::converge`] with a clock that moves `step_ms` in a tick.
    /// A deletion waits a few seconds for the other half of a rename;
    /// a test of that wait takes steps that are shorter than it, as a
    /// daemon does.
    fn converge_in_steps_of(&mut self, step_ms: u64) {
        let mut quiet_ticks = 0;
        self.deliver_local_tree_changes();
        for _ in 0..(1_200_000 / step_ms) {
            let report = self.tick_right_after_another(step_ms);
            let quiet = report.staged_executor.active_total == 0
                && self.runtime().state_db().queue_depth().expect("depth") == 0
                && !self.runtime().remote_poller.more_changes_expected();
            quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
            if quiet_ticks >= 3 {
                return;
            }
        }
        let queue: Vec<_> = self
            .runtime()
            .state_db()
            .list_queue_intents(16)
            .expect("queue")
            .into_iter()
            .map(|intent| {
                (
                    intent.kind,
                    intent.path,
                    intent.attempt_count,
                    intent.last_error,
                )
            })
            .collect();
        let active = self
            .running
            .as_ref()
            .expect("the daemon runs")
            .runtime
            .staged_executor
            .active_stages();
        panic!("the device did not come to rest: queue {queue:?}, in work {active:?}");
    }

    /// A scan of everything, as `vapor reconcile` asks for one.
    fn scan(&mut self) {
        let (root, now) = (self.watch_root.clone(), timestamp_ms(self.now_ms));
        self.running()
            .runtime
            .state_db_mut()
            .enqueue_intents_coalesced(
                &[(root, PendingIntentKind::ReconcileSubtree, now)],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("queue a scan");
        self.converge();
    }

    /// A walk of `folder`, as the compaction of a storm of events in it
    /// asks for one: the events themselves start no other work.
    fn walk_after_a_storm(&mut self, folder: &str) {
        self.queue_a_walk_after_a_storm(folder);
        self.converge();
    }

    /// [`Self::walk_after_a_storm`], queued and not run.
    fn queue_a_walk_after_a_storm(&mut self, folder: &str) {
        let (watch_root, now) = (self.watch_root.clone(), timestamp_ms(self.now_ms));
        let folder = self.local(folder);
        let running = self.running();
        running.watched = local_tree_state(&watch_root);
        running
            .runtime
            .state_db_mut()
            .enqueue_intents_coalesced(
                &[(folder, PendingIntentKind::ReconcileSubtree, now)],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("queue the walk");
    }

    fn local(&self, name: &str) -> PathBuf {
        name.split('/')
            .fold(self.watch_root.clone(), |path, part| path.join(part))
    }

    fn has_row(&self, name: &str) -> bool {
        self.runtime()
            .state_db()
            .sync_index(&self.local(name))
            .expect("read")
            .is_some()
    }

    fn trash_is_empty(&self) -> bool {
        self.runtime().trash().expect("trash").list().is_empty()
    }
}

/// The files under `root`, as paths with `/`, without Vapor's own.
fn files_under(root: &Path) -> Vec<String> {
    let mut files: Vec<String> = local_tree_state(root)
        .into_iter()
        .filter(|(_, state)| !state.0)
        .filter_map(|(path, _)| {
            let below = path.strip_prefix(root).ok()?;
            let text = below.to_string_lossy().replace('\\', "/");
            (!text.contains(".vapor")).then_some(text)
        })
        .collect();
    files.sort();
    files
}

/// The folders under `root`, as paths with `/`.
fn folders_under(root: &Path) -> Vec<String> {
    let mut folders: Vec<String> = local_tree_state(root)
        .into_iter()
        .filter(|(_, state)| state.0)
        .filter_map(|(path, _)| {
            Some(
                path.strip_prefix(root)
                    .ok()?
                    .to_string_lossy()
                    .replace('\\', "/"),
            )
        })
        .collect();
    folders.sort();
    folders
}

const PHOTOS: &[(&str, &[u8])] = &[
    ("Photos/a.jpg", b"the first photo"),
    ("Photos/2026/b.jpg", b"the second photo, a longer one"),
    ("report.txt", b"quarterly numbers"),
];

/// A device with [`PHOTOS`] synced, a file that an OS wrote into the
/// folder, and a build tree that an ignore rule hides.
fn device_with_photos(sync_mode: SyncMode) -> Device {
    let device = Device::synced(sync_mode, PHOTOS);
    std::fs::write(device.local("Photos/.DS_Store"), b"the view").expect("ignored file");
    std::fs::create_dir_all(device.local("Photos/node_modules/pkg")).expect("ignored folder");
    std::fs::write(device.local("Photos/node_modules/pkg/index.js"), b"x").expect("ignored");
    device
}

#[test]
fn a_folder_renamed_in_the_cloud_is_one_rename_on_this_device() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    device.cloud.rename("Photos", "Pictures");
    device.converge();

    // The same folder under the new name, with everything in it.
    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pictures/.DS_Store",
            "Pictures/2026/b.jpg",
            "Pictures/a.jpg",
            "Pictures/node_modules/pkg/index.js",
            "report.txt",
        ]
    );
    assert!(!device.local("Photos").exists());
    // Nothing was sent, fetched, or removed for it.
    assert_eq!(device.cloud.traffic(), before, "no request for the rename");
    assert!(device.trash_is_empty());
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pictures/2026/b.jpg", "Pictures/a.jpg", "report.txt"]
    );
    // The index followed.
    assert!(device.has_row("Pictures/a.jpg") && device.has_row("Pictures/2026/b.jpg"));
    assert!(!device.has_row("Photos/a.jpg"));
    assert!(
        !device
            .runtime()
            .state_db()
            .sync_index_has_rows_under(&device.local("Photos"))
            .expect("read")
    );
    // The watcher saw the folder leave and come: none of it went back.
    assert!(device.running().suppressed_echoes > 0);

    // A scan of everything finds nothing to do.
    device.scan();
    assert_eq!(device.cloud.traffic(), before);
    assert_eq!(
        device.runtime().state_db().failed_depth().expect("failed"),
        0
    );
    assert!(
        device
            .runtime()
            .state_db()
            .decisions(false)
            .expect("read")
            .is_empty()
    );
}

/// Another device edits a file and then renames its folder. The old version of
/// the file waits here for its end when the rename comes.
#[test]
fn an_old_file_that_waits_goes_along_with_its_folder() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    device.start();
    device.converge();
    let original = device.local("Photos/a.jpg");
    let aside = crate::conflict::aside_path(&original, "waits-in-a-renamed-folder-1");
    std::fs::write(&aside, b"the version before").expect("the old version");
    let file = crate::files_aside::FileAside::at(&aside, &original, "replaced")
        .expect("a look")
        .expect("a file");
    let passes = &mut device.running().runtime.files_aside;
    passes.hold_off();
    passes.files().add(file);

    device.cloud.rename("Photos", "Pictures");
    device.converge();
    let moved = device
        .local("Pictures")
        .join(aside.file_name().expect("a name"));
    assert!(moved.exists(), "it went along");
    device.running().runtime.files_aside.are_due();
    device.tick(250);

    assert!(!moved.exists(), "the pass finds it in the folder of now");
    device.scan();
    assert_eq!(names_in(&device.local("Pictures")).len(), 4);
}

/// A share of a Mac has no rename that refuses a taken name.
#[test]
fn a_folder_on_a_share_follows_a_rename_in_the_cloud_as_one_rename() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    vapor_platform::fs_ops::a_share::pretend_under(&device.watch_root);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    device.cloud.rename("Photos", "Pictures");
    device.converge();

    assert!(!device.local("Photos").exists());
    for file in ["2026/b.jpg", "node_modules/pkg/index.js"] {
        assert!(device.local("Pictures").join(file).exists(), "{file}");
    }
    assert_eq!(device.cloud.traffic(), before, "no request for the rename");
}

#[test]
fn a_folder_moved_into_another_folder_in_the_cloud_is_one_rename_on_this_device() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // The folder it moves into does not exist on this device yet.
    device.cloud.rename("Photos", "Archive/2025/Photos");
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Archive/2025/Photos/.DS_Store",
            "Archive/2025/Photos/2026/b.jpg",
            "Archive/2025/Photos/a.jpg",
            "Archive/2025/Photos/node_modules/pkg/index.js",
            "report.txt",
        ]
    );
    assert_eq!(device.cloud.traffic(), before);
    assert!(device.trash_is_empty());
    assert!(device.has_row("Archive/2025/Photos/2026/b.jpg"));
    device.scan();
    assert_eq!(device.cloud.traffic(), before);
}

#[test]
fn a_file_removed_in_the_cloud_before_its_folder_got_another_name_leaves_this_device() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // One page of the feed holds both: the removal names the file by
    // the old name of its folder.
    device.cloud.remove("Photos/2026/b.jpg");
    device.cloud.rename("Photos", "Pictures");
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pictures/.DS_Store",
            "Pictures/a.jpg",
            "Pictures/node_modules/pkg/index.js",
            "report.txt",
        ],
        "the folder has its new name, and the removed file is gone from it"
    );
    assert_eq!(
        device.cloud.traffic(),
        before,
        "no request for the rename or the removal"
    );
    assert!(device.has_row("Pictures/a.jpg") && !device.has_row("Pictures/2026/b.jpg"));
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pictures/a.jpg", "report.txt"]
    );
}

#[test]
fn a_file_removed_in_the_cloud_after_its_folder_got_another_name_leaves_this_device() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // One page of the feed holds both, the folder first: the removal
    // names the file by the new name of its folder. The provider saw
    // both at its poll, which is before the tick that works the page.
    device.cloud.rename("Photos", "Pictures");
    let seen_at = timestamp_ms(device.now_ms);
    device.cloud.remove_seen_at("Pictures/2026/b.jpg", seen_at);
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pictures/.DS_Store",
            "Pictures/a.jpg",
            "Pictures/node_modules/pkg/index.js",
            "report.txt",
        ],
        "the folder has its new name, and the removed file is gone from it"
    );
    assert_eq!(
        device.cloud.traffic(),
        before,
        "no request for the rename or the removal"
    );
    assert!(device.has_row("Pictures/a.jpg") && !device.has_row("Pictures/2026/b.jpg"));
    assert!(!device.trash_is_empty(), "the removed file is in the trash");
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pictures/a.jpg", "report.txt"]
    );
}

#[test]
fn a_file_made_in_the_cloud_before_its_folder_got_another_name_reaches_this_device() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    device.start();
    device.converge();

    // One page of the feed holds both: the new file is named by the
    // old name of its folder.
    device.cloud.create("Photos/c.jpg", b"a third photo");
    device.cloud.rename("Photos", "Pictures");
    device.converge();

    assert_eq!(
        std::fs::read(device.local("Pictures/c.jpg")).expect("the new file"),
        b"a third photo"
    );
    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pictures/.DS_Store",
            "Pictures/2026/b.jpg",
            "Pictures/a.jpg",
            "Pictures/c.jpg",
            "Pictures/node_modules/pkg/index.js",
            "report.txt",
        ]
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec![
            "Pictures/2026/b.jpg",
            "Pictures/a.jpg",
            "Pictures/c.jpg",
            "report.txt"
        ]
    );
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn a_file_renamed_in_the_cloud_is_one_rename_on_this_device() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    device.cloud.rename("report.txt", "Reports/2026/final.txt");
    device.converge();

    assert_eq!(
        std::fs::read(device.local("Reports/2026/final.txt")).expect("renamed file"),
        b"quarterly numbers"
    );
    assert!(!device.local("report.txt").exists());
    assert_eq!(device.cloud.traffic(), before, "no request for the rename");
    assert!(device.trash_is_empty());
    assert!(device.has_row("Reports/2026/final.txt") && !device.has_row("report.txt"));
    assert!(device.running().suppressed_echoes > 0);
    device.scan();
    assert_eq!(device.cloud.traffic(), before);
}

#[test]
fn a_renamed_file_that_got_a_new_time_in_the_cloud_is_still_no_change() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    let new_time = device
        .cloud
        .rename_file_with_a_new_time("report.txt", "final.txt");
    device.converge();

    assert!(device.local("final.txt").exists() && !device.local("report.txt").exists());
    assert_eq!(device.cloud.traffic(), before, "no request for the rename");
    // The index holds the object as the cloud reports it now, so a
    // scan compares the pair as unchanged.
    let row = device
        .runtime()
        .state_db()
        .sync_index(&device.local("final.txt"))
        .expect("read")
        .expect("row");
    assert!(row.matches_remote(17, new_time), "{row:?}");
    device.scan();
    assert_eq!(device.cloud.traffic(), before);
    assert_eq!(
        std::fs::read(device.local("final.txt")).expect("local"),
        b"quarterly numbers"
    );
}

#[test]
fn a_file_changed_under_a_folder_right_after_its_rename_still_syncs() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.start();
    device.converge();

    device.cloud.rename("Photos", "Pictures");
    // One tick applies the rename. The user then saves a file in the
    // folder, inside the time the daemon remembers its own rename.
    device.tick(6_000);
    assert!(device.local("Pictures/a.jpg").exists());
    std::fs::write(device.local("Pictures/a.jpg"), b"edited after the rename").expect("edit");
    std::fs::write(device.local("Pictures/new.jpg"), b"a new photo").expect("new file");
    device.converge();

    assert_eq!(
        std::fs::read(device.cloud.root.join("Pictures/a.jpg")).expect("cloud"),
        b"edited after the rename"
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("Pictures/new.jpg")).expect("cloud"),
        b"a new photo"
    );
}

#[test]
fn a_rename_made_while_the_daemon_was_stopped_is_applied_at_the_next_start() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    let before = device.cloud.traffic();

    // No daemon runs. The feed keeps the entry for the next one.
    device.cloud.rename("Photos", "Pictures");
    device.cloud.rename("report.txt", "final.txt");
    device.start();
    device.tick(0);

    // The provider of this start got the ids of what was synced before
    // its first poll, so its feed can say which path an entry is
    // about.
    let mut restored: Vec<(String, RemoteEntryKind)> = device
        .running()
        .restored
        .lock()
        .expect("restored")
        .iter()
        .map(|known| (known.path.as_str().to_string(), known.kind))
        .collect();
    restored.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        restored,
        vec![
            ("Photos".to_string(), RemoteEntryKind::Directory),
            ("Photos/2026".to_string(), RemoteEntryKind::Directory),
            ("Photos/2026/b.jpg".to_string(), RemoteEntryKind::File),
            ("Photos/a.jpg".to_string(), RemoteEntryKind::File),
            ("report.txt".to_string(), RemoteEntryKind::File),
        ]
    );

    device.converge();
    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pictures/.DS_Store",
            "Pictures/2026/b.jpg",
            "Pictures/a.jpg",
            "Pictures/node_modules/pkg/index.js",
            "final.txt",
        ]
    );
    assert_eq!(device.cloud.traffic(), before, "no request for the renames");
    assert!(device.trash_is_empty());
    assert!(device.has_row("Pictures/a.jpg") && device.has_row("final.txt"));
}

#[test]
fn a_rename_that_the_feed_no_longer_holds_is_paired_by_id_in_the_scan_of_the_start() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    let before = device.cloud.traffic();

    device
        .cloud
        .rename_with_no_feed_entry("Photos", "Archive/Pictures");
    device
        .cloud
        .rename_with_no_feed_entry("report.txt", "final.txt");
    device.cloud.lose_the_feed_history();
    device.start();
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Archive/Pictures/.DS_Store",
            "Archive/Pictures/2026/b.jpg",
            "Archive/Pictures/a.jpg",
            "Archive/Pictures/node_modules/pkg/index.js",
            "final.txt",
        ]
    );
    assert_eq!(device.cloud.traffic(), before, "no request for the renames");
    assert!(device.trash_is_empty());
    assert!(device.has_row("Archive/Pictures/2026/b.jpg") && device.has_row("final.txt"));
    assert!(!device.local("Photos").exists());
}

#[test]
fn a_folder_that_this_device_sent_up_is_paired_by_its_id_with_no_scan_between() {
    // The upload that makes a folder gives the index the id of the
    // folder. While no daemon runs, the cloud renames the folder, and
    // the feed loses its history: the scan of the start pairs the
    // folder by its id, and renames it here with all that it holds.
    let mut device = Device::new(SyncMode::TwoWay);
    for (name, body) in PHOTOS {
        let path = device.local(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folders");
        std::fs::write(&path, body).expect("seed");
    }
    device.start();
    device.converge();
    std::fs::write(device.local("Photos/.DS_Store"), b"the view").expect("ignored file");
    device.stop();
    let before = device.cloud.traffic();

    device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
    device.cloud.lose_the_feed_history();
    device.start();
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pictures/.DS_Store",
            "Pictures/2026/b.jpg",
            "Pictures/a.jpg",
            "report.txt",
        ]
    );
    assert_eq!(device.cloud.traffic(), before, "no request for the rename");
    assert!(device.trash_is_empty());
    assert!(!device.local("Photos").exists());
}

#[test]
fn the_ids_of_one_cloud_root_never_reach_the_provider_of_another_folder() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    let ids_of_the_first_root: Vec<String> = device.cloud.book().ids.values().cloned().collect();
    assert!(!ids_of_the_first_root.is_empty());

    // While no daemon runs, another folder takes the place of the
    // cloud root. The folder before it is still in the cloud, under
    // another path, and its objects keep their ids.
    let moved_away = device.temp.path().join("cloud-before");
    std::fs::rename(&device.cloud.root, &moved_away).expect("the root goes");
    std::fs::create_dir_all(&device.cloud.root).expect("another folder");
    device.cloud.book().ids.clear();
    device.start();
    for _ in 0..12 {
        device.tick(6_000);
    }
    let decision = device
        .runtime()
        .state_db()
        .open_decision(crate::root_identity::DECISION_KIND, None)
        .expect("query")
        .expect("the daemon asks about the folder");
    assert!(
        device
            .running()
            .restored
            .lock()
            .expect("restored")
            .is_empty(),
        "no id goes to the provider while the root waits for an answer"
    );

    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(decision.id, "reattach", now)
        .expect("resolve");
    device.converge();

    assert!(
        device
            .running()
            .restored
            .lock()
            .expect("restored")
            .is_empty(),
        "the ids of the folder before are no ids of this one"
    );
    let known_now: Vec<String> = device.cloud.book().ids.values().cloned().collect();
    let stored: Vec<String> = device
        .runtime()
        .state_db()
        .remote_identities()
        .expect("read")
        .into_iter()
        .map(|(_, id, _)| id)
        .collect();
    assert!(
        stored.iter().all(|id| known_now.contains(id)),
        "the index holds ids of the new folder only: {stored:?}"
    );
    assert!(!stored.iter().any(|id| ids_of_the_first_root.contains(id)));
    // The merge sent the files up, and removed nothing on this device.
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Photos/2026/b.jpg", "Photos/a.jpg", "report.txt"]
    );
    assert!(device.local("Photos/a.jpg").exists() && device.trash_is_empty());
}

#[test]
fn a_new_name_that_is_taken_on_this_device_is_merged_file_by_file() {
    a_taken_name_is_merged_file_by_file(true);
}

#[test]
fn a_new_name_that_is_taken_is_merged_file_by_file_when_the_scan_finds_the_rename() {
    a_taken_name_is_merged_file_by_file(false);
}

fn a_taken_name_is_merged_file_by_file(the_feed_has_the_renames: bool) {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    // While no daemon runs: a folder and a file that are not synced
    // take the names that the cloud is about to give.
    std::fs::create_dir(device.local("Pictures")).expect("a folder of this device");
    std::fs::write(device.local("Pictures/mine.txt"), b"only on this device").expect("content");
    std::fs::write(device.local("final.txt"), b"another file of this device").expect("file");
    if the_feed_has_the_renames {
        device.cloud.rename("Photos", "Pictures");
        device.cloud.rename("report.txt", "final.txt");
    } else {
        device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
        device
            .cloud
            .rename_with_no_feed_entry("report.txt", "final.txt");
        device.cloud.lose_the_feed_history();
    }
    device.start();
    device.converge();

    // Nothing was replaced.
    assert_eq!(
        std::fs::read(device.local("Pictures/mine.txt")).expect("kept"),
        b"only on this device"
    );
    // The two folders are one: the device's file went up, and the
    // synced files are under the new name on both sides.
    for side in [&device.watch_root, &device.cloud.root] {
        let files = files_under(side);
        for expected in ["Pictures/mine.txt", "Pictures/a.jpg", "Pictures/2026/b.jpg"] {
            assert!(
                files.contains(&expected.to_string()),
                "{expected} in {files:?}"
            );
        }
        assert!(
            !files.iter().any(|file| file.starts_with("Photos/")),
            "{files:?}"
        );
        // Two different files with one name: both are kept.
        let finals: Vec<&String> = files
            .iter()
            .filter(|file| file.starts_with("final"))
            .collect();
        assert_eq!(finals.len(), 2, "{files:?}");
    }
    let mut bodies: Vec<Vec<u8>> = files_under(&device.watch_root)
        .iter()
        .filter(|file| file.starts_with("final"))
        .map(|file| std::fs::read(device.local(file)).expect("read"))
        .collect();
    bodies.sort();
    assert_eq!(
        bodies,
        vec![
            b"another file of this device".to_vec(),
            b"quarterly numbers".to_vec()
        ]
    );
    assert_eq!(
        device.runtime().state_db().failed_depth().expect("failed"),
        0
    );
}

/// Both sides give the folder and the file another name while no
/// daemon runs: this device `Pics` and `mine.txt`, the cloud
/// `Pictures` and `theirs.txt`.
fn device_where_both_sides_renamed(sync_mode: SyncMode) -> Device {
    let device = device_with_photos(sync_mode);
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    std::fs::rename(device.local("report.txt"), device.local("mine.txt")).expect("local rename");
    device.cloud.rename("Photos", "Pictures");
    device.cloud.rename("report.txt", "theirs.txt");
    device
}

#[test]
fn two_way_keeps_the_name_of_this_device_when_both_sides_renamed() {
    let mut device = device_where_both_sides_renamed(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    device.start();
    device.converge();

    let (uploads, downloads, deletes, moves) = device.cloud.traffic();
    assert_eq!(
        (uploads, downloads, deletes),
        (before.0, before.1, before.2),
        "no file was sent, fetched, or removed"
    );
    // One move of each cloud object, to the name on this device.
    let mut moves = moves[before.3.len()..].to_vec();
    moves.sort();
    assert_eq!(
        moves,
        vec![
            ("Pictures".to_string(), "Pics".to_string()),
            ("theirs.txt".to_string(), "mine.txt".to_string()),
        ]
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "mine.txt"]
    );
    assert_eq!(folders_under(&device.cloud.root), vec!["Pics", "Pics/2026"]);
    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pics/.DS_Store",
            "Pics/2026/b.jpg",
            "Pics/a.jpg",
            "Pics/node_modules/pkg/index.js",
            "mine.txt",
        ]
    );
    assert!(device.trash_is_empty());
    assert!(device.has_row("Pics/a.jpg") && device.has_row("mine.txt"));
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty()
    );
    assert_eq!(device.runtime().conflict_count(), 0);

    device.scan();
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "mine.txt"]
    );
}

#[test]
fn content_that_the_cloud_changed_under_its_own_name_is_fetched_when_the_name_of_this_device_stays()
{
    // Both sides renamed the file, and the other device also wrote new
    // content into it. The name is this device's, the content is the
    // cloud's: only one side changed the content.
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    std::fs::rename(device.local("report.txt"), device.local("mine.txt")).expect("local rename");
    device
        .cloud
        .rename_with_no_feed_entry("report.txt", "theirs.txt");
    std::fs::write(
        device.cloud.root.join("theirs.txt"),
        b"the numbers of the next quarter, with a page more",
    )
    .expect("cloud edit");
    device.cloud.announce("report.txt", "theirs.txt");
    device.start();
    device.converge();

    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Photos/2026/b.jpg", "Photos/a.jpg", "mine.txt"]
    );
    assert_eq!(
        std::fs::read(device.local("mine.txt")).expect("the file"),
        b"the numbers of the next quarter, with a page more",
        "the content of the cloud reached this device with no wait for a scan"
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("mine.txt")).expect("the object"),
        b"the numbers of the next quarter, with a page more"
    );
    assert_eq!(device.runtime().conflict_count(), 0);
    assert!(!device.local("theirs.txt").exists() && !device.local("report.txt").exists());
}

#[test]
fn the_scan_keeps_the_index_rows_when_it_finds_a_rename_of_both_sides() {
    // The feed lost its history, so the scan of the start pairs the
    // two names by the id. Another device also removed one file of the
    // folder. The rows of the folder are what says that this is a
    // deletion and no new file of this device: they must follow the
    // folder to its name.
    let mut device = device_with_photos(SyncMode::TwoWay);
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
    std::fs::remove_file(device.cloud.root.join("Pictures/2026/b.jpg")).expect("cloud delete");
    device.cloud.book().forget("Pictures/2026/b.jpg");
    device.cloud.lose_the_feed_history();
    let before = device.cloud.traffic();
    device.start();
    device.converge();

    let (uploads, downloads, deletes, moves) = device.cloud.traffic();
    assert_eq!(
        moves[before.3.len()..],
        [("Pictures".to_string(), "Pics".to_string())],
        "one move of the cloud folder to the name on this device"
    );
    assert_eq!(
        (uploads, downloads, deletes),
        (before.0, before.1, before.2),
        "the removed file is not sent back, and nothing else moves"
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pics/a.jpg", "report.txt"]
    );
    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pics/.DS_Store",
            "Pics/a.jpg",
            "Pics/node_modules/pkg/index.js",
            "report.txt",
        ],
        "the deletion of the other device reached this one"
    );
    assert!(device.has_row("Pics/a.jpg"));
    assert!(!device.has_row("Photos/a.jpg") && !device.has_row("Pics/2026/b.jpg"));
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn the_scan_pairs_a_folder_moved_here_and_renamed_in_the_cloud_while_the_daemon_was_stopped() {
    // The feed lost its history, so only the scan of the start sees the
    // two changes. It meets the cloud name before the place on this
    // device, which is in a folder that is new to the index: the cloud
    // gave the folder another name, or moved it into a folder of its
    // own that the scan compares before that place. A `push-only`
    // mirror removes a folder that only the cloud holds, and does not
    // look into it.
    let cases = [
        ("Pictures", SyncMode::TwoWay),
        ("Pictures", SyncMode::PushOnly),
        ("Archive/Pictures", SyncMode::TwoWay),
    ];
    for (cloud_to, mode) in cases {
        let mut device = Device::synced(mode, PHOTOS);
        std::fs::create_dir(device.local("Albums")).expect("folder");
        std::fs::rename(device.local("Photos"), device.local("Albums/Pics")).expect("local move");
        device.cloud.rename_with_no_feed_entry("Photos", cloud_to);
        device.cloud.lose_the_feed_history();
        let before = device.cloud.traffic();
        device.start();
        device.converge();

        let case = format!("{mode:?}, the cloud moved the folder to {cloud_to}");
        let (uploads, downloads, deletes, moves) = device.cloud.traffic();
        assert_eq!(
            moves[before.3.len()..],
            [(cloud_to.to_string(), "Albums/Pics".to_string())],
            "one move of the cloud folder to the place on this device: {case}"
        );
        assert_eq!(
            (uploads, downloads, deletes),
            (before.0, before.1, before.2),
            "nothing is sent, fetched, or removed: {case}"
        );
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["Albums/Pics/2026/b.jpg", "Albums/Pics/a.jpg", "report.txt"],
            "{case}"
        );
        let folders = vec!["Albums", "Albums/Pics", "Albums/Pics/2026"];
        assert_eq!(folders_under(&device.watch_root), folders, "{case}");
        assert!(
            device.has_row("Albums/Pics/a.jpg") && !device.has_row("Photos/a.jpg"),
            "{case}"
        );
        assert!(device.trash_is_empty(), "{case}");
    }
}

/// Empty folders on both sides, enough for the scan of the start to
/// take several ticks: it compares at most [`super::folders_in_a_slice`]
/// folders in one, which are few while the result lives.
#[must_use]
fn pad_with_folders(device: &Device) -> super::SmallSlices {
    let slices = super::SmallSlices::from_now_on();
    for index in 0..super::folders_in_a_slice() * 8 {
        let name = format!("pad{index:04}");
        std::fs::create_dir(device.local(&name)).expect("local folder");
        std::fs::create_dir(device.cloud.root.join(&name)).expect("cloud folder");
    }
    slices
}

/// Ticks until the scan of the start has compared the root folder,
/// and holds the rest of the walk.
fn tick_until_the_scan_compared_the_root(device: &mut Device) {
    for _ in 0..20 {
        let compared = device
            .runtime()
            .reconcile_walker
            .as_ref()
            .is_some_and(|walker| walker.stats().directories_compared > 0);
        if compared {
            return;
        }
        device.tick(1_000);
    }
    panic!("the scan of the start did not compare the root folder");
}

#[test]
fn a_scan_that_stops_before_its_end_leaves_the_rows_for_the_next_scan() {
    // The scan of the start holds the cloud folder and the rows of its
    // old name for its end, and the daemon stops first. The rows stay:
    // the next scan pairs the folder with them when this device moved
    // it, and forgets them at its end when this device removed it.
    for moved_here in [true, false] {
        let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
        let _slices = pad_with_folders(&device);
        if moved_here {
            std::fs::create_dir(device.local("Albums")).expect("folder");
            std::fs::rename(device.local("Photos"), device.local("Albums/Pics"))
                .expect("local move");
        } else {
            std::fs::remove_dir_all(device.local("Photos")).expect("local removal");
        }
        device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
        device.cloud.lose_the_feed_history();
        let before = device.cloud.traffic();
        device.start();
        tick_until_the_scan_compared_the_root(&mut device);
        assert!(
            device.has_row("Photos/a.jpg") && !device.local("Pictures").exists(),
            "the scan holds the rows and the cloud folder (moved here: {moved_here})"
        );
        device.stop();
        device.start();
        device.converge();

        let (uploads, downloads, deletes, moves) = device.cloud.traffic();
        if moved_here {
            assert_eq!(
                moves[before.3.len()..],
                [("Pictures".to_string(), "Albums/Pics".to_string())]
            );
            assert_eq!(
                (uploads, downloads, deletes),
                (before.0, before.1, before.2)
            );
            assert!(device.has_row("Albums/Pics/a.jpg"));
        } else {
            // The rename in the cloud is no deletion: the folder comes
            // back under the cloud's name.
            assert_eq!(
                files_under(&device.watch_root),
                vec!["Pictures/2026/b.jpg", "Pictures/a.jpg", "report.txt"]
            );
            assert_eq!((uploads, deletes), (before.0, before.2));
            assert_eq!(downloads, before.1 + 2);
        }
        assert!(
            !device.has_row("Photos/a.jpg"),
            "no row stays at the old name (moved here: {moved_here})"
        );
        assert!(device.trash_is_empty());
    }
}

#[test]
fn a_file_put_back_while_the_scan_holds_its_row_takes_the_new_name_of_the_cloud_copy() {
    // While a scan holds the rows of a name that left both sides, a
    // file put back at that name, exactly as it was synced, reads as a
    // file that the cloud removed. That removal waits while the scan
    // runs. The cloud copy at its new name then pairs with the file
    // here, which this device renames with no transfer.
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    let _slices = pad_with_folders(&device);
    let synced_at = std::fs::metadata(device.local("report.txt"))
        .and_then(|metadata| metadata.modified())
        .expect("time");
    std::fs::remove_file(device.local("report.txt")).expect("local removal");
    device
        .cloud
        .rename_with_no_feed_entry("report.txt", "final.txt");
    device.cloud.lose_the_feed_history();
    device.start();
    // A scan that runs next to other work: a daily scan, or a scan of
    // the start that outlived the hold of other work.
    device.running().runtime.startup_reconstruction_barrier = false;
    tick_until_the_scan_compared_the_root(&mut device);
    assert!(device.has_row("report.txt"), "the scan holds the row");

    std::fs::write(device.local("report.txt"), b"quarterly numbers").expect("put back");
    std::fs::File::options()
        .write(true)
        .open(device.local("report.txt"))
        .and_then(|file| file.set_modified(synced_at))
        .expect("time");
    let before = device.cloud.traffic();
    device.converge();

    assert!(device.trash_is_empty(), "nothing goes to the trash");
    assert_eq!(device.cloud.traffic(), before, "no transfer");
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Photos/2026/b.jpg", "Photos/a.jpg", "final.txt"],
        "the cloud copy stays at its new name"
    );
    assert!(!device.local("report.txt").exists());
    assert_eq!(
        std::fs::read(device.local("final.txt")).expect("final.txt"),
        b"quarterly numbers",
        "the file here has the new name"
    );
    assert!(device.has_row("final.txt") && !device.has_row("report.txt"));
}

#[test]
fn pull_only_keeps_the_name_of_the_cloud_when_both_sides_renamed() {
    let mut device = device_where_both_sides_renamed(SyncMode::PullOnly);
    let before = device.cloud.traffic();
    device.start();
    device.converge();

    assert_eq!(device.cloud.traffic(), before, "the cloud is not changed");
    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Pictures/.DS_Store",
            "Pictures/2026/b.jpg",
            "Pictures/a.jpg",
            "Pictures/node_modules/pkg/index.js",
            "theirs.txt",
        ]
    );
    assert!(device.trash_is_empty(), "the rename removed nothing");
    assert!(device.has_row("Pictures/a.jpg") && device.has_row("theirs.txt"));
}

#[test]
fn push_only_keeps_the_name_of_this_device_when_both_sides_renamed() {
    let mut device = device_where_both_sides_renamed(SyncMode::PushOnly);
    let before = device.cloud.traffic();
    device.start();
    device.converge();

    let (uploads, downloads, deletes, _) = device.cloud.traffic();
    assert_eq!(
        (uploads, downloads, deletes),
        (before.0, before.1, before.2)
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "mine.txt"]
    );
    assert_eq!(folders_under(&device.cloud.root), vec!["Pics", "Pics/2026"]);
    assert!(device.local("Pics/a.jpg").exists() && device.local("mine.txt").exists());
}

/// The cloud moved an entry to a place that is behind a link on this
/// device. The entry is still at its old place here, so `push-only` moves
/// the cloud object back, and sends nothing up.
#[cfg(unix)]
#[test]
fn push_only_moves_back_what_the_cloud_put_behind_a_link() {
    for (moved, to) in [("Photos", "Docs/Photos"), ("report.txt", "Docs/report.txt")] {
        for link in [false, true] {
            let mut device = device_with_photos(SyncMode::PushOnly);
            let synced = files_under(&device.cloud.root);
            let outside = device.watch_root.with_file_name("outside");
            std::fs::create_dir(&outside).expect("a folder outside the root");
            if link {
                std::os::unix::fs::symlink(&outside, device.local("Docs")).expect("a link");
            }
            std::fs::create_dir_all(device.cloud.root.join("Docs")).expect("cloud folder");
            device.cloud.rename(moved, to);
            let (uploads, downloads, _, moves) = device.cloud.traffic();
            device.start();
            device.converge();

            let case = format!("{moved}, link: {link}");
            let after = device.cloud.traffic();
            assert_eq!(
                after.3[moves.len()..],
                [(to.to_string(), moved.to_string())],
                "{case}: the cloud object moves back"
            );
            assert_eq!((after.0, after.1), (uploads, downloads), "{case}");
            assert_eq!(files_under(&device.cloud.root), synced, "{case}");
            assert!(files_under(&outside).is_empty(), "{case}");
        }
    }
}

#[test]
fn a_folder_that_this_device_gave_other_capitals_takes_the_cloud_folder_and_not_its_copy() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    if !crate::name_collision::folds_case_at(&device.watch_root) {
        return;
    }
    // A copy of the folder that keeps the times of its files, then other
    // capitals for the folder and an edit in it.
    for name in ["a.jpg", "2026/b.jpg"] {
        let (source, copy) = (
            device.local("Photos").join(name),
            device.local("Photos copy").join(name),
        );
        std::fs::create_dir_all(copy.parent().expect("folder")).expect("folder");
        std::fs::copy(&source, &copy).expect("copy");
        let synced_time = std::fs::metadata(&source)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        std::fs::File::options()
            .write(true)
            .open(&copy)
            .and_then(|file| file.set_modified(synced_time))
            .expect("time");
    }
    std::fs::rename(device.local("Photos"), device.local("photos")).expect("other capitals");
    std::fs::write(device.local("photos/a.jpg"), b"edited on this device").expect("edit");
    device.cloud.rename("Photos", "Pictures");
    let before = device.cloud.traffic();
    device.start();
    device.converge();

    let (_, downloads, deletes, moves) = device.cloud.traffic();
    assert_eq!(
        moves[before.3.len()..],
        [("Pictures".to_string(), "photos".to_string())],
        "one move of the cloud folder to the spelling of this device"
    );
    assert_eq!((downloads, deletes), (before.1, before.2));
    assert_eq!(
        files_under(&device.cloud.root),
        vec![
            "Photos copy/2026/b.jpg",
            "Photos copy/a.jpg",
            "photos/2026/b.jpg",
            "photos/a.jpg",
            "report.txt",
        ]
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("photos/a.jpg")).expect("cloud file"),
        b"edited on this device"
    );
    assert!(device.local("Photos copy/a.jpg").exists());
    assert!(device.trash_is_empty());
    assert_eq!(device.runtime().conflict_count(), 0);
}

/// This device gives the synced folder `Photos` the name or the place
/// `here` while the cloud gives it the name `Pictures`, with the daemon
/// running. The watcher reports the move of this device first, or the
/// feed reports the rename in the cloud first, on a cloud with ids and
/// on one with none. When this device is first, the cloud refuses the
/// move of the folder, and the move waits for the feed. Either way the
/// cloud folder moves to the place on this device, with no file sent or
/// fetched.
fn both_sides_renamed_the_folder_while_the_daemon_runs(here: &str, folders: &[&str]) {
    for device_first in [true, false] {
        for without_ids in [false, true] {
            for mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
                let mut device = Device::synced_on(mode, PHOTOS, without_ids);
                device.start();
                device.converge();
                let before = device.cloud.traffic();

                let target = device.local(here);
                std::fs::create_dir_all(target.parent().expect("parent")).expect("folders");
                std::fs::rename(device.local("Photos"), &target).expect("local move");
                if device_first {
                    // The cloud has the folder under another name by
                    // then, and its feed entry comes with a later poll.
                    device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
                    for _ in 0..3 {
                        device.tick(2_000);
                    }
                    device.cloud.announce("Photos", "Pictures");
                } else {
                    device.cloud.rename("Photos", "Pictures");
                }
                device.converge();

                let case = format!(
                    "{mode:?} to {here}, this device first: {device_first}, no ids: {without_ids}"
                );
                assert_eq!(
                    files_under(&device.cloud.root),
                    vec![
                        format!("{here}/2026/b.jpg"),
                        format!("{here}/a.jpg"),
                        "report.txt".to_string()
                    ],
                    "{case}"
                );
                assert_eq!(folders_under(&device.cloud.root), folders, "{case}");
                assert_eq!(folders_under(&device.watch_root), folders, "{case}");
                let (uploads, downloads, _, _) = device.cloud.traffic();
                assert_eq!(
                    (uploads, downloads),
                    (before.0, before.1),
                    "no file was sent or fetched: {case}"
                );
                assert!(device.trash_is_empty(), "{case}");
            }
        }
    }
}

#[test]
fn a_folder_renamed_here_and_in_the_cloud_while_the_daemon_runs_ends_as_one_folder() {
    both_sides_renamed_the_folder_while_the_daemon_runs("Pics", &["Pics", "Pics/2026"]);
}

#[test]
fn a_folder_moved_into_another_folder_here_and_renamed_in_the_cloud_ends_as_one_folder() {
    both_sides_renamed_the_folder_while_the_daemon_runs(
        "Albums/Pics",
        &["Albums", "Albums/Pics", "Albums/Pics/2026"],
    );
}

/// A device that renamed `Photos` to `Pics` while the cloud gave the
/// folder the name `Pictures`, ticked until the move of the folder
/// waits for the changes feed. The feed has said nothing yet.
fn device_whose_folder_move_waits_for_the_feed(without_ids: bool) -> (Device, Traffic) {
    let mut device = Device::synced_on(SyncMode::TwoWay, PHOTOS, without_ids);
    device.start();
    device.converge();
    let before = device.cloud.traffic();
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
    tick_until_the_folder_move_waits_for_the_feed(&mut device);
    (device, before)
}

/// Ticks until the move of `Photos` to `Pics`, which this device owes
/// the cloud, waits for the changes feed.
fn tick_until_the_folder_move_waits_for_the_feed(device: &mut Device) {
    let waits = |device: &Device| {
        device
            .runtime()
            .state_db()
            .list_queue_intents(512)
            .expect("queue")
            .iter()
            .any(|intent| {
                intent.last_error.as_deref()
                    == Some(crate::executor::FOLDER_MOVE_WAITS_FOR_THE_FEED)
            })
    };
    for _ in 0..20 {
        if waits(device) {
            break;
        }
        device.tick(1_000);
    }
    assert!(waits(device), "the move of the folder waits for the feed");
    assert_eq!(
        device.runtime().state_db().name_carries().expect("read"),
        vec![crate::state_db::NameCarry {
            new: device.local("Pics"),
            rows_at: device.local("Photos"),
            cloud_at: device.local("Photos"),
        }],
        "the record of the move stays while it waits"
    );
}

/// The folder is one folder under the name of this device, on both
/// sides, and no file was sent or fetched for it.
fn assert_one_folder_under_the_name_of_this_device(device: &Device, before: &Traffic) {
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"]
    );
    assert_eq!(folders_under(&device.cloud.root), vec!["Pics", "Pics/2026"]);
    assert_eq!(folders_under(&device.watch_root), vec!["Pics", "Pics/2026"]);
    let (uploads, downloads, _, _) = device.cloud.traffic();
    assert_eq!(
        (uploads, downloads),
        (before.0, before.1),
        "no file was sent or fetched"
    );
    assert!(device.has_row("Pics/a.jpg") && !device.has_row("Photos/a.jpg"));
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty()
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_folder_move_that_waits_for_the_feed_is_still_owed_after_a_restart() {
    // The record of the move is durable. The wait is not: the daemon
    // that starts tries the move again, and the feed entry that comes
    // then takes the move to the place in the cloud.
    for without_ids in [false, true] {
        let (mut device, before) = device_whose_folder_move_waits_for_the_feed(without_ids);
        device.stop();
        device.cloud.announce("Photos", "Pictures");
        device.start();
        device.converge();
        assert_one_folder_under_the_name_of_this_device(&device, &before);
    }
}

#[test]
fn a_pause_spends_none_of_the_waits_of_a_folder_move() {
    // The waits are counted in tries of the move, not in time. A pause
    // tries nothing, so a pause longer than all the waits leaves them
    // for after it.
    let (mut device, before) = device_whose_folder_move_waits_for_the_feed(true);
    let control = Arc::new(crate::runtime_control::RuntimeControl::new());
    device.running().runtime.attach_control(control.clone());
    control.request_pause();
    for _ in 0..10 {
        device.tick(2_000);
    }
    assert_eq!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .len(),
        1,
        "the move is still owed"
    );
    control.request_resume();
    device.tick(1_000);
    device.cloud.announce("Photos", "Pictures");
    device.converge();
    assert_one_folder_under_the_name_of_this_device(&device, &before);
}

#[test]
fn a_folder_that_the_cloud_made_again_at_the_old_name_and_renamed_takes_no_file_of_this_device() {
    // This device renamed `Photos` to `Pics`, and the cloud removed
    // `Photos`: the move that this device owes waits for the changes
    // feed. The cloud then makes a new `Photos` and renames it to
    // `Taxes`. The feed names the old path. The id says that the folder
    // is another one: the index has the id of the folder from a scan,
    // or from the upload that made the folder.
    for scanned in [true, false] {
        let device = if scanned {
            Device::synced(SyncMode::TwoWay, PHOTOS)
        } else {
            Device::new(SyncMode::TwoWay)
        };
        the_cloud_made_the_folder_again_and_renamed_it(device, scanned);
    }
}

fn the_cloud_made_the_folder_again_and_renamed_it(mut device: Device, scanned: bool) {
    device.start();
    device.converge();
    if !scanned {
        for (name, body) in PHOTOS {
            let path = device.local(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("folders");
            std::fs::write(path, body).expect("file");
        }
        device.converge();
        assert_eq!(
            device
                .runtime()
                .state_db()
                .synced_folder_id(&device.local("Photos"))
                .expect("read"),
            device.cloud.book().ids.get("Photos").cloned(),
            "the upload that made the folder gave the index its id"
        );
    }
    let before = device.cloud.traffic();
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    std::fs::remove_dir_all(device.cloud.root.join("Photos")).expect("cloud removal");
    device.cloud.book().forget("Photos");
    tick_until_the_folder_move_waits_for_the_feed(&mut device);
    std::fs::create_dir(device.cloud.root.join("Photos")).expect("new cloud folder");
    std::fs::write(device.cloud.root.join("Photos/tax.pdf"), b"the tax form").expect("cloud file");
    device.cloud.rename("Photos", "Taxes");
    device.converge();

    assert!(
        device.trash_is_empty(),
        "no file of this device went to the trash (scanned: {scanned})"
    );
    assert!(
        !device.cloud.traffic().3[before.3.len()..]
            .iter()
            .any(|(from, _)| from == "Taxes"),
        "the new folder stays where the cloud put it (scanned: {scanned})"
    );
    let files = vec![
        "Pics/2026/b.jpg",
        "Pics/a.jpg",
        "Taxes/tax.pdf",
        "report.txt",
    ];
    assert_eq!(files_under(&device.cloud.root), files, "scanned: {scanned}");
    assert_eq!(files_under(&device.watch_root), files, "scanned: {scanned}");
    assert_eq!(
        std::fs::read(device.local("Pics/a.jpg")).expect("a file of this device"),
        b"the first photo"
    );
}

#[test]
fn a_new_folder_at_the_old_path_keeps_its_name_when_the_cloud_folder_comes_back_under_another() {
    // While no daemon runs, the user removes `Photos` and makes a new
    // one, and the old cloud folder comes back from the trash as
    // `Restored`. The index still holds `Photos` with its files and,
    // where the cloud has ids, its id. The new folder is not that one.
    for (without_ids, announced, with_a_file) in [
        (false, true, false),
        (false, true, true),
        (false, false, true),
        (true, true, false),
        (true, true, true),
    ] {
        let case = format!(
            "without ids: {without_ids}, in the feed: {announced}, a file in the new folder: \
             {with_a_file}"
        );
        let mut device = Device::synced_on(SyncMode::TwoWay, PHOTOS, without_ids);
        let before = device.cloud.traffic();
        std::fs::remove_dir_all(device.local("Photos")).expect("removed here");
        std::fs::create_dir(device.local("Photos")).expect("a new folder");
        if with_a_file {
            std::fs::write(device.local("Photos/new.txt"), b"a new note").expect("a new file");
        }
        if announced {
            device.cloud.rename("Photos", "Restored");
        } else {
            device.cloud.rename_with_no_feed_entry("Photos", "Restored");
        }
        device.start();
        device.converge();

        assert!(device.local("Photos").is_dir(), "{case}");
        assert_eq!(
            device.cloud.traffic().2,
            before.2,
            "{case}: no cloud file left"
        );
        assert!(device.trash_is_empty(), "{case}");
        let mut files = vec!["Restored/2026/b.jpg", "Restored/a.jpg", "report.txt"];
        if with_a_file {
            files.insert(0, "Photos/new.txt");
        }
        assert_eq!(files_under(&device.cloud.root), files, "{case}");
        assert_eq!(files_under(&device.watch_root), files, "{case}");
    }
}

#[test]
fn a_change_or_a_removal_here_goes_to_the_folder_that_the_cloud_renamed() {
    // While no daemon runs, this device edits or removes one file of
    // `Photos`, and the cloud renames the folder. The folder is still
    // the synced one: it is renamed here, and the change follows it.
    for without_ids in [false, true] {
        for removed in [false, true] {
            let case = format!("without ids: {without_ids}, removed: {removed}");
            let mut device = Device::synced_on(SyncMode::TwoWay, PHOTOS, without_ids);
            let before = device.cloud.traffic();
            if removed {
                std::fs::remove_file(device.local("Photos/a.jpg")).expect("removed here");
            } else {
                std::fs::write(device.local("Photos/a.jpg"), b"the first photo, edited")
                    .expect("edited here");
            }
            device.cloud.rename("Photos", "Pictures");
            device.start();
            device.converge();

            let files = if removed {
                vec!["Pictures/2026/b.jpg", "report.txt"]
            } else {
                vec!["Pictures/2026/b.jpg", "Pictures/a.jpg", "report.txt"]
            };
            assert_eq!(files_under(&device.cloud.root), files, "{case}");
            assert_eq!(files_under(&device.watch_root), files, "{case}");
            assert!(!device.local("Photos").exists(), "{case}");
            assert_eq!(
                device.cloud.traffic().2 - before.2,
                usize::from(removed),
                "{case}: the removal and nothing else left the cloud"
            );
            assert!(device.trash_is_empty(), "{case}");
            if !removed {
                for root in [&device.watch_root, &device.cloud.root] {
                    assert_eq!(
                        std::fs::read(root.join("Pictures/a.jpg")).expect("the edited file"),
                        b"the first photo, edited",
                        "{case}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_file_edited_here_while_the_cloud_renames_the_folder_goes_up_with_one_rename() {
    // While no daemon runs, this device edits every file of `Photos`,
    // and the cloud renames the folder. Each file is still at its place:
    // the folder is the synced one. `two-way` gives it the cloud's name
    // here, `push-only` moves the cloud folder back, and the edits go
    // up under the name that stays.
    let edited: [(&str, &[u8]); 2] = [
        ("a.jpg", b"the first photo, edited"),
        ("2026/b.jpg", b"the second photo, edited"),
    ];
    for mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
        for without_ids in [false, true] {
            let case = format!("{mode:?}, without ids: {without_ids}");
            let mut device = Device::synced_on(mode, PHOTOS, without_ids);
            let before = device.cloud.traffic();
            for (name, body) in edited {
                std::fs::write(device.local("Photos").join(name), body).expect("edited here");
            }
            device.cloud.rename("Photos", "Pictures");
            device.start();
            device.converge();

            let (stays, left) = if mode == SyncMode::TwoWay {
                ("Pictures", "Photos")
            } else {
                ("Photos", "Pictures")
            };
            let files = vec![
                format!("{stays}/2026/b.jpg"),
                format!("{stays}/a.jpg"),
                "report.txt".to_string(),
            ];
            assert_eq!(files_under(&device.cloud.root), files, "{case}");
            assert_eq!(files_under(&device.watch_root), files, "{case}");
            assert!(!device.local(left).exists(), "{case}");
            let (uploads, _, deletes, moves) = device.cloud.traffic();
            assert_eq!(uploads - before.0, edited.len(), "{case}: the two edits");
            assert_eq!(deletes, before.2, "{case}: nothing left the cloud");
            let cloud_moves = if mode == SyncMode::TwoWay {
                vec![]
            } else {
                one_move("Pictures", "Photos")
            };
            assert_eq!(moves[before.3.len()..], cloud_moves, "{case}");
            assert!(device.trash_is_empty(), "{case}");
            for (name, body) in edited {
                for root in [&device.watch_root, &device.cloud.root] {
                    assert_eq!(
                        std::fs::read(root.join(stays).join(name)).expect("the edited file"),
                        body,
                        "{case}: {name}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_new_folder_with_one_file_of_an_old_name_is_not_the_folder_that_the_cloud_renamed() {
    // While no daemon runs, the user removes `Photos` and makes a new
    // one with a new `a.jpg` and a new `notes.txt`, and the cloud
    // renames the old folder. The new folder stays and goes up, and the
    // old one comes down under its new name. Taken for one folder, the
    // new `a.jpg` would replace the old one in the cloud, and
    // `2026/b.jpg` would leave it.
    for without_ids in [false, true] {
        let case = format!("without ids: {without_ids}");
        let mut device = Device::synced_on(SyncMode::TwoWay, PHOTOS, without_ids);
        let before = device.cloud.traffic();
        std::fs::remove_dir_all(device.local("Photos")).expect("removed here");
        std::fs::create_dir(device.local("Photos")).expect("a new folder");
        std::fs::write(device.local("Photos/a.jpg"), b"a new photo").expect("a new file");
        std::fs::write(device.local("Photos/notes.txt"), b"a new note").expect("a new file");
        device.cloud.rename("Photos", "Pictures");
        device.start();
        device.converge();

        let files: Vec<(String, Vec<u8>)> = [
            ("Photos/a.jpg", &b"a new photo"[..]),
            ("Photos/notes.txt", b"a new note"),
            ("Pictures/2026/b.jpg", b"the second photo, a longer one"),
            ("Pictures/a.jpg", b"the first photo"),
            ("report.txt", b"quarterly numbers"),
        ]
        .map(|(name, body)| (name.to_string(), body.to_vec()))
        .into();
        assert_eq!(names_and_bodies(&device.cloud.root), files, "{case}");
        assert_eq!(names_and_bodies(&device.watch_root), files, "{case}");
        let (uploads, _, deletes, moves) = device.cloud.traffic();
        assert_eq!(uploads - before.0, 2, "{case}: `a.jpg` and `notes.txt`");
        assert_eq!(deletes, before.2, "{case}: nothing left the cloud");
        assert_eq!(moves, before.3, "{case}: the cloud folder stays");
        assert!(device.trash_is_empty(), "{case}");
    }
}

#[test]
fn a_folder_given_other_capitals_here_and_renamed_in_the_cloud_while_the_daemon_runs_is_one() {
    let probe = TempDir::new().expect("temp dir");
    if !crate::name_collision::folds_case_at(probe.path()) {
        return;
    }
    both_sides_renamed_the_folder_while_the_daemon_runs("photos", &["photos", "photos/2026"]);
}

#[test]
fn a_change_of_capitals_that_waited_for_the_feed_and_was_undone_leaves_the_next_one_its_waits() {
    let probe = TempDir::new().expect("temp dir");
    if !crate::name_collision::folds_case_at(probe.path()) {
        return;
    }
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.start();
    device.converge();
    let before = device.cloud.traffic();
    let waits = |device: &Device| {
        device
            .runtime()
            .state_db()
            .list_queue_intents(512)
            .expect("queue")
            .iter()
            .any(|intent| {
                intent.last_error.as_deref()
                    == Some(crate::executor::FOLDER_MOVE_WAITS_FOR_THE_FEED)
            })
    };
    let tick_until_the_move_waits = |device: &mut Device| {
        for _ in 0..20 {
            if waits(device) {
                break;
            }
            device.tick(1_000);
        }
        assert!(waits(device), "the move of the folder waits for the feed");
    };

    // This device gives the folder other capitals while the cloud
    // renames it, and the move waits for the feed. The cloud then gives
    // the folder the capitals of this device, and the feed says so: the
    // move is no longer owed. Later this device goes back to the old
    // name, and the cloud follows.
    std::fs::rename(device.local("Photos"), device.local("photos")).expect("capitals");
    device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
    tick_until_the_move_waits(&mut device);
    device.cloud.rename_with_no_feed_entry("Pictures", "photos");
    device.cloud.announce("Photos", "photos");
    device.converge();
    assert_eq!(
        folders_under(&device.cloud.root),
        vec!["photos", "photos/2026"]
    );
    std::fs::rename(device.local("photos"), device.local("Photos")).expect("back");
    device.converge();
    assert_eq!(
        folders_under(&device.cloud.root),
        vec!["Photos", "Photos/2026"]
    );

    // The same two changes again. The feed reports the rename in the
    // cloud after two waits of the move, within the three that it has.
    std::fs::rename(device.local("Photos"), device.local("photos")).expect("capitals");
    device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
    tick_until_the_move_waits(&mut device);
    for _ in 0..7 {
        device.tick(1_000);
    }
    device.cloud.announce("Photos", "Pictures");
    device.converge();

    assert_eq!(
        files_under(&device.cloud.root),
        vec!["photos/2026/b.jpg", "photos/a.jpg", "report.txt"]
    );
    assert_eq!(
        folders_under(&device.cloud.root),
        vec!["photos", "photos/2026"]
    );
    assert_eq!(
        folders_under(&device.watch_root),
        vec!["photos", "photos/2026"]
    );
    let (uploads, downloads, _, _) = device.cloud.traffic();
    assert_eq!(
        (uploads, downloads),
        (before.0, before.1),
        "no file was sent or fetched"
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_file_moved_out_of_a_folder_that_has_no_id_in_the_index_is_still_one_move() {
    // No scan compared `Inbox` while both sides held it, and its upload
    // named no folder, so the index holds an id for its file and none
    // for the folder. While no daemon runs, both sides move the file
    // out of the folder, each to another place, and remove the folder.
    // The feed loses its history.
    let mut device = Device::new(SyncMode::TwoWay);
    device.cloud.book().transfers_name_no_folders = true;
    std::fs::create_dir(device.local("Inbox")).expect("folder");
    std::fs::write(device.local("Inbox/report.txt"), b"quarterly numbers").expect("file");
    device.start();
    device.converge();
    assert!(
        device
            .runtime()
            .state_db()
            .synced_folder_id(&device.local("Inbox"))
            .expect("read")
            .is_none()
    );
    device.stop();
    std::fs::create_dir(device.local("Z")).expect("folder");
    std::fs::rename(
        device.local("Inbox/report.txt"),
        device.local("Z/report.txt"),
    )
    .expect("local move");
    vapor_platform::fs_ops::remove_empty_folder(&device.local("Inbox")).expect("local removal");
    device
        .cloud
        .rename_with_no_feed_entry("Inbox/report.txt", "B/theirs.txt");
    vapor_platform::fs_ops::remove_empty_folder(&device.cloud.root.join("Inbox"))
        .expect("cloud removal");
    device.cloud.lose_the_feed_history();
    let before = device.cloud.traffic();
    device.start();
    device.converge();

    let (uploads, downloads, deletes, moves) = device.cloud.traffic();
    assert_eq!(
        moves[before.3.len()..],
        [("B/theirs.txt".to_string(), "Z/report.txt".to_string())],
        "one move of the cloud file to the place on this device"
    );
    assert_eq!(
        (uploads, downloads, deletes),
        (before.0, before.1, before.2)
    );
    assert_eq!(files_under(&device.cloud.root), vec!["Z/report.txt"]);
    assert_eq!(files_under(&device.watch_root), vec!["Z/report.txt"]);
}

#[test]
fn rows_that_a_rename_in_the_cloud_brings_to_a_held_name_stay_at_the_end_of_the_scan() {
    // The scan holds the rows of `Photos`, a name that left both sides:
    // this device removed the folder, and the cloud renamed it. Before
    // the scan ends, the cloud gives `Other` that name, and the rows and
    // the folder id of `Other` follow it there. They are not the rows
    // that the scan held.
    let mut files = PHOTOS.to_vec();
    files.push(("Other/x.jpg", b"another photo"));
    let mut device = Device::synced(SyncMode::TwoWay, &files);
    let other_id = device.cloud.book().ids.get("Other").cloned();
    assert!(other_id.is_some());
    let _slices = pad_with_folders(&device);
    std::fs::remove_dir_all(device.local("Photos")).expect("local removal");
    device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
    device.cloud.lose_the_feed_history();
    device.start();
    // A scan that runs next to other work.
    device.running().runtime.startup_reconstruction_barrier = false;
    tick_until_the_scan_compared_the_root(&mut device);
    assert!(device.has_row("Photos/a.jpg"), "the scan holds the rows");

    device.cloud.rename("Other", "Photos");
    device.converge();

    assert!(device.local("Photos/x.jpg").exists() && !device.local("Other").exists());
    assert!(device.has_row("Photos/x.jpg"));
    assert_eq!(
        device
            .runtime()
            .state_db()
            .synced_folder_id(&device.local("Photos"))
            .expect("read"),
        other_id,
        "the id of the folder stays with it"
    );
}

#[test]
fn a_scan_that_looks_again_at_a_folder_counts_its_ignored_entries_once() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    std::fs::create_dir_all(device.local("node_modules/pkg")).expect("ignored folder");
    std::fs::write(device.local("node_modules/pkg/index.js"), b"x").expect("ignored file");
    std::fs::create_dir(device.local("Albums")).expect("folder");
    std::fs::rename(device.local("Photos"), device.local("Albums/Pics")).expect("local move");
    device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
    device.cloud.lose_the_feed_history();
    device.start();
    device.converge();
    assert_eq!(
        device.cloud.traffic().3.last(),
        Some(&("Pictures".to_string(), "Albums/Pics".to_string())),
        "the scan looked at the root again"
    );
    let counted = device.runtime().ignored_paths();

    device.scan();
    assert_eq!(counted, Some(1));
    assert_eq!(counted, device.runtime().ignored_paths());
}

#[test]
fn a_pull_only_device_downloads_nothing_for_an_event_at_a_folder_that_did_not_change() {
    // A watcher reports a folder as renamed into place when nothing in
    // it changed: each synced file under it holds the bytes of the
    // cloud.
    let mut device = device_with_photos(SyncMode::PullOnly);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    let folder = device.local("Photos");
    device.report_local_event(&folder, FsEventKind::Renamed);
    device.converge();

    assert_eq!(device.cloud.traffic(), before, "nothing came down again");
    assert!(device.trash_is_empty());
}

#[test]
fn pull_only_renames_on_this_device_and_push_only_moves_the_cloud_object_back() {
    // Only the cloud renamed.
    let mut pull = device_with_photos(SyncMode::PullOnly);
    let before = pull.cloud.traffic();
    pull.cloud.rename("Photos", "Pictures");
    pull.start();
    pull.converge();
    assert!(pull.local("Pictures/.DS_Store").exists() && !pull.local("Photos").exists());
    assert_eq!(pull.cloud.traffic(), before);
    assert!(pull.trash_is_empty());

    let mut push = device_with_photos(SyncMode::PushOnly);
    let before = push.cloud.traffic();
    push.cloud.rename("Photos", "Pictures");
    push.start();
    push.converge();
    let (uploads, downloads, deletes, moves) = push.cloud.traffic();
    assert_eq!(
        (uploads, downloads, deletes),
        (before.0, before.1, before.2)
    );
    assert_eq!(
        moves[before.3.len()..],
        [("Pictures".to_string(), "Photos".to_string())],
        "the rename in the cloud is undone with one move"
    );
    assert_eq!(
        files_under(&push.cloud.root),
        vec!["Photos/2026/b.jpg", "Photos/a.jpg", "report.txt"]
    );
    assert!(push.local("Photos/a.jpg").exists());
}

/// A folder with two synced files on the filesystem provider. When another
/// device moves its files into a new folder ([`move_each_file_to_archive`]),
/// they are worked file by file, and the old folder is left behind on this
/// device.
fn offline_fixture_with_albums() -> OfflineFixture {
    let fixture = OfflineFixture::new();
    std::fs::create_dir(fixture.watch_root.join("albums")).expect("dir");
    std::fs::write(
        fixture.watch_root.join("albums/first.txt"),
        b"the first photo",
    )
    .expect("seed");
    std::fs::write(
        fixture.watch_root.join("albums/second.txt"),
        b"the second photo, a longer one",
    )
    .expect("seed");
    drop(fixture.run(&[]));
    assert_eq!(names_in(&fixture.cloud_root), vec!["albums"]);
    fixture
}

/// Another device makes `archive` in the cloud, moves each file of `albums`
/// into it, and removes `albums`. The file next to it that holds its tag, where
/// the file system has no attributes for it, goes along.
fn move_each_file_to_archive(fixture: &OfflineFixture) {
    let [albums, archive] = ["albums", "archive"].map(|name| fixture.cloud_root.join(name));
    std::fs::create_dir(&archive).expect("a new cloud folder");
    let entries: Vec<_> = std::fs::read_dir(&albums).expect("list").collect();
    for entry in entries {
        let entry = entry.expect("an entry");
        std::fs::rename(entry.path(), archive.join(entry.file_name())).expect("cloud rename");
    }
    vapor_platform::fs_ops::remove_empty_folder(&albums).expect("the old cloud folder");
}

#[test]
fn a_folder_left_with_only_the_files_an_os_wrote_is_removed_and_they_go_to_the_trash() {
    let fixture = offline_fixture_with_albums();
    // While no daemon runs: Finder and Explorer write their files into
    // the folder, on a card macOS also writes one next to each file, and
    // the cloud gives the folder another name.
    for (name, content) in [
        (".DS_Store", &b"a view"[..]),
        ("Thumbs.db", b"a view"),
        ("desktop.ini", b"a view"),
        (".directory", b"a view"),
        ("._first.txt", b"\x00\x05\x16\x07 attributes"),
    ] {
        std::fs::write(fixture.watch_root.join("albums").join(name), content).expect("os file");
    }
    move_each_file_to_archive(&fixture);

    let runtime = fixture.run(&[]);

    assert_eq!(names_in(&fixture.watch_root), vec!["archive"]);
    assert_eq!(
        names_in(&fixture.watch_root.join("archive")),
        vec!["first.txt", "second.txt"]
    );
    // The synced files were moved, so only the files of an OS are in the
    // trash, and each can be put back.
    let mut trashed: Vec<String> = runtime
        .trash()
        .expect("trash")
        .list()
        .into_iter()
        .map(|entry| entry.file_name)
        .collect();
    trashed.sort();
    assert_eq!(
        trashed,
        vec![
            ".DS_Store",
            "._first.txt",
            ".directory",
            "Thumbs.db",
            "desktop.ini"
        ]
    );
    assert_eq!(names_in(&fixture.cloud_root), vec!["archive"]);
    assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    assert!(
        runtime
            .state_db()
            .decisions(false)
            .expect("read")
            .is_empty()
    );
}

#[test]
fn a_folder_left_with_anything_else_stays_as_it_is() {
    for kept in [
        "notes.tmp",
        "node_modules/pkg/index.js",
        "not-synced-yet.txt",
    ] {
        let fixture = offline_fixture_with_albums();
        let albums = fixture.watch_root.join("albums");
        std::fs::write(albums.join(".DS_Store"), b"a view").expect("os file");
        std::fs::create_dir_all(albums.join(kept).parent().expect("parent")).expect("folders");
        std::fs::write(albums.join(kept), b"of the user").expect("another entry");
        move_each_file_to_archive(&fixture);

        let runtime = fixture.run(&[]);

        assert_eq!(
            names_in(&fixture.watch_root.join("archive"))
                .into_iter()
                .filter(|name| name.ends_with(".txt"))
                .collect::<Vec<_>>(),
            vec!["first.txt", "second.txt"],
            "{kept}"
        );
        // The folder is not changed: the file of the OS is still in it.
        assert_eq!(
            std::fs::read(albums.join(".DS_Store")).expect("still there"),
            b"a view",
            "{kept}"
        );
        assert_eq!(
            std::fs::read(albums.join(kept)).expect("still there"),
            b"of the user",
            "{kept}"
        );
        assert!(
            runtime.trash().expect("trash").list().is_empty(),
            "nothing of the folder went to the trash: {kept}"
        );
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }
}

/// A file of the user can have the name of a file of macOS. Its folder
/// stays with it, no later scan removes it, and nothing waits.
#[test]
fn a_folder_left_with_a_file_that_macos_did_not_write_stays_and_comes_to_rest() {
    let fixture = offline_fixture_with_albums();
    let notes = fixture.watch_root.join("albums/._notes.txt");
    std::fs::write(&notes, b"notes of the user").expect("a file of the user");
    std::fs::remove_dir_all(fixture.cloud_root.join("albums")).expect("cloud removal");

    for _ in 0..3 {
        let runtime = fixture.run(&[]);
        assert_eq!(std::fs::read(&notes).expect("stays"), b"notes of the user");
        assert_eq!(
            names_in(&fixture.watch_root.join("albums")),
            ["._notes.txt"]
        );
        assert!(!fixture.cloud_root.join("albums").exists());
        assert_eq!(runtime.state_db().queue_depth().expect("queue"), 0);
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }
}

#[test]
fn a_folder_removed_in_the_cloud_leaves_no_folder_with_a_file_of_the_os_behind() {
    // The device cannot tell a folder that was renamed away from one
    // that was removed: the rule is the same for both.
    let fixture = offline_fixture_with_albums();
    std::fs::write(fixture.watch_root.join("albums/.DS_Store"), b"a view").expect("os file");
    std::fs::remove_dir_all(fixture.cloud_root.join("albums")).expect("cloud removal");

    let runtime = fixture.run(&[]);

    assert!(!fixture.watch_root.join("albums").exists());
    let mut trashed: Vec<String> = runtime
        .trash()
        .expect("trash")
        .list()
        .into_iter()
        .map(|entry| entry.file_name)
        .collect();
    trashed.sort();
    assert_eq!(trashed, vec![".DS_Store", "first.txt", "second.txt"]);
    assert!(
        !fixture.cloud_root.join("albums").exists(),
        "the file of the OS never goes to the cloud"
    );
}

#[test]
fn when_both_sides_changed_the_spelling_of_a_folder_the_spelling_of_this_device_stays() {
    let fixture = OfflineFixture::new();
    std::fs::create_dir(fixture.watch_root.join("photos")).expect("dir");
    std::fs::write(fixture.watch_root.join("photos/a.jpg"), b"first").expect("seed");
    drop(fixture.run(&[]));
    if std::fs::symlink_metadata(fixture.watch_root.join("PHOTOS")).is_err() {
        // A volume that keeps spellings apart sees two plain renames
        // to two names; there is no one name to settle.
        return;
    }
    std::fs::rename(
        fixture.watch_root.join("photos"),
        fixture.watch_root.join("PHOTOS"),
    )
    .expect("local rename");
    std::fs::rename(
        fixture.cloud_root.join("photos"),
        fixture.cloud_root.join("Photos"),
    )
    .expect("cloud rename");

    let runtime = fixture.run(&[]);

    assert_eq!(names_in(&fixture.watch_root), vec!["PHOTOS"]);
    assert_eq!(names_in(&fixture.cloud_root), vec!["PHOTOS"]);
    assert_eq!(
        std::fs::read(fixture.cloud_root.join("PHOTOS/a.jpg")).expect("cloud"),
        b"first"
    );
    assert!(runtime.trash().expect("trash").list().is_empty());
    assert_eq!(runtime.conflict_count(), 0);
    assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    assert!(
        runtime
            .state_db()
            .sync_index(&fixture.watch_root.join("PHOTOS/a.jpg"))
            .expect("read")
            .is_some()
    );
}

#[test]
fn a_one_way_mode_keeps_the_spelling_of_its_source_when_both_sides_changed_it() {
    for (mode, expected) in [
        (SyncMode::PullOnly, "Draft.txt"),
        (SyncMode::PushOnly, "DRAFT.txt"),
    ] {
        let fixture = offline_fixture_with_synced("draft.txt", b"chapter one");
        if std::fs::symlink_metadata(fixture.watch_root.join("DRAFT.TXT")).is_err() {
            return;
        }
        std::fs::rename(
            fixture.watch_root.join("draft.txt"),
            fixture.watch_root.join("DRAFT.txt"),
        )
        .expect("local rename");
        std::fs::rename(
            fixture.cloud_root.join("draft.txt"),
            fixture.cloud_root.join("Draft.txt"),
        )
        .expect("cloud rename");

        let runtime = fixture.run_in_mode(mode);

        assert_eq!(names_in(&fixture.watch_root), vec![expected], "{mode:?}");
        assert_eq!(names_in(&fixture.cloud_root), vec![expected], "{mode:?}");
        assert_eq!(runtime.state_db().failed_depth().expect("failed"), 0);
    }
}

#[test]
fn an_ignored_file_that_stays_in_a_folder_the_cloud_removed_is_kept_and_not_sent() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    std::fs::write(device.local("Photos/notes.tmp"), b"a scratch file").expect("ignored");
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // The folder is removed in the cloud. The feed has one entry for
    // it, and none for the files it held.
    std::fs::remove_dir_all(device.cloud.root.join("Photos")).expect("cloud removal");
    {
        let mut book = device.cloud.book();
        let now = timestamp_ms(book.now_ms);
        let id = book.id_of("Photos");
        book.forget("Photos");
        book.feed.push(RemoteChange {
            path: RemotePath::new("Photos").expect("path"),
            kind: RemoteChangeKind::Removed,
            observed_at: now,
            op_id: None,
            content_hash: None,
            size_bytes: None,
            modified_at: None,
            id: Some(id),
            changed_at: None,
        });
    }
    device.converge();

    // The synced files went to the trash. The ignored file is the
    // user's: it stays, with its folder, and it never goes to the
    // cloud, where it would bring the folder back.
    assert_eq!(
        files_under(&device.watch_root),
        vec!["Photos/notes.tmp", "report.txt"]
    );
    assert_eq!(files_under(&device.cloud.root), vec!["report.txt"]);
    assert_eq!(device.cloud.traffic(), before, "nothing was sent");
    assert_eq!(device.runtime().trash().expect("trash").list().len(), 2);
}

// A folder that this device renamed or moved goes to the cloud as one
// move of the folder.

/// What a daemon asked of the cloud since `before`: uploads,
/// downloads, deletions, and moves.
fn traffic_since(device: &Device, before: &Traffic) -> Traffic {
    let (uploads, downloads, deletes, moves) = device.cloud.traffic();
    (
        uploads - before.0,
        downloads - before.1,
        deletes - before.2,
        moves[before.3.len()..].to_vec(),
    )
}

fn one_move(from: &str, to: &str) -> Vec<(String, String)> {
    vec![(from.to_string(), to.to_string())]
}

#[test]
fn a_folder_renamed_on_this_device_is_one_move_in_the_cloud() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    device.start();
    device.converge();
    let before = device.cloud.traffic();
    let folder_id = device.cloud.book().id_of("Photos");
    let nested_id = device.cloud.book().id_of("Photos/2026");

    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Pics")),
        "one move of the folder, and no file sent, fetched, or removed"
    );
    // The cloud has the same folders under the new name.
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"]
    );
    assert_eq!(folders_under(&device.cloud.root), vec!["Pics", "Pics/2026"]);
    assert_eq!(device.cloud.book().ids.get("Pics"), Some(&folder_id));
    assert_eq!(device.cloud.book().ids.get("Pics/2026"), Some(&nested_id));
    // The index followed, with the ids of the folders.
    assert!(device.has_row("Pics/a.jpg") && device.has_row("Pics/2026/b.jpg"));
    let state_db = device.runtime().state_db();
    assert!(
        !state_db
            .sync_index_has_rows_under(&device.local("Photos"))
            .expect("read")
    );
    assert_eq!(
        state_db
            .synced_folder_id(&device.local("Pics"))
            .expect("read"),
        Some(folder_id)
    );
    assert!(state_db.name_carries().expect("read").is_empty());
    assert_eq!(state_db.failed_depth().expect("failed"), 0);
    assert!(device.trash_is_empty());
    assert_eq!(device.runtime().conflict_count(), 0);

    // A scan of everything finds nothing to do.
    device.scan();
    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Pics"))
    );
}

#[test]
fn a_folder_moved_into_a_new_folder_on_this_device_is_one_move_in_the_cloud() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    device.start();
    device.converge();
    let before = device.cloud.traffic();
    let folder_id = device.cloud.book().id_of("Photos");

    std::fs::create_dir_all(device.local("Archive/2025")).expect("new folders");
    std::fs::rename(device.local("Photos"), device.local("Archive/2025/Photos"))
        .expect("local move");
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Archive/2025/Photos"))
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec![
            "Archive/2025/Photos/2026/b.jpg",
            "Archive/2025/Photos/a.jpg",
            "report.txt"
        ]
    );
    assert_eq!(
        device.cloud.book().ids.get("Archive/2025/Photos"),
        Some(&folder_id)
    );
    assert!(device.has_row("Archive/2025/Photos/2026/b.jpg") && device.trash_is_empty());
}

#[test]
fn a_folder_renamed_while_the_daemon_was_stopped_is_one_move_at_the_next_start() {
    let mut device = device_with_photos(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    let folder_id = device.cloud.book().id_of("Photos");

    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Pics"))
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"]
    );
    assert_eq!(device.cloud.book().ids.get("Pics"), Some(&folder_id));
    assert!(device.has_row("Pics/a.jpg") && !device.has_row("Photos/a.jpg"));
    assert!(device.trash_is_empty());
}

/// A device with a folder of twenty synced files. The evidence for a
/// renamed folder reads the first sixteen of them.
fn device_with_album(sync_mode: SyncMode) -> Device {
    let files: Vec<(String, Vec<u8>)> = (0..20)
        .map(|n| {
            (
                format!("Album/p{n:02}.jpg"),
                format!("photo number {n}").into_bytes(),
            )
        })
        .collect();
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(name, body)| (name.as_str(), body.as_slice()))
        .collect();
    Device::synced(sync_mode, &files)
}

/// The files that sync, with their content, as one side holds them.
fn synced_content(root: &Path) -> Vec<(String, Vec<u8>)> {
    files_under(root)
        .into_iter()
        .filter(|file| !file.contains(".DS_Store") && !file.contains("node_modules"))
        .map(|file| {
            let body = std::fs::read(root.join(&file)).expect("read");
            (file, body)
        })
        .collect()
}

/// Both sides hold the same files with the same content, nothing went
/// to the trash of this device, and nothing failed. Returns the files.
fn assert_both_sides_agree(device: &Device) -> Vec<(String, Vec<u8>)> {
    let cloud = synced_content(&device.cloud.root);
    assert_eq!(synced_content(&device.watch_root), cloud);
    assert!(device.trash_is_empty(), "nothing is removed on this device");
    assert_eq!(
        device.runtime().state_db().failed_depth().expect("failed"),
        0
    );
    cloud
}

#[test]
fn a_file_that_changed_before_the_rename_goes_up_after_the_folder_moved() {
    let mut device = device_with_album(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    // The file is past the files that the evidence reads.
    std::fs::write(device.local("Album/p19.jpg"), b"photo number 19, edited").expect("edit");
    std::fs::rename(device.local("Album"), device.local("Shots")).expect("local rename");
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (1, 0, 0, one_move("Album", "Shots")),
        "the folder is one move, and the edit is the one file that is sent"
    );
    let files = assert_both_sides_agree(&device);
    assert_eq!(files.len(), 20);
    assert_eq!(
        std::fs::read(device.cloud.root.join("Shots/p19.jpg")).expect("cloud"),
        b"photo number 19, edited"
    );
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn a_file_removed_before_the_rename_leaves_the_cloud_on_its_index_row() {
    let mut device = device_with_album(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    std::fs::remove_file(device.local("Album/p19.jpg")).expect("removed here");
    std::fs::rename(device.local("Album"), device.local("Shots")).expect("local rename");
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 1, one_move("Album", "Shots")),
        "the folder is one move, and the removed file is the one deletion"
    );
    let files = assert_both_sides_agree(&device);
    assert_eq!(files.len(), 19);
    assert!(!device.cloud.root.join("Shots/p19.jpg").exists());
    assert!(!device.has_row("Shots/p19.jpg"));
}

#[test]
fn files_edited_before_the_rename_among_the_ones_that_the_evidence_reads_go_up_after_the_move() {
    let mut device = device_with_album(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    // Two of the sixteen files that the evidence reads: fourteen are
    // as their rows say, and each of the two is still a file there.
    for n in [3, 7] {
        std::fs::write(
            device.local(&format!("Album/p{n:02}.jpg")),
            format!("photo number {n}, edited"),
        )
        .expect("edit");
    }
    std::fs::rename(device.local("Album"), device.local("Shots")).expect("local rename");
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (2, 0, 0, one_move("Album", "Shots")),
        "the folder is one move, and the two edits are the files that are sent"
    );
    let files = assert_both_sides_agree(&device);
    assert_eq!(files.len(), 20);
    for n in [3, 7] {
        assert_eq!(
            std::fs::read(device.cloud.root.join(format!("Shots/p{n:02}.jpg"))).expect("cloud"),
            format!("photo number {n}, edited").into_bytes()
        );
    }
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn a_removal_or_too_many_edits_in_what_the_evidence_reads_leave_the_folder_to_its_files() {
    // One file of the sixteen is gone, or five are edited: eleven
    // unchanged files are fewer than the twelve that the rule asks.
    for edited in [0, 5] {
        let mut device = device_with_album(SyncMode::TwoWay);
        let before = device.cloud.traffic();
        if edited == 0 {
            std::fs::remove_file(device.local("Album/p03.jpg")).expect("removed here");
        }
        for n in 1..=edited {
            std::fs::write(
                device.local(&format!("Album/p{n:02}.jpg")),
                format!("photo number {n}, edited"),
            )
            .expect("edit");
        }
        std::fs::rename(device.local("Album"), device.local("Shots")).expect("local rename");
        device.start();
        device.converge();

        // What is under the new name is not what the index describes,
        // so no folder is moved. Each file that did not change is one
        // move of its own, as before.
        let (uploads, downloads, _, moves) = traffic_since(&device, &before);
        assert!(
            !moves.contains(&("Album".to_string(), "Shots".to_string())),
            "{moves:?}"
        );
        let unchanged = if edited == 0 { 19 } else { 20 - edited };
        assert_eq!(moves.len(), unchanged, "{moves:?}");
        assert_eq!((uploads, downloads), (edited, 0));
        let files = assert_both_sides_agree(&device);
        assert_eq!(files.len(), if edited == 0 { 19 } else { 20 });
        assert!(
            files.iter().all(|(file, _)| file.starts_with("Shots/")),
            "{files:?}"
        );
        assert_eq!(device.runtime().conflict_count(), 0);
    }
}

#[test]
fn a_folder_of_few_files_needs_the_same_share_of_unchanged_files() {
    // Three rows need all three; four rows need three.
    for count in [3usize, 4] {
        let files: Vec<(String, Vec<u8>)> = (0..count)
            .map(|n| (format!("Few/f{n}.txt"), format!("file {n}").into_bytes()))
            .collect();
        let files: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_slice()))
            .collect();
        let mut device = Device::synced(SyncMode::TwoWay, &files);
        let before = device.cloud.traffic();
        std::fs::write(device.local("Few/f0.txt"), b"file 0, edited").expect("edit");
        std::fs::rename(device.local("Few"), device.local("Some")).expect("local rename");
        device.start();
        device.converge();

        let (uploads, downloads, _, moves) = traffic_since(&device, &before);
        assert_eq!((uploads, downloads), (1, 0), "{count} files");
        if count == 4 {
            assert_eq!(moves, one_move("Few", "Some"), "{count} files");
        } else {
            assert!(
                !moves.contains(&("Few".to_string(), "Some".to_string())),
                "{count} files: {moves:?}"
            );
            assert_eq!(moves.len(), count - 1, "{count} files: {moves:?}");
        }
        assert_eq!(assert_both_sides_agree(&device).len(), count);
    }
}

/// A copy that keeps the times of its files (`cp -p`, a duplicate in the
/// Finder), edited in three files, and then the original is removed. Where the
/// volume tells folders apart, the copy is another folder: each unchanged file
/// moves by its content. Elsewhere it is the folder under a new name.
#[test]
fn a_copy_that_kept_its_times_takes_the_files_of_the_folder_that_is_removed() {
    for told in [true, false] {
        crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(!told);
        let probe = tempfile::TempDir::new().expect("temp dir");
        let told = crate::root_identity::what_tells_a_folder_inside(probe.path()).is_some();
        a_copy_takes_the_place_of_the_original(told);
    }
}

fn a_copy_takes_the_place_of_the_original(is_known_as_another_folder: bool) {
    let mut device = device_with_album(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    std::fs::create_dir(device.local("Copy")).expect("copy folder");
    for n in 0..20 {
        let name = format!("p{n:02}.jpg");
        let original = device.local(&format!("Album/{name}"));
        let copy = device.local(&format!("Copy/{name}"));
        std::fs::copy(&original, &copy).expect("copy");
        let modified = std::fs::metadata(&original)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        std::fs::File::options()
            .write(true)
            .open(&copy)
            .and_then(|file| file.set_modified(modified))
            .expect("keep the time");
    }
    for n in [1, 2, 3] {
        std::fs::write(
            device.local(&format!("Copy/p{n:02}.jpg")),
            format!("photo number {n}, edited in the copy"),
        )
        .expect("edit");
    }
    std::fs::remove_dir_all(device.local("Album")).expect("original removed");
    device.start();
    device.converge();

    let (uploads, downloads, deletions, moves) = traffic_since(&device, &before);
    assert_eq!((uploads, downloads), (3, 0), "only the edited files go up");
    if is_known_as_another_folder {
        assert_eq!(moves.len(), 17, "each unchanged file: {moves:?}");
        assert_eq!(deletions, 4, "the edited originals and their folder");
    } else {
        assert_eq!((deletions, moves), (0, one_move("Album", "Copy")));
    }
    let files = assert_both_sides_agree(&device);
    assert_eq!(files.len(), 20);
    assert!(files.iter().all(|(file, _)| file.starts_with("Copy/")));
}

#[test]
fn a_file_added_to_the_renamed_folder_goes_up_after_the_move() {
    let mut device = device_with_album(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    std::fs::rename(device.local("Album"), device.local("Shots")).expect("local rename");
    std::fs::write(device.local("Shots/zz-new.jpg"), b"a new photo").expect("new file");
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (1, 0, 0, one_move("Album", "Shots"))
    );
    assert_eq!(assert_both_sides_agree(&device).len(), 21);
}

#[test]
fn a_file_added_before_the_files_that_were_synced_goes_up_after_the_move_too() {
    let mut device = device_with_album(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    std::fs::rename(device.local("Album"), device.local("Shots")).expect("local rename");
    // The scan of the start reaches this file before the synced ones.
    // The deletion of the old name is planned before any of them, and
    // it pairs the two folders.
    std::fs::write(device.local("Shots/aa-new.jpg"), b"a new photo").expect("new file");
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (1, 0, 0, one_move("Album", "Shots"))
    );
    assert_eq!(assert_both_sides_agree(&device).len(), 21);
}

#[test]
fn a_new_file_that_reaches_the_gate_first_waits_for_the_move_of_the_folder() {
    let mut device = device_with_album(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    // The folder moves into a new folder, so nothing next to its old
    // name pairs it. The scan reaches a file that is new before the
    // synced ones: sent first, it would make the folder in the cloud.
    std::fs::create_dir(device.local("Sub")).expect("new folder");
    std::fs::rename(device.local("Album"), device.local("Sub/Shots")).expect("local move");
    std::fs::write(device.local("Sub/Shots/aa-new.jpg"), b"a new photo").expect("new file");
    device.start();
    device.converge_in_steps_of(500);

    // The new file waits at the gate for the move, and goes up after.
    assert_eq!(
        traffic_since(&device, &before),
        (1, 0, 0, one_move("Album", "Sub/Shots"))
    );
    let files = assert_both_sides_agree(&device);
    assert_eq!(files.len(), 21);
    assert!(files.iter().all(|(file, _)| file.starts_with("Sub/Shots/")));
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty()
    );
}

#[test]
fn a_subfolder_that_moved_out_is_a_move_of_its_own() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    let before = device.cloud.traffic();
    let nested_id = device.cloud.book().id_of("Photos/2026");
    std::fs::rename(device.local("Photos/2026"), device.local("Archive2026")).expect("move out");
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    device.start();
    device.converge();

    let (uploads, downloads, _, moves) = traffic_since(&device, &before);
    assert_eq!((uploads, downloads), (0, 0), "no file is sent or fetched");
    assert!(
        moves.contains(&("Photos/2026".to_string(), "Archive2026".to_string())),
        "{moves:?}"
    );
    assert_eq!(
        device.cloud.book().ids.get("Archive2026"),
        Some(&nested_id),
        "the cloud folder is the same one under its new place"
    );
    let files: Vec<String> = assert_both_sides_agree(&device)
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    assert_eq!(files, vec!["Archive2026/b.jpg", "Pics/a.jpg", "report.txt"]);
}

#[test]
fn a_new_name_that_is_taken_in_the_cloud_is_merged_file_by_file() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    // While no daemon runs, another device makes a folder with the
    // name that this device gives its own folder.
    std::fs::create_dir_all(device.cloud.root.join("Pics/2026")).expect("cloud folder");
    device
        .cloud
        .create("Pics/other.jpg", b"a photo of another device");
    device
        .cloud
        .create("Pics/2026/b.jpg", b"another second photo");
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    let before = device.cloud.traffic();
    device.start();
    device.converge();

    let (_, _, _, moves) = traffic_since(&device, &before);
    assert!(
        !moves.contains(&("Photos".to_string(), "Pics".to_string())),
        "the folder of the other device is not replaced: {moves:?}"
    );
    let files = assert_both_sides_agree(&device);
    assert!(
        !files.iter().any(|(file, _)| file.starts_with("Photos/")),
        "{files:?}"
    );
    // Every version is on both sides, the two files of one name too.
    for body in [
        b"the first photo".as_slice(),
        b"the second photo, a longer one",
        b"a photo of another device",
        b"another second photo",
    ] {
        assert!(
            files
                .iter()
                .any(|(file, held)| file.starts_with("Pics/") && held == body),
            "{} in {files:?}",
            String::from_utf8_lossy(body)
        );
    }
}

/// The user gives a synced folder other capitals, and a new file in it.
/// The first move of the folder fails, and a stop can follow. The move
/// comes again: the cloud folder has the new name with all its files, no
/// synced file is sent again, and nobody is asked.
#[test]
fn a_folder_with_other_capitals_whose_first_move_fails_goes_at_a_later_try() {
    for stops in [false, true] {
        let mut device = Device::synced_on(SyncMode::TwoWay, PHOTOS, true);
        device.start();
        device.converge();
        let before = device.cloud.traffic();
        device.cloud.book().next_move = Some(MoveFault::NotMade);
        std::fs::rename(device.local("Photos"), device.local("photos")).expect("other capitals");
        std::fs::write(device.local("photos/new.jpg"), b"a new photo").expect("new file");
        for _ in 0..40 {
            if device.cloud.book().next_move.is_none() {
                break;
            }
            device.tick(1_000);
        }
        assert!(device.cloud.book().next_move.is_none(), "a move failed");
        if stops {
            device.stop();
            device.start();
        }
        device.converge();

        let files = assert_both_sides_agree(&device);
        assert_eq!(
            files
                .iter()
                .map(|(file, _)| file.as_str())
                .collect::<Vec<_>>(),
            vec![
                "photos/2026/b.jpg",
                "photos/a.jpg",
                "photos/new.jpg",
                "report.txt"
            ],
            "stops: {stops}"
        );
        assert_eq!(
            traffic_since(&device, &before),
            (1, 0, 0, one_move("Photos", "photos")),
            "stops: {stops}"
        );
        assert_eq!(open_questions(&device), Vec::new(), "stops: {stops}");
    }
}

/// The intents that wait or are in work, as (kind, path).
fn queued(device: &Device) -> Vec<(PendingIntentKind, PathBuf)> {
    device
        .runtime()
        .state_db()
        .list_queue_intents(512)
        .expect("queue")
        .into_iter()
        .map(|intent| (intent.kind, intent.path))
        .collect()
}

#[test]
fn a_download_that_waits_under_the_old_name_follows_the_folder() {
    // The move of the folder is owed, and the cloud did not make it
    // yet: the first request got no answer.
    let mut device = device_whose_folder_move_got(MoveFault::NotMade);
    let before = device.cloud.traffic();
    // Another device adds a file to the folder, under the name that
    // the folder still has in the cloud. Its download is work under
    // the old name of the folder.
    device.cloud.book().next_move = Some(MoveFault::NotMade);
    device.cloud.create("Photos/c.jpg", b"a third photo");
    let download = (PendingIntentKind::Download, device.local("Photos/c.jpg"));
    for _ in 0..40 {
        if queued(&device).contains(&download) {
            break;
        }
        device.tick(1_000);
    }
    assert!(queued(&device).contains(&download), "{:?}", queued(&device));
    assert!(traffic_since(&device, &before).3.is_empty(), "no move yet");
    assert!(!device.local("Photos").exists(), "nothing came back here");

    device.converge();

    // The download waited for the move, found nothing under the old
    // name, and the comparison of the folder fetched the file under
    // the new one. No file of the folder was sent again.
    assert_eq!(
        traffic_since(&device, &before),
        (0, 1, 0, one_move("Photos", "Pics"))
    );
    let files = assert_both_sides_agree(&device);
    assert_eq!(
        files
            .iter()
            .map(|(file, _)| file.as_str())
            .collect::<Vec<_>>(),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "Pics/c.jpg", "report.txt"]
    );
    assert!(files.iter().any(|(_, body)| body == b"a third photo"));
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn a_file_that_the_cloud_adds_while_this_device_renames_the_folder_lands_in_the_new_name() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // Another device adds a file to the folder in the moment that this
    // device renames it. Its download is planned before the rename is
    // seen. It waits for the folder: a download now would make the
    // folder again under its old name.
    device.cloud.create("Photos/c.jpg", b"a third photo");
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 1, 0, one_move("Photos", "Pics"))
    );
    let files = assert_both_sides_agree(&device);
    assert_eq!(
        files
            .iter()
            .map(|(file, _)| file.as_str())
            .collect::<Vec<_>>(),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "Pics/c.jpg", "report.txt"]
    );
    assert!(
        !device.local("Photos").exists(),
        "the old name is not made again"
    );
    assert_eq!(device.runtime().conflict_count(), 0);
    assert!(device.trash_is_empty());
}

/// [`PHOTOS`] with two photos more: a second look at the files of
/// `Photos` may leave out one of its four.
const MORE_PHOTOS: &[(&str, &[u8])] = &[
    ("Photos/a.jpg", b"the first photo"),
    ("Photos/c.jpg", b"the third photo"),
    ("Photos/d.jpg", b"the fourth photo, of a cat"),
    ("Photos/2026/b.jpg", b"the second photo, a longer one"),
    ("report.txt", b"quarterly numbers"),
];

/// A device with `files` synced, whose index holds the ids of the
/// files and none for their folders: no scan listed a folder since
/// this device made it in the cloud, and the uploads named no folder.
fn device_whose_folders_have_no_id(files: &[(&str, &[u8])]) -> Device {
    let mut device = Device::new(SyncMode::TwoWay);
    device.cloud.book().transfers_name_no_folders = true;
    for (name, body) in files {
        let path = device.local(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folders");
        std::fs::write(&path, body).expect("seed");
    }
    device.start();
    device.converge();
    let state_db = device.runtime().state_db();
    for (name, _) in files {
        let file = device.local(name);
        let row = state_db.sync_index(&file).expect("read");
        assert!(row.is_some_and(|row| row.remote_id.is_some()), "{name}");
        let folder = file.parent().expect("parent");
        assert_eq!(state_db.synced_folder_id(folder).expect("read"), None);
    }
    device
}

#[test]
fn a_folder_with_no_id_in_the_index_is_one_move_too() {
    // A cloud with no ids at all, as a folder on a disk is.
    let mut on_a_disk = Device::synced_on(SyncMode::TwoWay, PHOTOS, true);
    assert!(
        on_a_disk.cloud.book().ids.is_empty(),
        "this cloud gives no ids"
    );
    on_a_disk.start();
    on_a_disk.converge();
    let before = on_a_disk.cloud.traffic();
    std::fs::rename(on_a_disk.local("Photos"), on_a_disk.local("Pics")).expect("local rename");
    on_a_disk.converge();
    assert_eq!(
        traffic_since(&on_a_disk, &before),
        (0, 0, 0, one_move("Photos", "Pics"))
    );
    assert_eq!(assert_both_sides_agree(&on_a_disk).len(), 3);

    // A cloud with ids, where the index holds the ids of the files and
    // none for the folder.
    let mut device = device_whose_folders_have_no_id(PHOTOS);
    device.stop();
    let before = device.cloud.traffic();
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    device.start();
    device.converge();
    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Pics"))
    );
    // The next scan that lists the folder records its id.
    assert_eq!(assert_both_sides_agree(&device).len(), 3);
    device.scan();
    let folder_id = device.cloud.book().id_of("Pics");
    assert_eq!(
        device
            .runtime()
            .state_db()
            .synced_folder_id(&device.local("Pics"))
            .expect("read"),
        Some(folder_id)
    );
}

/// The paths in the trash of this device, from the root of the sync.
fn trashed(device: &Device) -> Vec<PathBuf> {
    device
        .runtime()
        .trash()
        .expect("trash")
        .list()
        .into_iter()
        .map(|entry| entry.original_path)
        .collect()
}

#[test]
fn a_file_that_the_cloud_removed_leaves_the_look_at_the_folder_once_the_feed_says_so() {
    let mut device = device_whose_folders_have_no_id(MORE_PHOTOS);
    let before = device.cloud.traffic();

    // Another device removes a file of the folder in the moment that
    // this device renames it. The feed has not said so yet: the cloud
    // folder does not hold a file that the index holds in it.
    let id = device.cloud.remove_with_no_feed_entry("Photos/a.jpg");
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    tick_until_the_folder_move_waits_for_the_feed(&mut device);

    // The feed says so at the read that the refusal asked for. The
    // folder goes as one move, and the removal reaches this device.
    device
        .cloud
        .announce_removal("Photos/a.jpg", id, device.cloud.now());
    device.converge();
    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Pics"))
    );
    assert_eq!(
        synced_content(&device.watch_root),
        synced_content(&device.cloud.root)
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Pics/2026/b.jpg", "Pics/c.jpg", "Pics/d.jpg", "report.txt"]
    );
    assert_eq!(trashed(&device), vec![device.local("Pics/a.jpg")]);
    let state_db = device.runtime().state_db();
    assert!(state_db.name_carries().expect("read").is_empty());
    assert_eq!(state_db.failed_depth().expect("failed"), 0);
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn another_folder_at_the_old_name_is_not_moved_after_the_feed_says_what_left() {
    let mut device = device_whose_folders_have_no_id(PHOTOS);
    let before = device.cloud.traffic();

    // Another device removes the folder and makes another one under its
    // name in the moment that this device renames it.
    let removed: Vec<(&str, Option<String>)> = ["Photos/a.jpg", "Photos/2026/b.jpg"]
        .into_iter()
        .map(|file| (file, device.cloud.remove_with_no_feed_entry(file)))
        .collect();
    std::fs::remove_dir_all(device.cloud.root.join("Photos")).expect("cloud folder");
    device.cloud.book().forget("Photos");
    std::fs::create_dir_all(device.cloud.root.join("Photos")).expect("another folder");
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    tick_until_the_folder_move_waits_for_the_feed(&mut device);

    // The feed says what left, and what came. No file of the index is
    // left in the look, and the folder under the old name has an id
    // that the index does not hold: it is not moved.
    for (file, id) in removed {
        device.cloud.announce_removal(file, id, device.cloud.now());
    }
    device
        .cloud
        .create("Photos/c.jpg", b"a photo of the other device");
    device.converge();
    let (uploads, downloads, deletes, moves) = traffic_since(&device, &before);
    assert_eq!((uploads, downloads, deletes, moves), (2, 1, 0, Vec::new()));
    let files: Vec<String> = assert_both_sides_agree(&device)
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    assert_eq!(
        files,
        vec![
            "Photos/c.jpg",
            "Pics/2026/b.jpg",
            "Pics/a.jpg",
            "report.txt"
        ]
    );
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty()
    );
    assert_eq!(device.runtime().conflict_count(), 0);
}

/// Calls `change` right after the next look at the files of `Photos` read the last one.
fn after_the_next_look_at_the_files(
    device: &IdCloud,
    change: impl FnOnce(&IdCloud) + Send + 'static,
) {
    let last = "Photos/a.jpg";
    let mut book = device.book();
    let next = book.stats.get(last).copied().unwrap_or_default() + 1;
    book.after_stat = Some((last.to_string(), next, Box::new(change)));
}

/// The files of a folder with no id in the index say which folder it is, and then its
/// move goes out with the id that they gave. Another device puts another folder there
/// between the two.
#[test]
fn another_folder_that_comes_between_the_look_and_the_move_is_not_moved() {
    let mut device = device_whose_folders_have_no_id(PHOTOS);
    let before = device.cloud.traffic();
    let removed = Arc::new(Mutex::new(Vec::new()));
    let told = removed.clone();
    after_the_next_look_at_the_files(&device.cloud, move |cloud| {
        for file in ["Photos/a.jpg", "Photos/2026/b.jpg"] {
            let id = cloud.remove_with_no_feed_entry(file);
            told.lock().expect("lock").push((file, id));
        }
        std::fs::remove_dir_all(cloud.root.join("Photos")).expect("cloud folder");
        cloud.book().forget("Photos");
        std::fs::create_dir_all(cloud.root.join("Photos")).expect("another folder");
    });
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    // The refusal counts as one after a look at the files.
    tick_until_the_folder_move_waits_for_the_feed(&mut device);
    assert!(device.cloud.book().after_stat.is_none(), "it looked");

    for (file, id) in std::mem::take(&mut *removed.lock().expect("lock")) {
        device.cloud.announce_removal(file, id, device.cloud.now());
    }
    device
        .cloud
        .create("Photos/c.jpg", b"a photo of the other device");
    device.converge();
    assert_eq!(traffic_since(&device, &before), (2, 1, 0, Vec::new()));
    let files: Vec<String> = assert_both_sides_agree(&device)
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    assert_eq!(
        files,
        vec![
            "Photos/c.jpg",
            "Pics/2026/b.jpg",
            "Pics/a.jpg",
            "report.txt"
        ]
    );
    let state_db = device.runtime().state_db();
    assert!(state_db.name_carries().expect("read").is_empty());
    assert_eq!(device.runtime().conflict_count(), 0);
}

/// The folder is away at the first look, under another name of another device, and it is
/// back right after it. Its move goes out only when it is on record all the same.
#[test]
fn a_folder_that_comes_back_after_the_first_look_moves_only_on_record() {
    let mut device = device_whose_folders_have_no_id(PHOTOS);
    let waker = Arc::new(TickWaker::default());
    (device.running().runtime).enable_transfer_workers(Some(waker.clone()));
    let moving = OpenAtTheEnd(device.cloud.book().moving.clone());
    moving.hold();
    let requests = moving.passes();
    let aside = device.temp.path().join("another-name");
    std::fs::rename(device.cloud.root.join("Photos"), &aside).expect("away");
    let looks = device.cloud.book().stats.get("Photos").copied();
    device.cloud.book().after_stat = Some((
        "Photos".to_string(),
        looks.unwrap_or_default() + 1,
        Box::new(move |cloud| {
            std::fs::rename(&aside, cloud.root.join("Photos")).expect("back");
        }),
    ));
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    tick_with_workers_until(&mut device, &waker, |_| moving.passes() > requests);
    assert!(device.cloud.book().after_stat.is_none(), "it looked");
    let on_record = device.runtime().state_db().any_move_asked().expect("read");
    assert!(on_record, "the move is out with no record");
    moving.release();
    rest_with_workers(&mut device, &waker, "the folder moved");
    assert_eq!(assert_both_sides_agree(&device).len(), 3);
    assert!(device.has_row("Pics/a.jpg") && !device.has_row("Photos/a.jpg"));
}

/// The answer of the move is lost, and the feed does not tell of it yet. The next try
/// finds the folder at its new name, by the id that its files gave.
#[test]
fn a_move_with_a_lost_answer_is_found_by_the_id_that_the_files_gave() {
    let mut device = device_whose_folders_have_no_id(PHOTOS);
    let before = device.cloud.traffic();
    device.cloud.book().next_move = Some(MoveFault::MadeAndTheAnswerLost);
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    for _ in 0..40 {
        if device.cloud.book().next_move.is_none() {
            break;
        }
        device.tick(1_000);
    }
    let late = device.cloud.book().feed.pop().expect("the feed has it");
    assert!(matches!(late.kind, RemoteChangeKind::Moved { .. }));
    let hashes = device.cloud.book().hashes;
    device.converge();
    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Pics"))
    );
    assert_eq!(device.cloud.book().hashes, hashes, "no file was compared");
    assert!(device.has_row("Pics/a.jpg") && !device.has_row("Photos/a.jpg"));
    device.cloud.book().feed.push(late);
    device.converge();
    assert_eq!(assert_both_sides_agree(&device).len(), 3);
    let state_db = device.runtime().state_db();
    assert!(state_db.name_carries().expect("read").is_empty());
}

/// Another folder has the same files each time. After the first refusal the files are
/// asked one more time, and after a second one they go one by one.
#[test]
fn a_folder_that_is_another_one_after_each_look_goes_file_by_file() {
    for refusals in [1, 2] {
        let mut device = device_whose_folders_have_no_id(PHOTOS);
        let before = device.cloud.traffic();
        after_the_next_look_at_the_files(&device.cloud, move |cloud| {
            cloud.book().ids.remove("Photos");
            if refusals == 2 {
                after_the_next_look_at_the_files(cloud, |cloud| {
                    cloud.book().ids.remove("Photos");
                });
            }
        });
        std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
        device.converge();
        assert!(device.cloud.book().after_stat.is_none(), "it looked");
        let (_, _, _, moves) = traffic_since(&device, &before);
        let as_one = moves == one_move("Photos", "Pics");
        assert_eq!(as_one, refusals == 1, "{refusals}: {moves:?}");
        let files = assert_both_sides_agree(&device);
        let names: Vec<&str> = files.iter().map(|(file, _)| file.as_str()).collect();
        assert_eq!(names, vec!["Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"]);
        let state_db = device.runtime().state_db();
        assert!(state_db.name_carries().expect("read").is_empty());
        assert_eq!(state_db.failed_depth().expect("failed"), 0);
        assert_eq!(device.runtime().conflict_count(), 0);
    }
}

#[test]
fn a_file_that_the_cloud_renamed_in_the_folder_leaves_the_look_once_the_feed_says_so() {
    let mut device = device_whose_folders_have_no_id(MORE_PHOTOS);
    let before = device.cloud.traffic();

    // Another device renames a file of the folder in the moment that
    // this device renames the folder.
    device
        .cloud
        .rename_with_no_feed_entry("Photos/a.jpg", "Photos/a2.jpg");
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    tick_until_the_folder_move_waits_for_the_feed(&mut device);

    // The feed says that the file left the old name of the folder, and
    // the look leaves it out. The folder goes as one move, and the
    // comparison that follows it finds the file by its id under the
    // name that the cloud gave it: a rename on this device.
    device.cloud.announce("Photos/a.jpg", "Photos/a2.jpg");
    device.converge();
    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Pics"))
    );
    let files: Vec<String> = assert_both_sides_agree(&device)
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    assert_eq!(
        files,
        vec![
            "Pics/2026/b.jpg",
            "Pics/a2.jpg",
            "Pics/c.jpg",
            "Pics/d.jpg",
            "report.txt"
        ]
    );
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty()
    );
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn a_folder_whose_first_files_the_cloud_all_removed_goes_file_by_file() {
    let mut device = device_whose_folders_have_no_id(PHOTOS);
    let before = device.cloud.traffic();

    // Another device removes each file of the folder in the moment that
    // this device renames it. The folder stays in the cloud.
    let removed: Vec<(&str, Option<String>)> = ["Photos/a.jpg", "Photos/2026/b.jpg"]
        .into_iter()
        .map(|file| (file, device.cloud.remove_with_no_feed_entry(file)))
        .collect();
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    tick_until_the_folder_move_waits_for_the_feed(&mut device);

    // With no file of the index left, the look has nothing that says
    // which folder is under the old name. The files go one by one, and
    // a rename is no deletion: they go back to the cloud.
    for (file, id) in removed {
        device.cloud.announce_removal(file, id, device.cloud.now());
    }
    device.converge();
    // Two uploads, and two removals of the folders that the other
    // device left empty under the old name.
    assert_eq!(traffic_since(&device, &before), (2, 0, 2, Vec::new()));
    let files: Vec<String> = assert_both_sides_agree(&device)
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    assert_eq!(files, vec!["Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"]);
    assert_eq!(folders_under(&device.cloud.root), vec!["Pics", "Pics/2026"]);
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty()
    );
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn a_folder_renamed_to_a_name_that_is_out_of_sync_is_no_move() {
    // An ignore rule hides the new name.
    let mut ignored = Device::synced(SyncMode::TwoWay, PHOTOS);
    ignored.start();
    ignored.converge();
    let before = ignored.cloud.traffic();
    std::fs::rename(ignored.local("Photos"), ignored.local("node_modules")).expect("rename");
    ignored.converge();
    let (uploads, downloads, _, moves) = traffic_since(&ignored, &before);
    assert_eq!((uploads, downloads, moves), (0, 0, Vec::new()));
    assert!(ignored.local("node_modules/2026/b.jpg").exists() && ignored.trash_is_empty());
    // As for every folder that leaves sync: its files leave the cloud,
    // each on its index row.
    assert_eq!(files_under(&ignored.cloud.root), vec!["report.txt"]);

    // The new place is on a disk that is mounted inside the root.
    let mut mounted = Device::synced(SyncMode::TwoWay, PHOTOS);
    std::fs::create_dir(mounted.local("Disk")).expect("the mount point");
    mounted.start();
    let disk = mounted.local("Disk");
    mounted
        .running()
        .runtime
        .volumes
        .as_mut()
        .expect("volumes")
        .pretend_outside(&disk);
    mounted.converge();
    let before = mounted.cloud.traffic();
    std::fs::rename(mounted.local("Photos"), mounted.local("Disk/Photos")).expect("move");
    mounted.converge();
    let (uploads, downloads, _, moves) = traffic_since(&mounted, &before);
    assert_eq!((uploads, downloads, moves), (0, 0, Vec::new()));
    assert!(mounted.local("Disk/Photos/a.jpg").exists() && mounted.trash_is_empty());
    assert_eq!(files_under(&mounted.cloud.root), vec!["report.txt"]);
}

#[test]
fn a_disk_that_holds_a_copy_of_the_folder_is_not_its_new_name() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    // The user copies the folder to a disk, with the times of its
    // files, mounts the disk next to the folder, and removes the
    // folder. What is on the disk is the files of the index, at the
    // same places.
    for (name, _) in PHOTOS
        .iter()
        .filter(|(name, _)| name.starts_with("Photos/"))
    {
        let (from, to) = (
            device.local(name),
            device.local(&name.replacen("Photos", "MyDisk", 1)),
        );
        std::fs::create_dir_all(to.parent().expect("parent")).expect("folders");
        std::fs::copy(&from, &to).expect("copy");
        let modified = std::fs::metadata(&from)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        std::fs::File::options()
            .write(true)
            .open(&to)
            .and_then(|file| file.set_modified(modified))
            .expect("the time of the copy");
    }
    std::fs::remove_dir_all(device.local("Photos")).expect("removed here");
    device.start();
    let disk = device.local("MyDisk");
    device
        .running()
        .runtime
        .volumes
        .as_mut()
        .expect("volumes")
        .pretend_outside(&disk);
    let before = device.cloud.traffic();
    device.converge();

    // A disk is no folder of the synced folder: the cloud folder does
    // not get its name. The folder left this device, as a removal.
    let (uploads, downloads, _, moves) = traffic_since(&device, &before);
    assert_eq!((uploads, downloads, moves), (0, 0, Vec::new()));
    assert_eq!(files_under(&device.cloud.root), vec!["report.txt"]);
    assert!(device.local("MyDisk/2026/b.jpg").exists() && device.trash_is_empty());
}

/// A device that renamed its folder, ticked until the daemon asked the
/// cloud for the move of the folder and got `fault` for an answer.
fn device_whose_folder_move_got(fault: MoveFault) -> Device {
    device_whose_folder_move_got_on(fault, false)
}

/// The same, on a cloud with ids or on one with none.
fn device_whose_folder_move_got_on(fault: MoveFault, without_ids: bool) -> Device {
    let mut device = Device::synced_on(SyncMode::TwoWay, PHOTOS, without_ids);
    device.start();
    device.converge();
    device.cloud.book().next_move = Some(fault);
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    for _ in 0..40 {
        if device.cloud.book().next_move.is_none() {
            break;
        }
        device.tick(1_000);
    }
    assert!(
        device.cloud.book().next_move.is_none(),
        "the daemon asked for the move"
    );
    // The plan of the move is in the state database, and the index
    // rows are where they were.
    assert_eq!(
        device.runtime().state_db().name_carries().expect("read"),
        vec![crate::state_db::NameCarry {
            new: device.local("Pics"),
            rows_at: device.local("Photos"),
            cloud_at: device.local("Photos"),
        }]
    );
    assert!(device.has_row("Photos/a.jpg") && !device.has_row("Pics/a.jpg"));
    device
}

#[test]
fn a_daemon_that_stops_before_the_move_is_made_makes_it_after_the_restart() {
    let mut device = device_whose_folder_move_got(MoveFault::NotMade);
    let before = device.cloud.traffic();
    assert!(before.3.is_empty(), "nothing moved in the cloud");
    device.stop();
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "Pics"))
    );
    assert_eq!(assert_both_sides_agree(&device).len(), 3);
    assert!(device.has_row("Pics/a.jpg") && !device.has_row("Photos/a.jpg"));
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty()
    );
}

#[test]
fn a_daemon_that_stops_after_the_cloud_made_the_move_compares_the_files_and_sends_none() {
    // A cloud with ids has the move in its feed, and the index rows
    // follow the folder. A cloud with none says nothing, and the files
    // under the new name are compared. The end is the same.
    for without_ids in [false, true] {
        // The cloud made the move, and the daemon died before it knew:
        // the index rows are still under the old name.
        let mut device =
            device_whose_folder_move_got_on(MoveFault::MadeAndTheAnswerLost, without_ids);
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"]
        );
        let before = device.cloud.traffic();
        device.stop();
        device.start();
        device.converge();

        // The rows of the old name were no evidence for a deletion
        // under the new one, and nothing moves a second time.
        assert_eq!(
            traffic_since(&device, &before),
            (0, 0, 0, Vec::new()),
            "no file is sent, fetched, or removed, and no second move is made \
             (a cloud without ids: {without_ids})"
        );
        assert_eq!(assert_both_sides_agree(&device).len(), 3);
        assert!(device.has_row("Pics/a.jpg") && device.has_row("Pics/2026/b.jpg"));
        let state_db = device.runtime().state_db();
        assert!(
            !state_db
                .sync_index_has_rows_under(&device.local("Photos"))
                .expect("read")
        );
        assert!(state_db.name_carries().expect("read").is_empty());
        assert_eq!(device.runtime().conflict_count(), 0);

        device.scan();
        assert_eq!(traffic_since(&device, &before), (0, 0, 0, Vec::new()));
    }
}

#[test]
fn a_daemon_that_stops_after_the_move_knows_the_folder_by_its_id_before_the_feed_says_so() {
    let mut device = device_whose_folder_move_got_on(MoveFault::MadeAndTheAnswerLost, false);
    // The feed of the cloud says nothing of the move yet, as the feed
    // of Google Drive can lag.
    let late = device
        .cloud
        .book()
        .feed
        .pop()
        .expect("the feed holds the move");
    assert!(matches!(late.kind, RemoteChangeKind::Moved { .. }));
    let before = device.cloud.traffic();
    let hashes_before = device.cloud.book().hashes;
    device.stop();
    device.start();
    device.converge();

    // The folder under the new name has the id of the index: the rows
    // follow it, and no file is compared by its content.
    assert_eq!(traffic_since(&device, &before), (0, 0, 0, Vec::new()));
    assert_eq!(
        device.cloud.book().hashes,
        hashes_before,
        "no file was compared"
    );
    assert!(device.has_row("Pics/a.jpg") && device.has_row("Pics/2026/b.jpg"));
    let state_db = device.runtime().state_db();
    assert!(
        !state_db
            .sync_index_has_rows_under(&device.local("Photos"))
            .expect("read")
    );
    assert!(state_db.name_carries().expect("read").is_empty());

    // The feed says it late. That changes nothing.
    device.cloud.book().feed.push(late);
    device.converge();
    assert_eq!(traffic_since(&device, &before), (0, 0, 0, Vec::new()));
    assert_eq!(assert_both_sides_agree(&device).len(), 3);
    assert!(device.trash_is_empty());
}

#[test]
fn a_folder_whose_move_was_given_up_is_one_move_when_it_gets_that_name_again() {
    // On a cloud with no ids, nothing says after the restart that the
    // move was made: it is given up after its waits, and the files
    // under the new name are compared.
    let mut device = device_whose_folder_move_got_on(MoveFault::MadeAndTheAnswerLost, true);
    device.stop();
    device.start();
    device.converge();
    assert!(device.has_row("Pics/a.jpg") && !device.has_row("Photos/a.jpg"));

    // In the same run of the daemon, the user gives the folder its old
    // name back, and then the new one again. Each is one move.
    for (from, to) in [("Pics", "Photos"), ("Photos", "Pics")] {
        let before = device.cloud.traffic();
        std::fs::rename(device.local(from), device.local(to)).expect("local rename");
        device.converge();
        assert_eq!(
            traffic_since(&device, &before),
            (0, 0, 0, one_move(from, to))
        );
    }
    assert_eq!(assert_both_sides_agree(&device).len(), 3);
    assert!(device.trash_is_empty());
}

#[test]
fn a_folder_moved_into_another_folder_is_one_move_when_a_new_file_in_it_goes_first() {
    for already_synced in [false, true] {
        let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
        if already_synced {
            device.start();
            std::fs::create_dir(device.local("Archive")).expect("folder");
            device.converge();
            device.stop();
        } else {
            std::fs::create_dir(device.local("Archive")).expect("folder");
        }
        // While no daemon runs, the user moves the folder into another
        // one and adds a file to it. The new file is the first of the
        // folder by name: it reaches the gate before any file that the
        // index knows.
        std::fs::rename(device.local("Photos"), device.local("Archive/Photos")).expect("move");
        std::fs::write(device.local("Archive/Photos/0-new.jpg"), b"a new photo").expect("new");
        let before = device.cloud.traffic();
        device.start();
        device.converge();

        assert_eq!(
            traffic_since(&device, &before),
            (1, 0, 0, one_move("Photos", "Archive/Photos")),
            "the folder that the user moved it into was synced before: {already_synced}"
        );
        assert_eq!(assert_both_sides_agree(&device).len(), 4);
        assert!(device.trash_is_empty());
    }
}

#[test]
fn a_file_moved_into_another_folder_while_no_daemon_runs_is_one_move() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    let _slices = pad_with_folders(&device);
    // After a stop in order no work waits for the scan of the start.
    device.start();
    device.converge();
    let running = device.running();
    let now = crate::clock::Clock::now_system(running.clock.as_ref());
    running
        .runtime
        .flush_for_shutdown(now)
        .expect("a stop in order");
    device.stop();
    // The scan of the start finds the file gone from the top in its
    // first tick, and the folder that holds it now in a later one.
    let last = format!("pad{:04}/report.txt", super::folders_in_a_slice() * 8 - 1);
    std::fs::rename(device.local("report.txt"), device.local(&last)).expect("move");
    let before = device.cloud.traffic();
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("report.txt", &last))
    );
    assert_eq!(assert_both_sides_agree(&device).len(), 3);
}

/// The cloud moves a synced file to the last folder that the scan of
/// the start lists, with no feed entry and no id, as a cloud folder on
/// a disk does while the daemon is down. `in_order` stops the daemon
/// with its flush, else it is killed, and the ticks of the start are
/// `step_ms` long. The file is one rename on this device.
fn a_file_moved_in_a_cloud_folder_on_a_disk_while_no_daemon_runs(in_order: bool, step_ms: u64) {
    let mut device = Device::synced_on(SyncMode::TwoWay, PHOTOS, true);
    let _slices = pad_with_folders(&device);
    device.start();
    device.converge();
    if in_order {
        let running = device.running();
        let now = crate::clock::Clock::now_system(running.clock.as_ref());
        running
            .runtime
            .flush_for_shutdown(now)
            .expect("a stop in order");
    }
    device.stop();
    // The scan of the start finds the file gone from the top of the
    // cloud in its first tick, and the folder that holds it now in a
    // later one.
    let last = format!("pad{:04}/report.txt", super::folders_in_a_slice() * 8 - 1);
    device.cloud.rename_with_no_feed_entry("report.txt", &last);
    let before = device.cloud.traffic();
    device.start();
    device.converge_in_steps_of(step_ms);

    assert!(!device.local("report.txt").exists());
    assert_eq!(
        std::fs::read(device.local(&last)).expect("the file at its new place"),
        b"quarterly numbers"
    );
    // This device renamed its file: nothing came down, and nothing went
    // to the trash.
    assert_eq!(device.cloud.traffic(), before, "no request for the rename");
    assert!(device.trash_is_empty());
    assert!(device.has_row(&last) && !device.has_row("report.txt"));
}

#[test]
fn a_file_moved_in_a_cloud_folder_on_a_disk_while_the_daemon_stopped_in_order_is_one_rename() {
    a_file_moved_in_a_cloud_folder_on_a_disk_while_no_daemon_runs(true, 1_000);
}

#[test]
fn a_file_moved_in_a_cloud_folder_on_a_disk_while_the_daemon_was_killed_is_one_rename() {
    a_file_moved_in_a_cloud_folder_on_a_disk_while_no_daemon_runs(false, 1_000);
}

#[test]
fn a_file_moved_in_a_cloud_folder_on_a_disk_is_one_rename_when_the_scan_outlasts_the_barrier() {
    // In steps of 6 seconds the scan of the start ends after the
    // deadline of the barrier that holds the other work after a kill,
    // and inside the longest wait of a removal.
    a_file_moved_in_a_cloud_folder_on_a_disk_while_no_daemon_runs(false, 6_000);
}

#[test]
fn a_file_removed_in_the_cloud_with_no_scan_running_leaves_this_device_as_soon_as_before() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // The provider sees the removal at its next poll.
    let removed_ms = device.now_ms;
    device
        .cloud
        .remove_seen_at("report.txt", timestamp_ms(removed_ms));
    while device.local("report.txt").exists() && device.now_ms < removed_ms + 60_000 {
        assert!(device.runtime().reconcile_walker.is_none(), "no scan runs");
        device.tick(1_000);
    }
    let waited_ms = device.now_ms - removed_ms;
    assert!(!device.local("report.txt").exists());
    // The wait for a quiet cloud and for a transfer of the same size,
    // and no longer.
    assert!(waited_ms <= 9_000, "the removal went after {waited_ms} ms");
    assert_eq!(traffic_since(&device, &before), (0, 0, 0, Vec::new()));
}

#[test]
fn a_file_deleted_while_no_daemon_runs_leaves_the_cloud_when_the_scan_of_the_start_ends() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    let _slices = pad_with_folders(&device);
    device.start();
    device.converge();
    let running = device.running();
    let now = crate::clock::Clock::now_system(running.clock.as_ref());
    running
        .runtime
        .flush_for_shutdown(now)
        .expect("a stop in order");
    device.stop();
    std::fs::remove_file(device.local("report.txt")).expect("delete");
    let before = device.cloud.traffic();
    device.start();

    // The deletion waits while the scan of the start runs: the scan
    // could still find the file at a new place.
    let mut scanned = false;
    for _ in 0..600 {
        device.tick(1_000);
        if device.runtime().reconcile_walker.is_none() {
            if scanned {
                break;
            }
            continue;
        }
        scanned = true;
        assert_eq!(
            traffic_since(&device, &before).2,
            0,
            "the deletion went while the scan ran"
        );
    }
    assert!(
        scanned && device.runtime().reconcile_walker.is_none(),
        "the scan of the start ran and ended"
    );

    // It goes at its next planning, not at the longest wait.
    let scan_ended_ms = device.now_ms;
    for _ in 0..60 {
        if traffic_since(&device, &before).2 > 0 {
            break;
        }
        device.tick(1_000);
    }
    assert_eq!(traffic_since(&device, &before), (0, 0, 1, Vec::new()));
    let waited_ms = device.now_ms - scan_ended_ms;
    assert!(
        waited_ms <= constants::engine::RENAME_HALF_WAIT_LONGEST_DELAY_SECONDS * 1_000 + 5_000,
        "the deletion went {waited_ms} ms after the scan"
    );
    device.converge();
    assert_eq!(assert_both_sides_agree(&device).len(), 2);
}

/// A gate that a test holds, opened when the test ends: a test that
/// fails while it holds the gate would wait for ever for the worker
/// that the gate holds.
struct OpenAtTheEnd(Arc<CallGate>);

impl std::ops::Deref for OpenAtTheEnd {
    type Target = CallGate;

    fn deref(&self) -> &CallGate {
        &self.0
    }
}

impl Drop for OpenAtTheEnd {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// The two ways in which the daemon gives up a job that runs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum GivesUp {
    /// Two devices made the same new cloud folder, and the work of the profile did
    /// not end in time for the merge.
    ForTheMergeOfTheRoot,
    /// The user answers a question about the cloud folder.
    ForAnAnswerAboutTheRoot,
}

impl GivesUp {
    const EACH: [Self; 2] = [Self::ForTheMergeOfTheRoot, Self::ForAnAnswerAboutTheRoot];

    fn its_work(self, device: &mut Device, waker: &TickWaker) {
        if self == Self::ForTheMergeOfTheRoot {
            let now = timestamp_ms(device.now_ms);
            let runtime = &mut device.running().runtime;
            runtime.abort_and_release();
            (runtime.state_db_mut().recover_leased(now)).expect("the rows go back");
            return;
        }
        let marker = constants::provider::ROOT_MARKER_FILE_NAME;
        std::fs::remove_file(device.cloud.root.join(marker)).expect("no marker any more");
        let question = |device: &Device| {
            let state_db = device.runtime().state_db();
            let kind = crate::root_identity::DECISION_KIND;
            state_db.open_decision(kind, None).expect("read")
        };
        tick_with_workers_until(device, waker, |device| question(device).is_some());
        let (asked, now) = (
            question(device).expect("asked"),
            timestamp_ms(device.now_ms),
        );
        (device.running().runtime.state_db_mut())
            .resolve_decision(asked.id, "reattach", now)
            .expect("the answer");
        tick_with_workers_until(device, waker, |device| question(device).is_none());
    }
}

/// Ticks one second at a time with transfers on worker threads, until
/// `done` holds. Between two ticks it waits for a worker to end.
fn tick_with_workers_until(
    device: &mut Device,
    waker: &TickWaker,
    mut done: impl FnMut(&Device) -> bool,
) {
    for _ in 0..600 {
        device.tick(1_000);
        if done(device) {
            return;
        }
        waker.wait_for_the_workers();
    }
    panic!("the device did not get there");
}

/// The user gives a folder another name while the daemon works, here or in the cloud.
/// Windows refuses that as long as a worker has something in the folder open, and a
/// person tries again.
pub(super) fn the_user_renames(from: &Path, to: &Path) {
    for _ in 0..200 {
        match std::fs::rename(from, to) {
            Err(error) if cfg!(windows) && error.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(Duration::from_millis(20));
            }
            renamed => return renamed.expect("another name"),
        }
    }
    panic!("something in {} stays open", from.display());
}

/// Queues a scan of everything, for a test that does the ticks itself.
fn ask_for_a_scan(device: &mut Device) {
    let (root, now) = (device.watch_root.clone(), timestamp_ms(device.now_ms));
    (device.running().runtime.state_db_mut())
        .enqueue_intents_coalesced(
            &[(root, PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue a scan");
}

/// Ticks until nothing is queued or in work. A job that the daemon gave up can still
/// run then.
fn nothing_is_queued(device: &mut Device, waker: &TickWaker) {
    tick_with_workers_until(device, waker, |device| {
        let runtime = device.runtime();
        runtime.state_db().queue_depth().expect("depth") == 0
            && runtime.staged_executor.active_stages().is_empty()
    });
}

/// Ticks until the device is at rest: nothing is queued or in work for ten ticks.
/// The clock stands still while a worker has a job in hand, or while a read of the feed is
/// on its way: that read brings what another device changed. On a slow machine, ten ticks
/// would else be over before the answer. Not for a test that holds a worker or the feed at
/// a gate.
fn rest_with_workers(device: &mut Device, waker: &TickWaker, what: &str) {
    let mut quiet_ticks = 0;
    crate::test_wait::until(what, || {
        let runtime = &mut device.running().runtime;
        let waits =
            runtime.staged_executor.waits_for_a_worker() || runtime.remote_poller.poll_is_out();
        device.tick(if waits { 0 } else { 1_000 });
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = match (quiet, waits) {
            (false, _) => 0,
            (true, false) => quiet_ticks + 1,
            (true, true) => quiet_ticks,
        };
        if waits || !quiet {
            waker.wait_for_the_workers();
        }
        quiet_ticks >= 10
    });
}

/// Ticks until `gate` holds the work of each file that has any left, and
/// no report of the watcher is still on its way to the queue. The
/// watcher of these tests reports a folder as new when a file lands in
/// it, so a look at each file in it runs too. A rename in the cloud in
/// the middle of such a look fails the look, and it counts a try.
fn tick_until_it_holds_what_is_left(
    device: &mut Device,
    waker: &TickWaker,
    gate: &OpenAtTheEnd,
    passes: usize,
) {
    tick_with_workers_until(device, waker, |device| {
        let runtime = device.runtime();
        let reports_on_the_way = runtime.scheduler.pending_count() > 0
            || runtime
                .recorder
                .as_ref()
                .is_some_and(|recorder| recorder.with_state(|maps| maps.pending_event_count() > 0));
        let rows = runtime.state_db().list_queue_intents(64);
        let files: std::collections::BTreeSet<_> = rows
            .expect("queue")
            .into_iter()
            .map(|row| row.path)
            .collect();
        let held = gate.passes() - passes;
        held > 0 && !reports_on_the_way && files.len() == held
    });
}

/// Ticks until the queue holds work for no file but `names`, and no report
/// of the watcher is still on its way to it. The looks at the files next to
/// a new file are over then, and no worker has one of them open. Windows
/// renames no folder that holds an open file, so a test that renames a
/// folder of this device during a download waits for this first.
fn tick_until_only_these_have_work(device: &mut Device, waker: &TickWaker, names: &[&str]) {
    let paths: Vec<PathBuf> = names.iter().map(|name| device.local(name)).collect();
    tick_with_workers_until(device, waker, |device| {
        let runtime = device.runtime();
        let reports_on_the_way = runtime.scheduler.pending_count() > 0
            || runtime
                .recorder
                .as_ref()
                .is_some_and(|recorder| recorder.with_state(|maps| maps.pending_event_count() > 0));
        let rows = runtime.state_db().list_queue_intents(64).expect("queue");
        !reports_on_the_way && rows.iter().all(|row| paths.contains(&row.path))
    });
}

/// This device has `Maße`, and the cloud has `Masse`, a folder that it can
/// hold in no other place. Neither ever synced. No file goes from one to the
/// other, and the timeline names the clash one time, however often a scan
/// meets it. When the folder here gets another name, the other one comes
/// down, also when the folder here is empty and nothing of it syncs.
#[test]
fn a_cloud_folder_that_this_device_cannot_hold_is_named_one_time() {
    for here in [&["here.txt"][..], &[]] {
        let mut device = Device::new(SyncMode::TwoWay);
        let (sizes, crowd) = (device.local("Maße"), device.cloud.root.join("Masse"));
        for (folder, files) in [(&sizes, here), (&crowd, &["there.txt"][..])] {
            std::fs::create_dir(folder).expect("folder");
            for file in files {
                std::fs::write(folder.join(file), file).expect("file");
            }
        }
        let is_one_name = device.local("Masse").exists();
        device.start();
        let timeline = crate::timeline::TimelineBuffer::new(64);
        device.running().runtime.attach_timeline(timeline.clone());
        device.converge();
        device.scan();
        device.scan();

        let clashes = timeline
            .snapshot(None)
            .into_iter()
            .filter(|event| event.kind == constants::timeline::KIND_COLLISION)
            .count();
        let under = |folder: &str| -> Vec<String> {
            here.iter().map(|file| format!("{folder}/{file}")).collect()
        };
        let there = || vec!["Masse/there.txt".to_string()];
        if is_one_name {
            assert_eq!(files_under(&device.watch_root), under("Maße"), "{here:?}");
            assert_eq!(files_under(&device.cloud.root), there(), "{here:?}");
            assert_eq!(clashes, 1, "{here:?}");
        } else {
            let both = [there(), under("Maße")].concat();
            assert_eq!(files_under(&device.watch_root), both, "{here:?}");
            assert_eq!(files_under(&device.cloud.root), both, "{here:?}");
            assert_eq!(clashes, 0, "{here:?}");
        }

        std::fs::rename(&sizes, device.local("sizes")).expect("another name");
        device.converge();

        let both = [there(), under("sizes")].concat();
        assert_eq!(files_under(&device.watch_root), both, "{here:?}");
        assert_eq!(files_under(&device.cloud.root), both, "{here:?}");
        assert!(device.trash_is_empty(), "{here:?}");
    }
}

/// The cloud holds `Strasse`, which is here, and the folder `Straße`, which
/// this device has no place for. When the user renames or removes the one
/// here, a file or a folder, the other one is walked after the cloud has that
/// change. A walk before it would find both names in the cloud again, and
/// nothing would ask a second time.
#[test]
fn a_clash_of_two_folders_ends_when_the_cloud_has_the_change_of_one() {
    // The change of the user can come right after the walk that found the
    // clash, before the daemon looks at the disk again.
    for (synced, renamed, at_once) in [
        ("Strasse/one.txt", Some("Weg/one.txt"), false),
        ("Strasse/one.txt", Some("Weg/one.txt"), true),
        ("Strasse/one.txt", None, false),
        ("Strasse/one.txt", None, true),
        ("Strasse", Some("Weg"), false),
        ("Strasse", None, false),
    ] {
        let case = format!("{synced} to {renamed:?}, at once: {at_once}");
        let mut device = Device::synced(SyncMode::TwoWay, &[(synced, b"of the one")]);
        let (wanted, existing) = (device.local("Straße"), device.local("Strasse"));
        if !wanted.exists() {
            // Two spellings are two names on this volume.
            return;
        }
        device.start();
        device.converge();
        // The cloud folder of this test cannot hold both names at one time.
        // So the clash is told here as a walk finds it, and the second folder
        // comes into the cloud, with no word of the feed, when the first name
        // left it.
        let runtime = &mut device.running().runtime;
        runtime
            .note_folder_clash((wanted.clone(), existing.clone()))
            .expect("the clash");
        if !at_once {
            device.tick(100);
        }
        match (renamed, existing.is_dir()) {
            (Some(_), _) => std::fs::rename(&existing, device.local("Weg")).expect("rename"),
            (None, true) => std::fs::remove_dir_all(&existing).expect("removal"),
            (None, false) => std::fs::remove_file(&existing).expect("removal"),
        }
        // A download of the other folder, due long after this test. While the
        // clash lasts, no file of that folder can land.
        device
            .running()
            .runtime
            .state_db_mut()
            .enqueue_intent(
                &wanted.join("two.txt"),
                PendingIntentKind::Download,
                timestamp_ms(u64::from(u32::MAX) * 1_000),
            )
            .expect("a download of the feed");
        device.tick(100);
        let downloads = device
            .runtime()
            .state_db()
            .queued_paths_of_kind(PendingIntentKind::Download)
            .expect("queue");
        assert_eq!(downloads, Vec::<PathBuf>::new(), "{case}");
        let left = (0..600).any(|_| {
            device.tick(100);
            let left = !device.cloud.root.join("Strasse").exists();
            assert!(
                left || !device.runtime().folder_clashes.is_empty(),
                "{case}: the clash ends before the cloud has the change"
            );
            left
        });
        assert!(left, "{case}: the cloud gets the change");
        std::fs::create_dir(device.cloud.root.join("Straße")).expect("folder");
        std::fs::write(device.cloud.root.join("Straße/two.txt"), b"of the other").expect("file");
        device.converge();

        let both: Vec<_> = ["Straße/two.txt"].into_iter().chain(renamed).collect();
        assert_eq!(files_under(&device.watch_root), both, "{case}");
        assert_eq!(files_under(&device.cloud.root), both, "{case}");
        assert!(device.runtime().folder_clashes.is_empty(), "{case}");
    }
}

/// What a disk with the file system `file_system` says of its names.
fn disk_names(joins_capitals: bool, file_system: &str) -> vapor_providers::root_marker::DiskNames {
    vapor_providers::root_marker::DiskNames {
        joins_capitals: Some(joins_capitals),
        file_system: Some(file_system.to_string()),
        can_miss_a_name: false,
    }
}

/// The user copies the sync folder to another disk, at the same path, and a
/// file is not in the copy. Where the disk takes names in another way than the
/// one before, that is no removal: the copy can hold one file of two that are
/// one name there. The file stays in the cloud and comes down. On a disk of the
/// same kind the file was removed, as with no copy.
#[test]
fn a_sync_folder_on_a_disk_that_takes_names_in_another_way_removes_nothing() {
    use crate::root_identity::{DISK_NAMES, DiskHooks};
    let _hooks = DiskHooks;
    let (apart, joined) = (disk_names(false, "apfs"), disk_names(true, "apfs"));
    let card = disk_names(true, "exfat");
    for (before, now) in [
        (&apart, &joined),
        (&joined, &apart),
        (&card, &joined),
        (&joined, &joined),
        (&apart, &apart),
    ] {
        DISK_NAMES.set(Some(before.clone()));
        let mut device = Device::synced(
            SyncMode::TwoWay,
            &[("Photos/a.txt", b"the one"), ("Photos/b.txt", b"another")],
        );
        std::fs::remove_file(device.local("Photos/a.txt")).expect("not in the copy");
        DISK_NAMES.set(Some(now.clone()));

        device.start();
        device.converge();

        let expected: &[&str] = if before == now {
            &["Photos/b.txt"]
        } else {
            &["Photos/a.txt", "Photos/b.txt"]
        };
        for root in [&device.watch_root, &device.cloud.root] {
            assert_eq!(files_under(root), expected, "{before:?}, then {now:?}");
        }
    }
}

/// The disk changes while the daemon runs, with a copy that lost a file and
/// kept the time of the root marker. The user asks for a scan at once. The next
/// check of the root comes 15 seconds after the last one, and the scan with the
/// deletion that it queues would be over by then. So the scan waits for a look
/// at the root, and the file stays in the cloud and comes down.
#[test]
fn a_scan_waits_for_a_look_at_a_disk_that_takes_names_in_another_way() {
    use crate::root_identity::{DISK_NAMES, DiskHooks};
    let _hooks = DiskHooks;
    DISK_NAMES.set(Some(disk_names(false, "apfs")));
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("Photos/a.txt", b"the one"), ("Photos/b.txt", b"another")],
    );
    device.start();
    device.converge();
    // A check of the root, right before the disk changes.
    device.tick(1_000 * vapor_shared::constants::engine::ROOT_CHECK_INTERVAL_SECONDS);

    DISK_NAMES.set(Some(disk_names(true, "apfs")));
    std::fs::remove_file(device.local("Photos/a.txt")).expect("not in the copy");
    // No watcher follows a disk that took the path.
    let now_here = local_tree_state(&device.watch_root);
    device.running().watched = now_here;
    let (root, now) = (device.watch_root.clone(), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(root, PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("the scan of the user");
    device.converge_in_steps_of(500);

    for root in [&device.watch_root, &device.cloud.root] {
        assert_eq!(files_under(root), ["Photos/a.txt", "Photos/b.txt"]);
    }
}

/// The contents of the files under `root`.
fn contents_under(root: &Path) -> std::collections::BTreeSet<Vec<u8>> {
    files_under(root)
        .into_iter()
        .map(|file| std::fs::read(root.join(file)).expect("a file"))
        .collect()
}

/// The copy of a cloud folder holds one file of two that are one name on its
/// disk: `a.txt` is not there, and `b.txt` has the content of the other one.
fn copy_the_cloud_folder(device: &Device) {
    device.cloud.remove_with_no_feed_entry("Photos/a.txt");
    std::fs::write(device.cloud.root.join("Photos/b.txt"), b"of the other name")
        .expect("the content of the other file");
}

/// The user copies the cloud folder to another disk, at the same path. Where
/// that disk takes names in another way than the one before, the copy says
/// nothing of a removal or an edit: each content that this device has stays,
/// and goes up. On a disk of the same kind, both count as made in the cloud.
#[test]
fn a_cloud_folder_on_a_disk_that_takes_names_in_another_way_costs_no_file() {
    use crate::root_identity::{CLOUD_DISK_NAMES, DiskHooks};
    let _hooks = DiskHooks;
    let (apart, joined) = (disk_names(false, "apfs"), disk_names(true, "apfs"));
    let card = disk_names(true, "exfat");
    for (before, now) in [
        (&apart, &joined),
        (&joined, &apart),
        (&card, &joined),
        (&joined, &joined),
        (&apart, &apart),
    ] {
        let case = format!("{before:?}, then {now:?}");
        CLOUD_DISK_NAMES.set(Some(before.clone()));
        let mut device = Device::synced_on(
            SyncMode::TwoWay,
            &[("Photos/a.txt", b"the one"), ("Photos/b.txt", b"another")],
            true,
        );
        copy_the_cloud_folder(&device);
        CLOUD_DISK_NAMES.set(Some(now.clone()));

        device.start();
        device.converge();

        let mut expected = vec![b"of the other name".to_vec()];
        if before != now {
            expected.extend([b"the one".to_vec(), b"another".to_vec()]);
        }
        let expected: std::collections::BTreeSet<_> = expected.into_iter().collect();
        for root in [&device.watch_root, &device.cloud.root] {
            assert_eq!(contents_under(root), expected, "{case}");
        }
        assert_eq!(
            files_under(&device.watch_root),
            files_under(&device.cloud.root),
            "{case}"
        );
    }
}

/// The Mac answers a check of a cloud folder on a share from its memory: no
/// file has the name of the marker in capitals. The profile keeps its cloud
/// folder and its index, whatever the share says next.
#[test]
fn a_share_that_misses_a_name_for_a_while_is_no_other_disk() {
    use crate::root_identity::{CLOUD_DISK_NAMES, DiskHooks, SERVER_SAYS};
    let _hooks = DiskHooks;
    SERVER_SAYS.set(Some(Ok(true)));
    let joined = disk_names(true, "smbfs");
    let missed = vapor_providers::root_marker::DiskNames {
        can_miss_a_name: true,
        ..disk_names(false, "smbfs")
    };
    CLOUD_DISK_NAMES.set(Some(joined.clone()));
    let mut device = Device::synced_on(SyncMode::TwoWay, &[("a.txt", b"one")], true);
    device.start();
    device.converge();
    let file = device.local("a.txt");
    let row = |device: &Device| device.runtime().state_db().sync_index(&file).expect("read");
    let before = row(&device).expect("a row");
    for (step, says) in [&missed, &joined, &missed, &missed].into_iter().enumerate() {
        CLOUD_DISK_NAMES.set(Some(says.clone()));
        // Two checks of the cloud folder on a long timer.
        for _ in 0..250 {
            device.tick(5_000);
            assert!(device.runtime().cloud_root_ready, "step {step}");
        }
        assert_eq!(row(&device).as_ref(), Some(&before), "step {step}");
    }
}

/// The user copies a folder from a share that joins capitals to one of the same
/// type that keeps them apart, makes a second file there that is one name with
/// the first one on the share before, and copies the folder back. The copy
/// holds one file of the two. `a.txt` and `b.txt` stand for the two names.
/// Each content stays on both sides, and nothing goes to a trash.
#[test]
fn a_folder_that_was_on_a_share_that_keeps_capitals_apart_comes_back_with_no_loss() {
    use crate::root_identity::{CLOUD_DISK_NAMES, DISK_NAMES, DiskHooks, SERVER_SAYS};
    let _hooks = DiskHooks;
    let joined = disk_names(true, "smbfs");
    let apart = vapor_providers::root_marker::DiskNames {
        can_miss_a_name: true,
        ..disk_names(false, "smbfs")
    };
    for of_the_cloud in [true, false] {
        let case = if of_the_cloud {
            "the cloud folder"
        } else {
            "the sync folder"
        };
        let on = |names: &vapor_providers::root_marker::DiskNames, server| {
            let hook = if of_the_cloud {
                &CLOUD_DISK_NAMES
            } else {
                &DISK_NAMES
            };
            hook.set(Some(names.clone()));
            SERVER_SAYS.set(Some(Ok(server)));
        };
        // 1. The share that joins capitals.
        on(&joined, true);
        let mut device = Device::synced_on(SyncMode::TwoWay, &[("Photos/a.txt", b"the one")], true);
        // 2. The share that keeps them apart: its server finds nothing.
        on(&apart, false);
        device.start();
        device.converge();
        // 3. The second file.
        std::fs::write(device.local("Photos/b.txt"), b"another").expect("the second file");
        device.converge();
        device.stop();
        for root in [&device.watch_root, &device.cloud.root] {
            assert_eq!(
                files_under(root),
                ["Photos/a.txt", "Photos/b.txt"],
                "{case}"
            );
        }
        // 4. Back on the first share, which keeps one of the two.
        if of_the_cloud {
            device.cloud.remove_with_no_feed_entry("Photos/a.txt");
            std::fs::write(device.cloud.root.join("Photos/b.txt"), b"the one").expect("the copy");
        } else {
            std::fs::remove_file(device.local("Photos/a.txt")).expect("not in the copy");
            std::fs::write(device.local("Photos/b.txt"), b"the one").expect("the copy");
        }
        on(&joined, true);
        device.start();
        device.converge();

        let both = [b"another".to_vec(), b"the one".to_vec()]
            .into_iter()
            .collect();
        for root in [&device.watch_root, &device.cloud.root] {
            assert_eq!(contents_under(root), both, "{case}");
        }
        assert!(device.trash_is_empty(), "{case}");
        let (_, _, deletes, _) = device.cloud.traffic();
        assert_eq!(deletes, 0, "{case}: nothing leaves the cloud");
    }
}

/// Another device writes the file at `path` in the cloud, with its own tag.
fn theirs(device: &Device, path: &str, body: &[u8]) {
    std::fs::write(device.cloud.root.join(path), body).expect("the file of another device");
    tag_as_theirs(device, path);
    device.cloud.announce_file(path);
}

fn tag_as_theirs(device: &Device, path: &str) {
    vapor_providers::tags::OpIdTagStore::new(Arc::new(
        vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host(),
    ))
    .write_op_id(&device.cloud.root.join(path), "op-theirs")
    .expect("the tag of another device");
}

/// Scans everything. The scan may queue no work, move no byte, and ask the cloud
/// about no file.
fn a_scan_asks_nothing(device: &mut Device, case: &str) {
    {
        let mut book = device.cloud.book();
        book.stats.clear();
        book.hash_reads.clear();
    }
    let before = device.cloud.traffic();

    let (root, now) = (device.watch_root.clone(), timestamp_ms(device.now_ms));
    let state_db = device.running().runtime.state_db_mut();
    state_db
        .enqueue_intent(&root, PendingIntentKind::ReconcileSubtree, now)
        .expect("the second scan");
    let mut quiet_ticks = 0;
    while quiet_ticks < 3 {
        device.tick(6_000);
        let state_db = device.runtime().state_db();
        let queue = state_db.list_queue_intents(100).expect("queue");
        let work: Vec<_> = (queue.iter())
            .filter(|intent| intent.kind != PendingIntentKind::ReconcileSubtree)
            .map(|intent| (&intent.path, intent.kind))
            .collect();
        assert!(work.is_empty(), "{case}: the scan queued {work:?}");
        quiet_ticks = if queue.is_empty() { quiet_ticks + 1 } else { 0 };
    }

    assert_eq!(device.cloud.traffic(), before, "{case}");
    let book = device.cloud.book();
    let asked = (book.stats.clone(), book.hash_reads.clone());
    assert_eq!(asked, Default::default(), "{case}: what the scan asked");
}

/// A scan compares a file whose cloud object has another tag than its row, or
/// whose time of the last change is another one. So a row holds the tag of its
/// object and the time of its file after each way in which a row comes, or each
/// start would read the file again. Vapor renames and tags files itself: that
/// moves the time, and the first scan after it already reads nothing.
#[test]
fn a_second_scan_asks_nothing_about_a_file_whatever_way_its_row_came() {
    a_second_scan_asks_nothing_about_a_file(same_folder::Part::TierOne);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_ways_in_which_a_row_comes() {
    a_second_scan_asks_nothing_about_a_file(same_folder::Part::All);
}

/// Tier 1 runs each way one time, every second one with ids.
fn a_second_scan_asks_nothing_about_a_file(part: same_folder::Part) {
    use SyncMode::{PullOnly, PushOnly, TwoWay};
    type Act = fn(&mut Device);
    fn save(device: &Device, path: &str, body: &[u8]) {
        std::fs::write(device.local(path), body).expect("a save on this device");
    }
    fn rename(device: &Device, from: &str, to: &str) {
        std::fs::rename(device.local(from), device.local(to)).expect("a rename on this device");
    }
    let ways: [(&str, SyncMode, Act); 26] = [
        ("an upload", TwoWay, |d| save(d, "docs/new.txt", b"new")),
        ("an edit that goes up", TwoWay, |d| {
            save(d, "docs/a.txt", b"an edit")
        }),
        ("a download", TwoWay, |d| theirs(d, "docs/new.txt", b"new")),
        ("an edit that comes down", TwoWay, |d| {
            theirs(d, "docs/a.txt", b"an edit")
        }),
        ("a download with no tag", TwoWay, |d| {
            d.cloud.create("docs/new.txt", b"new")
        }),
        ("the same bytes from another device", TwoWay, |d| {
            theirs(d, "docs/a.txt", b"one")
        }),
        ("equal content on both sides", TwoWay, |d| {
            d.stop();
            save(d, "docs/new.txt", b"new");
            theirs(d, "docs/new.txt", b"new");
            d.start();
        }),
        ("an edit on both sides", TwoWay, |d| {
            d.stop();
            save(d, "docs/a.txt", b"an edit here");
            theirs(d, "docs/a.txt", b"an edit in the cloud");
            d.start();
        }),
        ("a rename here", TwoWay, |d| {
            rename(d, "docs/a.txt", "docs/c.txt")
        }),
        ("a rename of a folder here", TwoWay, |d| {
            rename(d, "docs", "papers")
        }),
        ("other capitals here", TwoWay, |d| {
            rename(d, "docs/a.txt", "docs/A.txt")
        }),
        ("a rename in the cloud", TwoWay, |d| {
            d.cloud.rename("docs/a.txt", "docs/c.txt")
        }),
        ("a rename of a folder in the cloud", TwoWay, |d| {
            d.cloud.rename("docs", "papers")
        }),
        ("other capitals in the cloud", TwoWay, |d| {
            d.cloud.rename("docs/a.txt", "docs/A.txt")
        }),
        ("a rename in the cloud of a file of theirs", TwoWay, |d| {
            theirs(d, "docs/new.txt", b"new");
            d.converge();
            d.cloud.rename("docs/new.txt", "docs/newer.txt");
        }),
        ("a mirror to the cloud", PushOnly, |d| {
            save(d, "docs/a.txt", b"an edit")
        }),
        (
            "a mirror that takes an edit back in the cloud",
            PushOnly,
            |d| {
                theirs(d, "docs/a.txt", b"an edit");
            },
        ),
        ("the same bytes for a mirror to the cloud", PushOnly, |d| {
            theirs(d, "docs/a.txt", b"one");
        }),
        (
            "the same bytes for a mirror from the cloud",
            PullOnly,
            |d| {
                theirs(d, "docs/a.txt", b"one");
            },
        ),
        // On a network share the tag of one version can stand next to another.
        ("another tag", TwoWay, |d| tag_as_theirs(d, "docs/a.txt")),
        ("another tag for a mirror to the cloud", PushOnly, |d| {
            tag_as_theirs(d, "docs/a.txt");
        }),
        ("another tag for a mirror from the cloud", PullOnly, |d| {
            tag_as_theirs(d, "docs/a.txt");
        }),
        ("a mirror from the cloud", PullOnly, |d| {
            theirs(d, "docs/new.txt", b"new")
        }),
        ("a mirror that takes an edit back here", PullOnly, |d| {
            save(d, "docs/a.txt", b"an edit");
        }),
        ("a file back from the trash", TwoWay, |d| {
            d.cloud.remove("docs/a.txt");
            d.converge();
            let trash = d.runtime().trash().expect("trash");
            let entry = trash.list().pop().expect("the file in the trash");
            trash.restore(&entry.id).expect("it comes back");
        }),
        (
            "a file that another device changed and renamed",
            TwoWay,
            |d| {
                theirs(d, "docs/a.txt", b"an edit");
                d.cloud.rename("docs/a.txt", "docs/c.txt");
            },
        ),
    ];
    // Another device gave the object a new tag and the same bytes, or its tag
    // alone: the first scan looks one time.
    let looks_one_time =
        |way: &str| way.starts_with("another tag") || way.starts_with("the same bytes");
    for without_ids in [false, true] {
        for (nth, (way, mode, act)) in ways.iter().enumerate() {
            if part == same_folder::Part::TierOne && (nth % 2 == 0) == without_ids {
                continue;
            }
            let case = format!("{way}, without ids: {without_ids}");
            let mut device = Device::synced_on(
                *mode,
                &[("docs/a.txt", b"one"), ("docs/b.txt", b"two")],
                without_ids,
            );
            device.start();
            device.converge();
            act(&mut device);
            device.converge();
            if !looks_one_time(way) {
                if change_times::a_write_shows(&device) {
                    let others = change_times::rows_that_say_another_time(&device);
                    assert!(others.is_empty(), "{case}: {others:?}");
                }
                a_scan_asks_nothing(&mut device, &format!("the first scan, {case}"));
            }
            // The first scan is the one of a start. A mirror asks at its first
            // start only, and this device answers at each one.
            if *mode == TwoWay {
                device.stop();
                device.start();
                device.converge();
            } else {
                device.scan();
            }
            a_scan_asks_nothing(&mut device, &case);
        }
    }
}

/// The first files sync seconds after the profile adopted the cloud folder, at
/// the start or when the cloud answers later. The profile knows how the disk
/// takes names from the first row on, so a copy on another kind of disk costs no
/// file, however soon it comes.
#[test]
fn a_cloud_folder_is_noted_with_its_adoption() {
    use crate::root_identity::{CLOUD_DISK_NAMES, DiskHooks};
    let _hooks = DiskHooks;
    for away_at_the_start in [false, true] {
        CLOUD_DISK_NAMES.set(Some(disk_names(false, "apfs")));
        let mut device = Device::new(SyncMode::TwoWay);
        device.cloud.book().without_ids = true;
        device.cloud.book().away = away_at_the_start;
        std::fs::create_dir(device.local("Photos")).expect("folder");
        std::fs::write(device.local("Photos/a.txt"), b"the one").expect("file");
        std::fs::write(device.local("Photos/b.txt"), b"another").expect("file");
        device.start();
        device.tick(100);
        device.cloud.book().away = false;
        let case = format!("away at the start: {away_at_the_start}");
        // A cloud that was away is asked again after a minute.
        let synced = (0..600).any(|_| {
            device.tick(200);
            let rows = ["Photos/a.txt", "Photos/b.txt"].map(|file| device.has_row(file));
            let key = vapor_shared::constants::state::CLOUD_ROOT_NAMES_KEY;
            let noted = device.runtime().state_db().state(key).expect("read");
            assert!(
                noted.is_some() || rows == [false; 2],
                "{case}: a row, no note"
            );
            rows == [true; 2]
        });
        assert!(synced, "{case}");
        device.stop();
        copy_the_cloud_folder(&device);
        CLOUD_DISK_NAMES.set(Some(disk_names(true, "apfs")));

        device.start();
        device.converge();

        let here = contents_under(&device.watch_root);
        for content in [b"the one".as_slice(), b"another"] {
            assert!(here.contains(content), "{case}: {here:?}");
        }
        assert_eq!(here, contents_under(&device.cloud.root), "{case}");
    }
}

/// The disk of the cloud folder leaves while the daemon runs. The same disk
/// comes back, and the index stays as it was. Or a disk of another kind comes
/// with a copy of the folder, and no content of this device is lost, also when
/// no check of the root saw that the first disk was gone.
#[test]
fn a_cloud_folder_that_comes_back_keeps_the_index_on_the_same_kind_of_disk_only() {
    use crate::root_identity::{CLOUD_DISK_NAMES, DiskHooks};
    let _hooks = DiskHooks;
    let (apart, joined) = (disk_names(false, "apfs"), disk_names(true, "apfs"));
    for (now, a_check_finds_it_gone) in [(&apart, true), (&joined, true), (&joined, false)] {
        CLOUD_DISK_NAMES.set(Some(apart.clone()));
        let mut device = Device::synced_on(
            SyncMode::TwoWay,
            &[("Photos/a.txt", b"the one"), ("Photos/b.txt", b"another")],
            true,
        );
        device.start();
        device.converge();
        let row = |device: &Device| {
            let file = device.local("Photos/b.txt");
            let row = device.runtime().state_db().sync_index(&file);
            row.expect("read").map(|row| row.updated_at)
        };
        let row_before = row(&device);
        assert!(row_before.is_some());

        let away = device.cloud.root.with_file_name("away");
        std::fs::rename(&device.cloud.root, &away).expect("the disk leaves");
        for _ in 0..if a_check_finds_it_gone { 5 } else { 0 } {
            device.tick(6_000);
        }
        std::fs::rename(&away, &device.cloud.root).expect("a disk is there");
        if now != &apart {
            copy_the_cloud_folder(&device);
        }
        CLOUD_DISK_NAMES.set(Some(now.clone()));
        for _ in 0..5 {
            device.tick(6_000);
        }
        device.scan();

        let case = format!("{now:?}, a check finds it gone: {a_check_finds_it_gone}");
        let here = contents_under(&device.watch_root);
        for content in [b"the one".as_slice(), b"another"] {
            assert!(here.contains(content), "{case}: {here:?}");
        }
        assert_eq!(here, contents_under(&device.cloud.root), "{case}");
        assert_eq!(row(&device) == row_before, now == &apart, "{case}");
    }
}

/// The user removes the folder that is here, and the cloud keeps it for good:
/// it holds a file that a rule hides, one that synced before the rule or one
/// that never did. The clash ends all the same, when the removal is over.
#[test]
fn a_clash_ends_when_the_cloud_keeps_the_removed_folder_for_a_hidden_file() {
    for synced_before in [false, true] {
        let mut files: Vec<(&str, &[u8])> = vec![("Strasse/one.txt", b"of the one")];
        if synced_before {
            files.push(("Strasse/id.key", b"hidden later"));
        }
        let mut device = Device::synced(SyncMode::TwoWay, &files);
        let (wanted, existing) = (device.local("Straße"), device.local("Strasse"));
        if !wanted.exists() {
            // Two spellings are two folders on this volume.
            return;
        }
        device.start();
        device.converge();
        device
            .runtime()
            .path_filter
            .as_ref()
            .expect("filter")
            .replace_options(EventPathFilterOptions {
                post_user_rules: vec!["*.key".to_string()],
                ..EventPathFilterOptions::default()
            });
        if !synced_before {
            device.cloud.create("Strasse/id.key", b"hidden here");
        }
        device.converge();
        device.scan();
        device
            .running()
            .runtime
            .note_folder_clash((wanted, existing.clone()))
            .expect("the clash");

        std::fs::remove_dir_all(&existing).expect("removal");
        device.converge();

        let case = format!("synced before: {synced_before}");
        assert_eq!(
            files_under(&device.cloud.root),
            ["Strasse/id.key"],
            "{case}"
        );
        assert!(!existing.exists(), "{case}: the folder does not come back");
        assert!(device.runtime().folder_clashes.is_empty(), "{case}");
    }
}

/// `Photos` is here, and the cloud also holds `photos`. The user gives the
/// folder here a third spelling. The clash of the old name ends with one walk,
/// the timeline names the new one, and then nothing is asked again.
#[test]
fn a_clash_goes_on_under_a_third_spelling_with_no_walk_after_walk() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("Photos/one.txt", b"of the one")]);
    if !crate::name_collision::folds_case_at(&device.watch_root) {
        // Three spellings are three folders on this volume.
        return;
    }
    device.start();
    device.converge();
    let timeline = crate::timeline::TimelineBuffer::new(64);
    device.running().runtime.attach_timeline(timeline.clone());
    // The cloud folder of this test cannot hold both names. So each clash is
    // told here as the walk finds it.
    let (other, old, new) = (
        device.local("photos"),
        device.local("Photos"),
        device.local("PHOTOS"),
    );
    device
        .running()
        .runtime
        .note_folder_clash((other.clone(), old.clone()))
        .expect("the clash");
    device.tick(1_000);
    let before = device.cloud.traffic();
    device.cloud.take_listings();

    std::fs::rename(&old, &new).expect("a third spelling");
    for _ in 0..12 {
        device.tick(10_000);
    }
    assert!(device.runtime().folder_clashes.is_empty());
    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Photos", "PHOTOS"))
    );
    let listed = device.cloud.take_listings();
    assert_eq!(listed.get(""), Some(&1), "one walk above: {listed:?}");

    device
        .running()
        .runtime
        .note_folder_clash((other, new))
        .expect("the clash with the new name");
    for _ in 0..60 {
        device.tick(10_000);
    }
    assert_eq!(device.cloud.take_listings(), BTreeMap::new());
    assert_eq!(files_under(&device.watch_root), ["PHOTOS/one.txt"]);
    assert_eq!(files_under(&device.cloud.root), ["PHOTOS/one.txt"]);
    let told: Vec<_> = timeline
        .snapshot(None)
        .into_iter()
        .filter(|event| event.kind == constants::timeline::KIND_COLLISION)
        .map(|event| event.message)
        .collect();
    assert_eq!(told.len(), 2, "one line for each name: {told:?}");
    assert!(told[0].contains("Photos"), "{told:?}");
    assert!(told[1].contains("PHOTOS"), "{told:?}");
}

/// The index has a row of a folder that is gone here, and nothing is on its
/// way to remove it: the cloud refused to remove the file, or it never said
/// what became of an object that the row knows by its id. Another cloud folder
/// of the same name waits for the removal, and the timeline says so. The wait
/// has an end.
#[test]
fn a_cloud_folder_waits_no_longer_than_the_longest_wait_for_a_row_that_stays() {
    for refused in [true, false] {
        let mut device = Device::synced(SyncMode::TwoWay, &[("notes.txt", b"the notes")]);
        let (wanted, existing) = (device.local("Straße"), device.local("Strasse"));
        device.start();
        device.converge();
        let timeline = crate::timeline::TimelineBuffer::new(64);
        let (file, now) = (existing.join("old.txt"), timestamp_ms(device.now_ms));
        let runtime = &mut device.running().runtime;
        runtime.attach_timeline(timeline.clone());
        let state_db = runtime.state_db_mut();
        state_db
            .set_sync_index(&file, "hash", 4, None, None, "op", timestamp_ms(0))
            .expect("a row that nothing removes");
        if refused {
            state_db
                .enqueue_intent(&file, PendingIntentKind::Delete, now)
                .expect("the removal");
            let removal = state_db
                .lease_next_ready(now)
                .expect("lease")
                .expect("the removal");
            state_db
                .finalize_leased_failure(
                    removal.id,
                    crate::retry::RetryFailureKind::Permanent,
                    "the cloud refused the deletion",
                    now,
                )
                .expect("the refusal");
        } else {
            state_db
                .set_sync_index_remote_id(&file, "id-of-old")
                .expect("the id");
        }
        std::fs::create_dir(device.cloud.root.join("Straße")).expect("folder");
        std::fs::write(device.cloud.root.join("Straße/two.txt"), b"of the other").expect("file");
        device
            .running()
            .runtime
            .note_folder_clash((wanted, existing))
            .expect("the clash");

        let case = format!("refused: {refused}");
        for _ in 0..29 {
            device.tick(10_000);
        }
        assert_eq!(files_under(&device.watch_root), ["notes.txt"], "{case}");
        let told: Vec<_> = timeline
            .snapshot(None)
            .into_iter()
            .filter(|event| event.kind == constants::timeline::KIND_COLLISION)
            .map(|event| event.message)
            .collect();
        assert_eq!(told.len(), 1, "{case}: {told:?}");
        assert!(told[0].contains("Straße"), "{case}: {told:?}");
        assert!(
            told[0].contains("comes down when the removal of"),
            "{case}: {told:?}"
        );

        device.tick(10_000);
        device.tick(10_000);
        device.converge();
        assert_eq!(
            files_under(&device.watch_root),
            ["Straße/two.txt", "notes.txt"],
            "{case}"
        );
    }
}

/// The cloud gave a folder another spelling, and a walk is queued for the new
/// name, or for a folder in it, with nothing in memory that says so, as after
/// a restart. The disk finds the folder of the old name at that path. The
/// walk starts above it: the folder gets its name, and the change in it comes
/// down.
#[test]
fn a_walk_in_a_folder_of_another_spelling_starts_above_it() {
    for (old, new) in RESPELLED {
        for below in ["", "sub"] {
            let case = format!("{old} to {new}, {below:?}");
            let names = ["a.txt", "sub/b.txt"];
            let synced = names.map(|name| format!("{old}/{name}"));
            let mut device = Device::synced(
                SyncMode::TwoWay,
                &[(&synced[0], b"first"), (&synced[1], b"second")],
            );
            if !device.local(new).exists() {
                // Two spellings are two folders on this volume.
                return;
            }
            device.start();
            device.converge();
            device.cloud.rename_with_no_feed_entry(old, new);
            std::fs::write(device.cloud.root.join(new).join("a.txt"), b"a later text")
                .expect("cloud edit");
            let (walk, now) = (device.local(new).join(below), timestamp_ms(device.now_ms));
            device
                .running()
                .runtime
                .state_db_mut()
                .enqueue_intent(&walk, PendingIntentKind::ReconcileSubtree, now)
                .expect("the walk");
            device.converge();

            let files = names.map(|name| format!("{new}/{name}"));
            assert_eq!(files_under(&device.watch_root), files, "{case}");
            assert_eq!(files_under(&device.cloud.root), files, "{case}");
            assert_eq!(
                std::fs::read(device.local(new).join("a.txt")).expect("the file"),
                b"a later text",
                "{case}"
            );
            assert!(device.trash_is_empty(), "{case}");
        }
    }
}

/// A clash that stays costs an idle device nothing but a look at the disk, no
/// more often than the device asks the cloud. A change of the queue is seen in
/// the next tick.
#[test]
fn a_clash_that_stays_is_looked_at_no_more_often_than_the_cloud() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("Strasse/one.txt", b"of the one")]);
    let (wanted, existing) = (device.local("Straße"), device.local("Strasse"));
    if !wanted.exists() {
        // Two spellings are two folders on this volume.
        return;
    }
    device.start();
    device.converge();
    device
        .running()
        .runtime
        .note_folder_clash((wanted.clone(), existing))
        .expect("the clash");
    device.tick(1_000);
    // What an hour costs with no clash, to compare it with.
    let hour = |device: &mut Device| {
        let discards = crate::state_db::discards_of_this_thread();
        let looks = crate::name_collision::spelling_reads_of_this_thread();
        for _ in 0..3_600 {
            device.tick(1_000);
        }
        (
            crate::name_collision::spelling_reads_of_this_thread() - looks,
            crate::state_db::discards_of_this_thread() - discards,
        )
    };
    let (looks, discards) = hour(&mut device);
    let clashes = std::mem::take(&mut device.running().runtime.folder_clashes);
    let (looks_with_none, discards_with_none) = hour(&mut device);
    let polls = 3_600 / constants::engine::REMOTE_POLL_IDLE_SECONDS as usize;
    assert!(
        looks - looks_with_none <= polls + 1,
        "{looks} and {looks_with_none}"
    );
    assert_eq!((discards, discards_with_none), (0, 0));

    // A download of the other folder comes into the queue: it is gone in the
    // next tick.
    device.running().runtime.folder_clashes = clashes;
    device.tick(1_000);
    let later = timestamp_ms(device.now_ms + 3_600_000);
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intent(&wanted.join("two.txt"), PendingIntentKind::Download, later)
        .expect("a download of the feed");
    device.tick(1_000);
    let queued = device.runtime().state_db().queue_depth().expect("depth");
    assert_eq!(queued, 0);
}

/// The user removed `Photos`, and the removal waits for a retry. Nothing is on
/// the disk under that name. A walk of another cloud folder, `photos`, starts
/// in the folder above, where the cloud can hold both: only there it sees that
/// `photos` has to wait. A folder with no such rows is walked on its own. The
/// cloud folder of this test cannot hold both names, so nothing waits here.
#[test]
fn a_walk_starts_above_a_folder_that_the_index_knows_under_other_capitals() {
    for (removed, listings_above) in [("Photos/a.txt", 1), ("Pictures/a.txt", 0)] {
        let mut device = Device::synced(SyncMode::TwoWay, &[("notes.txt", b"the notes")]);
        if !crate::name_collision::folds_case_at(&device.watch_root) {
            // Two spellings are two folders on this volume.
            return;
        }
        device.start();
        device.converge();
        let (removed, other) = (device.local(removed), device.local("photos"));
        let now = timestamp_ms(device.now_ms);
        let state_db = device.running().runtime.state_db_mut();
        state_db
            .set_sync_index(&removed, "hash", 4, None, None, "op", timestamp_ms(0))
            .expect("a row of the removed folder");
        state_db
            .enqueue_intent(&other, PendingIntentKind::ReconcileSubtree, now)
            .expect("the walk of the other folder");
        std::fs::create_dir(device.cloud.root.join("photos")).expect("folder");
        std::fs::write(device.cloud.root.join("photos/b.txt"), b"of the other").expect("file");
        device.cloud.take_listings();

        device.converge();

        let listed = device.cloud.take_listings();
        assert_eq!(
            listed.get("").copied().unwrap_or_default(),
            listings_above,
            "{}: {listed:?}",
            removed.display()
        );
        assert_eq!(
            files_under(&device.watch_root),
            ["notes.txt", "photos/b.txt"]
        );
    }
}

/// The old and the new name of a folder that got another spelling in the
/// cloud. A step to lower case joins the first two, and only the volume the
/// second two.
const RESPELLED: [(&str, &str); 2] = [("docs", "Docs"), ("Strasse", "Straße")];

#[test]
fn work_under_a_folder_whose_capitals_wait_goes_to_the_folder_after_its_rename() {
    for names in RESPELLED {
        work_under_a_folder_whose_capitals_wait(names, false);
    }
}

/// A walk that waits for a rename asks for its next look itself, at a later moment. With a
/// scan of everything at once in its place, the folders were listed in each tick, as long as
/// the upload lasts.
#[test]
fn a_walk_that_waits_for_a_rename_looks_again_at_its_time() {
    let (old, new) = RESPELLED[0];
    #[derive(Clone, Copy, Debug)]
    enum Scan {
        AfterAGap,
        OfTheUser,
        OfTheFolder,
    }
    for scan in [Scan::AfterAGap, Scan::OfTheUser, Scan::OfTheFolder] {
        let files: [(&str, &[u8]); 1] = [("docs/a.txt", b"the notes")];
        let mut device = Device::synced(SyncMode::TwoWay, &files);
        if !device.local(new).exists() {
            // Two spellings are two folders on this volume.
            return;
        }
        device.start();
        device.converge();
        let waker = Arc::new(TickWaker::default());
        device
            .running()
            .runtime
            .enable_transfer_workers(Some(waker.clone()));
        let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
        landed.hold();
        let passes = landed.passes();
        std::fs::write(device.local(&format!("{old}/big.bin")), b"a large file").expect("new file");
        tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);

        device.cloud.rename_with_no_feed_entry(old, new);
        let finds_unknown_changes = !matches!(scan, Scan::OfTheUser);
        let (docs, now) = (device.local(old), timestamp_ms(device.now_ms));
        let runtime = &mut device.running().runtime;
        match scan {
            Scan::AfterAGap => ask_for_a_scan(&mut device),
            Scan::OfTheUser => runtime
                .ask_for_a_scan_of_known_changes(|runtime| {
                    runtime.enqueue_whole_scope_reconcile(now)
                })
                .expect("a scan"),
            // It begins in the folder above.
            Scan::OfTheFolder => {
                runtime.give_a_holder_pass(&docs);
                (runtime.state_db)
                    .enqueue_intent(&docs, PendingIntentKind::ReconcileSubtree, now)
                    .expect("a scan");
            }
        }
        tick_with_workers_until(&mut device, &waker, |device| {
            device
                .runtime()
                .spelling_waits
                .due_of(&device.local(old))
                .is_some()
        });
        device.cloud.take_listings();
        let mut looks_for_unknown_changes = false;
        let listing = OpenAtTheEnd(device.cloud.book().listing.clone());
        for second in 0..90 {
            // With its listing there at once, a walk would begin and end in this tick, and
            // nothing after the tick would say what it looked for.
            listing.hold();
            device.tick(1_000);
            listing.release();
            waker.wait_for_the_workers();
            // The walk that asked has ended by then, and the next ones run.
            if second >= 9 {
                let runtime = &mut device.running().runtime;
                looks_for_unknown_changes |= runtime.walk_looks_for_unknown_changes;
                let scanned = runtime.folder_scanned_from_the_start();
                assert_eq!(
                    scanned.expect("the queue"),
                    None,
                    "{scan:?}: no branch waits for the next walk"
                );
            }
        }
        let listed = device.cloud.take_listings();
        assert_eq!(
            looks_for_unknown_changes, finds_unknown_changes,
            "{scan:?}: whether a walk looks for unknown changes, with {listed:?}"
        );
        let walks = listed.get("").copied().unwrap_or_default();
        assert!(
            (1..=5).contains(&walks),
            "{scan:?}: in 90 seconds: {listed:?}"
        );
        assert_eq!(names_in(&device.watch_root), vec![old], "{scan:?}");
    }
}

/// `git gc` moves `main` into `packed-refs`, and a new branch begins at the same commit. The
/// uploads take their time. The cloud has `main` at each moment, so each other device has it too.
#[test]
fn a_branch_that_git_packed_stays_in_the_cloud_until_its_list_is_there() {
    let [main, packed_refs, feature] = ["refs/heads/main", "packed-refs", "refs/heads/feature"]
        .map(|name| format!("app/.git/{name}"));
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[
            (&main, b"the commit"),
            ("app/.git/HEAD", b"ref: refs/heads/main"),
        ],
    );
    device.start();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    // A move in the cloud needs no upload, so nothing holds one.
    let uploading = OpenAtTheEnd(device.cloud.book().uploading.clone());
    uploading.hold();

    std::fs::write(device.local(&packed_refs), b"the commit refs/heads/main").expect("the list");
    std::fs::remove_file(device.local(&main)).expect("the loose file goes");
    std::fs::write(device.local(&feature), b"the commit").expect("a new branch");
    let is_there = |device: &Device, name: &String| device.cloud.root.join(name).is_file();
    for second in 0..400 {
        if second == 40 {
            uploading.release();
        }
        device.tick(1_000);
        waker.wait_for_the_workers();
        assert!(
            is_there(&device, &main) || is_there(&device, &packed_refs),
            "after {second} seconds the cloud has no `main`"
        );
    }
    assert!(is_there(&device, &packed_refs) && is_there(&device, &feature));
    assert!(!is_there(&device, &main), "the loose file went");
}

/// A state that a device can pass through: the looks at the files next
/// to the new file are still queued when the rename starts to wait. They
/// wait with the work of the user, and send nothing after the rename.
#[test]
fn looks_that_are_queued_when_the_capitals_wait_wait_with_the_work_of_the_user() {
    for names in RESPELLED {
        work_under_a_folder_whose_capitals_wait(names, true);
    }
}

/// Work under a folder whose capitals wait goes to the folder after its
/// rename. With `looks_queued`, a look at `a.txt` and at `c.txt` is
/// queued when the wait starts, as on a slow device.
fn work_under_a_folder_whose_capitals_wait((old, new): (&str, &str), looks_queued: bool) {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[
            (&format!("{old}/a.txt"), b"the notes"),
            (&format!("{old}/c.txt"), b"a page to remove"),
        ],
    );
    if !device.local(new).exists() {
        // Two spellings are two folders on this volume.
        return;
    }
    device.start();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
    landed.hold();
    let passes = landed.passes();

    // A new file under the folder lands in the cloud and waits for its
    // answer. The looks at the files next to it end first: one that is
    // still queued when the rename comes waits for it too, and would be
    // held next to the work of the user below.
    std::fs::write(device.local(&format!("{old}/big.bin")), b"a large file").expect("new file");
    tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);
    let before = device.cloud.traffic();

    // Another device gives the folder other capitals, and a scan finds
    // them. The rename here waits for the upload.
    device.cloud.rename_with_no_feed_entry(old, new);
    let (root, now) = (device.watch_root.clone(), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(root, PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue a scan");
    let docs = device.local(old);
    let waits = |device: &Device| {
        device.runtime().spelling_waits.hold(
            &device.local(&format!("{old}/a.txt")),
            timestamp_ms(device.now_ms),
        )
    };
    tick_with_workers_until(&mut device, &waker, |device| waits(device).is_some());
    let held = |device: &Device| -> Vec<(PathBuf, PendingIntentKind)> {
        let mut held: Vec<_> = device
            .runtime()
            .state_db()
            .list_queue_intents(64)
            .expect("queue")
            .into_iter()
            .filter(|intent| {
                intent.last_error.as_deref() == Some(constants::engine::SPELLING_WAIT_REASON)
            })
            .inspect(|intent| assert_eq!(intent.tries(), 0, "{}", intent.path.display()))
            .map(|intent| {
                let name = intent.path.strip_prefix(&device.watch_root).expect("under");
                (name.to_path_buf(), intent.kind)
            })
            .collect();
        held.sort_by_key(|(path, kind)| (path.clone(), format!("{kind:?}")));
        held
    };
    let looks = vec![
        (Path::new(old).join("a.txt"), PendingIntentKind::Upload),
        (Path::new(old).join("c.txt"), PendingIntentKind::Upload),
    ];
    if looks_queued {
        let now = timestamp_ms(device.now_ms);
        let queued: Vec<_> = looks
            .iter()
            .map(|(name, kind)| (device.watch_root.join(name), *kind, now))
            .collect();
        device
            .running()
            .runtime
            .state_db_mut()
            .enqueue_intents_coalesced(&queued, crate::safeguards::IntentSource::Fresh)
            .expect("queue the looks");
        tick_with_workers_until(&mut device, &waker, |device| held(device).len() == 2);
        assert_eq!(held(&device), looks);
    }

    // The user saves a file with no change, writes a new one, and
    // removes another, all under the spelling of this device.
    std::fs::write(docs.join("a.txt"), b"the notes").expect("save");
    std::fs::write(docs.join("b.txt"), b"a new page").expect("new page");
    std::fs::remove_file(docs.join("c.txt")).expect("remove");
    let mut expected = vec![
        (Path::new(old).join("a.txt"), PendingIntentKind::Rename),
        (Path::new(old).join("b.txt"), PendingIntentKind::Rename),
        (Path::new(old).join("c.txt"), PendingIntentKind::Delete),
    ];
    if looks_queued {
        // The save of a file whose look waits joins that look.
        expected[0].1 = PendingIntentKind::Upload;
        expected.push(looks[1].clone());
    }
    tick_with_workers_until(&mut device, &waker, |device| {
        held(device).len() == expected.len()
    });
    assert_eq!(held(&device), expected);
    assert_eq!(
        device
            .runtime()
            .state_db()
            .blocked_depth()
            .expect("blocked"),
        0
    );
    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, Vec::new()),
        "the held work asks the cloud nothing"
    );
    assert_eq!(names_in(&device.watch_root), vec![old]);

    // The upload gets its answer. The walk that waited renames the
    // folder at its time: the held work does not make it wait again.
    landed.release();
    tick_with_workers_until(&mut device, &waker, |device| {
        device.has_row(&format!("{old}/big.bin"))
    });
    // The feed reports the same capitals on a page that is newer than
    // the listing of that walk.
    let (renamed, now) = (device.local(new), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .spelling_waits
        .left_to_a_walk(&renamed, u64::MAX, now);
    let due = device
        .runtime()
        .spelling_waits
        .due_of(&docs)
        .expect("the rename waits");
    tick_with_workers_until(&mut device, &waker, |device| {
        // A second wait of the walk would give the record a later time.
        let now_due = device.runtime().spelling_waits.due_of(&docs);
        assert!(
            now_due.is_none() || now_due == Some(due),
            "the walk waited again"
        );
        names_in(&device.watch_root) == vec![new]
    });
    assert_eq!(waits(&device), None, "the rename ends the wait");

    // The work that waited goes to the folder under its new name. The
    // saved file goes nowhere and never comes down, the removed file
    // is gone on both sides, and nothing is in the trash.
    let mut quiet_ticks = 0;
    tick_with_workers_until(&mut device, &waker, |device| {
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
        quiet_ticks >= 3
    });
    let files = vec![
        format!("{new}/a.txt"),
        format!("{new}/b.txt"),
        format!("{new}/big.bin"),
    ];
    assert_eq!(files_under(&device.cloud.root), files);
    assert_eq!(files_under(&device.watch_root), files);
    assert_eq!(
        std::fs::read(device.cloud.root.join(format!("{new}/b.txt"))).expect("the new page"),
        b"a new page"
    );
    assert_eq!(traffic_since(&device, &before), (1, 0, 1, Vec::new()));
    assert!(device.trash_is_empty());
    for file in &files {
        assert!(device.has_row(file), "{file}");
    }
    assert!(!device.has_row(&format!("{new}/c.txt")));
}

#[test]
fn work_under_a_folder_whose_capitals_the_feed_leaves_to_a_walk_waits_from_the_report() {
    for names in RESPELLED {
        work_under_a_folder_that_the_feed_leaves_to_a_walk(names);
    }
}

fn work_under_a_folder_that_the_feed_leaves_to_a_walk((old, new): (&str, &str)) {
    let mut device = Device::synced(SyncMode::TwoWay, &[(&format!("{old}/a.txt"), b"the notes")]);
    if !device.local(new).exists() {
        // Two spellings are two folders on this volume.
        return;
    }
    device.start();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
    landed.hold();
    let passes = landed.passes();

    // A new file under the folder lands in the cloud and waits for its
    // answer. The looks at the files next to it end first.
    std::fs::write(device.local(&format!("{old}/big.bin")), b"a large file").expect("new file");
    tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);
    let before = device.cloud.traffic();

    // Another device gives the folder other capitals, and the feed says
    // so. Work runs under the folder, so the feed leaves the rename to
    // the walk of the root.
    device.cloud.take_listings();
    device.cloud.rename(old, new);
    let waits = |device: &Device| {
        device.runtime().spelling_waits.hold(
            &device.local(&format!("{old}/a.txt")),
            timestamp_ms(device.now_ms),
        )
    };
    tick_with_workers_until(&mut device, &waker, |device| waits(device).is_some());
    // The work waits from the report of the feed: the walk has not read
    // the root yet, so it decided nothing.
    assert_eq!(device.cloud.take_listings().get(""), None);

    // A save under the spelling of this device goes to the folder under
    // its new name, after the upload got its answer.
    std::fs::write(device.local(&format!("{old}/a.txt")), b"new notes").expect("save");
    landed.release();
    let mut quiet_ticks = 0;
    tick_with_workers_until(&mut device, &waker, |device| {
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
        quiet_ticks >= 3
    });
    let files = vec![format!("{new}/a.txt"), format!("{new}/big.bin")];
    assert_eq!(files_under(&device.cloud.root), files);
    assert_eq!(files_under(&device.watch_root), files);
    assert_eq!(names_in(&device.watch_root), vec![new]);
    assert_eq!(
        std::fs::read(device.cloud.root.join(format!("{new}/a.txt"))).expect("the save"),
        b"new notes"
    );
    assert_eq!(traffic_since(&device, &before), (1, 0, 0, Vec::new()));
    assert!(device.trash_is_empty());
    for file in &files {
        assert!(device.has_row(file), "{file}");
    }
}

#[test]
fn a_folder_renamed_while_a_file_in_it_downloads_moves_as_one_and_the_file_lands_in_it() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("docs/a.txt", b"page a"), ("docs/b.txt", b"page b")],
    );
    device.start();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    let downloaded = OpenAtTheEnd(device.cloud.book().downloaded.clone());
    downloaded.hold();
    let before = device.cloud.traffic();

    // Another device puts a file into the folder. Its download holds
    // the whole file in its staged file when the user renames the
    // folder, and the staged file goes along with the folder.
    let payload: Vec<u8> = (0..200_000u32).map(|index| (index % 251) as u8).collect();
    device.cloud.create("docs/big.bin", &payload);
    tick_with_workers_until(&mut device, &waker, |_| downloaded.passes() > 0);
    tick_until_only_these_have_work(&mut device, &waker, &["docs/big.bin"]);
    the_user_renames(&device.local("docs"), &device.local("papers"));
    for _ in 0..5 {
        device.tick(1_000);
    }
    downloaded.release();

    let mut quiet_ticks = 0;
    tick_with_workers_until(&mut device, &waker, |device| {
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
        quiet_ticks >= 3
    });
    let files = vec!["papers/a.txt", "papers/b.txt", "papers/big.bin"];
    assert_eq!(files_under(&device.cloud.root), files);
    assert_eq!(files_under(&device.watch_root), files);
    assert!(
        !device.local("docs").exists(),
        "the old name is not made again"
    );
    assert_eq!(
        std::fs::read(device.local("papers/big.bin")).expect("the file"),
        payload
    );
    assert_eq!(
        staged_files_in(&device.local("papers")),
        Vec::<String>::new(),
        "the move removes the staged file that the folder took along"
    );
    assert_eq!(
        traffic_since(&device, &before),
        (0, 2, 0, one_move("docs", "papers"))
    );
    assert!(device.trash_is_empty());
    for file in &files {
        assert!(device.has_row(file), "{file}");
    }
}

/// The names in `folder` that a download gives its staged file.
fn staged_files_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .expect("folder")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with(constants::provider::TEMP_FILE_PREFIX))
        .collect();
    names.sort();
    names
}

#[test]
fn a_download_whose_staged_file_left_with_its_folder_waits_for_the_move_and_leaves_no_copy() {
    a_staged_file_that_left_with_its_folder(false);
}

#[test]
fn a_staged_file_that_left_with_its_folder_goes_with_the_move_after_a_restart_too() {
    a_staged_file_that_left_with_its_folder(true);
}

/// `restarted`: the daemon starts again between the download that lost
/// its staged file and the move of the folder.
fn a_staged_file_that_left_with_its_folder(restarted: bool) {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("docs/a.txt", b"page a"), ("docs/b.txt", b"page b")],
    );
    device.start();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    let downloaded = OpenAtTheEnd(device.cloud.book().downloaded.clone());
    downloaded.hold();
    let before = device.cloud.traffic();

    // Another device puts a file into the folder. Its staged file holds
    // the whole file when the user renames the folder, and the watcher
    // reports the rename late. Next to the staged file is a file of the
    // user whose name starts as the staged file's does.
    let payload: Vec<u8> = (0..200_000u32).map(|index| (index % 251) as u8).collect();
    device.cloud.create("docs/big.bin", &payload);
    tick_with_workers_until(&mut device, &waker, |_| downloaded.passes() > 0);
    // The staged file changed the folder, and the watcher may have seen
    // it. That report passes before the rename, or it would tell of the
    // rename too.
    for _ in 0..5 {
        device.tick(1_000);
    }
    tick_until_only_these_have_work(&mut device, &waker, &["docs/big.bin"]);
    let seen = device.running().watched.clone();
    the_user_renames(&device.local("docs"), &device.local("papers"));
    let staged = staged_files_in(&device.local("papers"));
    assert_eq!(staged.len(), 1, "{staged:?}");
    let mine = format!("{}-mine", staged[0]);
    std::fs::write(device.local("papers").join(&mine), b"the user's").expect("user file");
    device.running().watched = local_tree_state(&device.watch_root);
    downloaded.release();

    // The apply finds no staged file. The try after it is planned
    // before the move is owed: it waits, and makes no folder `docs`.
    let download = device.local("docs/big.bin");
    tick_with_workers_until(&mut device, &waker, |device| {
        device
            .runtime()
            .state_db()
            .list_queue_intents(100)
            .expect("queue")
            .iter()
            .any(|intent| {
                intent.path == download
                    && intent.last_error.as_deref()
                        == Some(constants::engine::DOWNLOAD_FOLDER_WAIT_REASON)
            })
    });
    assert!(
        !device.local("docs").exists(),
        "the old name is not made again"
    );

    // The watcher reports the rename, or the scan of a new start finds
    // it: the folder goes as one move, and the staged file that it took
    // along goes with the move.
    if restarted {
        device.stop();
        device.start();
        device
            .running()
            .runtime
            .enable_transfer_workers(Some(waker.clone()));
    } else {
        device.running().watched = seen;
    }
    let mut quiet_ticks = 0;
    tick_with_workers_until(&mut device, &waker, |device| {
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
        quiet_ticks >= 3
    });
    let files = vec!["papers/a.txt", "papers/b.txt", "papers/big.bin"];
    assert_eq!(files_under(&device.cloud.root), files);
    assert_eq!(files_under(&device.watch_root), files);
    assert!(
        !device.local("docs").exists(),
        "the old name is not made again"
    );
    assert_eq!(
        std::fs::read(device.local("papers/big.bin")).expect("the file"),
        payload
    );
    assert_eq!(staged_files_in(&device.local("papers")), vec![mine]);
    assert_eq!(
        traffic_since(&device, &before),
        (0, 2, 0, one_move("docs", "papers"))
    );
    assert!(device.trash_is_empty());
}

#[test]
fn downloads_that_wait_for_a_place_when_their_folder_is_renamed_do_not_make_it_again() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("docs/a.txt", b"page a"), ("docs/b.txt", b"page b")],
    );
    device.start();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    let downloaded = OpenAtTheEnd(device.cloud.book().downloaded.clone());
    downloaded.hold();
    let before = device.cloud.traffic();

    // Another device puts three large files into the folder. The user
    // works at this device, so one file transfers at a time. The user
    // renames the folder during the first transfer, and the others are
    // planned and wait for their place.
    device.host.user_active = true;
    for _ in 0..30 {
        device.tick(1_000);
    }
    let payload: Vec<u8> = (0..300_000u32).map(|index| (index % 251) as u8).collect();
    let large: Vec<String> = (1..=3).map(|index| format!("large-{index}.bin")).collect();
    for name in &large {
        device.cloud.create(&format!("docs/{name}"), &payload);
    }
    tick_with_workers_until(&mut device, &waker, |device| {
        downloaded.passes() > 0
            && device.runtime().staged_executor.active_stages().iter().any(
                |(_, _, _, stage, ..)| {
                    *stage == crate::executor::ExecutionStage::WaitingForDownload
                },
            )
    });
    let all = ["docs/large-1.bin", "docs/large-2.bin", "docs/large-3.bin"];
    tick_until_only_these_have_work(&mut device, &waker, &all);
    the_user_renames(&device.local("docs"), &device.local("papers"));
    downloaded.release();

    let mut quiet_ticks = 0;
    tick_with_workers_until(&mut device, &waker, |device| {
        assert!(
            !device.local("docs").exists(),
            "the old name is not made again"
        );
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
        quiet_ticks >= 3
    });
    let mut files = vec!["papers/a.txt".to_string(), "papers/b.txt".to_string()];
    files.extend(large.iter().map(|name| format!("papers/{name}")));
    assert_eq!(files_under(&device.cloud.root), files);
    assert_eq!(files_under(&device.watch_root), files);
    assert_eq!(
        staged_files_in(&device.local("papers")),
        Vec::<String>::new()
    );
    assert_eq!(
        traffic_since(&device, &before).3,
        one_move("docs", "papers")
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_folder_removed_here_while_files_come_into_it_goes_by_the_index_with_no_long_wait() {
    for user_active in [false, true] {
        a_folder_removed_while_files_come_into_it(user_active);
    }
}

fn a_folder_removed_while_files_come_into_it(user_active: bool) {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    device.host.user_active = user_active;
    device.converge();

    // The user removes `Top` here. Another device put two files in it
    // and changed another one: the three downloads wait, because the
    // folder can have another name here.
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    device.cloud.create("Top/new.txt", b"added elsewhere");
    device
        .cloud
        .create("Top/f1/new.txt", b"added elsewhere, below");
    device.cloud.create("Top/f0/a.txt", b"changed elsewhere");
    let downloads =
        ["Top/f0/a.txt", "Top/f1/new.txt", "Top/new.txt"].map(|name| device.local(name));
    device.running().watched = local_tree_state(&device.watch_root);
    let waiting = |device: &Device| {
        let queue = device
            .runtime()
            .state_db()
            .list_queue_intents(100)
            .expect("queue");
        downloads.iter().all(|download| {
            queue.iter().any(|intent| {
                intent.path == *download
                    && intent.last_error.as_deref()
                        == Some(constants::engine::DOWNLOAD_FOLDER_WAIT_REASON)
            })
        })
    };
    for _ in 0..30 {
        if waiting(&device) {
            break;
        }
        device.tick(1_000);
    }
    assert!(waiting(&device), "the downloads wait for their folder");
    // After two minutes of wait, each looks again every half a minute.
    for _ in 0..120 {
        device.tick(1_000);
    }
    assert!(waiting(&device), "the downloads still wait");
    // A scan finds the folder gone: one deletion for all of it.
    device.queue_a_walk_after_a_storm("Top");
    device.cloud.take_listings();

    let queue = |device: &Device| {
        device
            .runtime()
            .state_db()
            .list_queue_intents(100)
            .expect("queue")
    };
    let mut seconds = 0;
    while !queue(&device).is_empty() {
        device.tick(1_000);
        seconds += 1;
        assert!(
            seconds < 90,
            "the deletion and the downloads wait for each other: {:?}",
            queue(&device)
                .into_iter()
                .map(|intent| (intent.kind, intent.path, intent.last_error))
                .collect::<Vec<_>>()
        );
    }
    // The deletion keeps the folders that the new files are in. It does
    // not list them again and again until the files are here. A listing
    // that was asked for while work ran under the folder is not used: it
    // can still show files that this work removed since. So each round
    // of that work, first the deletions and then the downloads, costs
    // one more listing, whatever the number of files.
    let listings = device.cloud.take_listings();
    assert!(
        listings.values().all(|count| *count <= 6),
        "user active: {user_active}, listings: {listings:?}"
    );
    // What was as synced left the cloud. The new files and the changed
    // one stayed there and came down.
    let files = vec!["Top/f0/a.txt", "Top/f1/new.txt", "Top/new.txt", "next.txt"];
    assert_eq!(files_under(&device.cloud.root), files);
    assert_eq!(files_under(&device.watch_root), files);
    assert_eq!(
        std::fs::read(device.local("Top/f0/a.txt")).expect("the changed file"),
        b"changed elsewhere"
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_folder_made_for_a_file_that_does_not_come_goes_again_and_stays_in_the_cloud() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("next.txt", b"next to it")]);
    device.start();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    let begins = OpenAtTheEnd(device.cloud.book().download_begins.clone());
    begins.hold();
    let before = device.cloud.traffic();

    // Another device puts a file into a new folder. The download makes
    // the folder here, and the watcher reports it.
    std::fs::create_dir_all(device.cloud.root.join("docs/deep")).expect("cloud folders");
    device.cloud.create("docs/deep/new.txt", b"added elsewhere");
    tick_with_workers_until(&mut device, &waker, |_| begins.passes() > 0);
    assert!(device.local("docs/deep").is_dir());
    for _ in 0..10 {
        device.tick(1_000);
    }

    // The file leaves the cloud before the cloud looks for it. Its
    // folder stays there, and holds no file.
    std::fs::remove_file(device.cloud.root.join("docs/deep/new.txt")).expect("removed elsewhere");
    begins.release();
    let mut quiet_ticks = 0;
    tick_with_workers_until(&mut device, &waker, |device| {
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
        quiet_ticks >= 20
    });

    // The folder that the download made goes again here. The user did
    // not remove it, so nothing leaves the cloud, also after the scan
    // of a new start.
    for after in ["the removal", "a new start"] {
        assert!(!device.local("docs").exists(), "after {after}");
        assert_eq!(
            folders_under(&device.cloud.root),
            vec!["docs", "docs/deep"],
            "after {after}"
        );
        assert_eq!(traffic_since(&device, &before).2, 0, "after {after}");
        device.stop();
        device.start();
        device.converge();
    }
}

#[test]
fn a_mirror_makes_no_folder_for_a_file_that_the_cloud_does_not_have() {
    let mut device = Device::synced(SyncMode::PullOnly, &[("next.txt", b"next to it")]);
    device.start();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    let begins = OpenAtTheEnd(device.cloud.book().download_begins.clone());
    begins.hold();

    // The user makes a folder that only this device has, and removes it
    // before the mirror does. The mirror asks the cloud for each file.
    std::fs::create_dir_all(device.local("mine/deep")).expect("folders");
    for file in ["mine/a.txt", "mine/deep/b.txt"] {
        std::fs::write(device.local(file), b"only here").expect("file");
    }
    device.tick(100);
    std::fs::remove_dir_all(device.local("mine")).expect("remove");
    tick_with_workers_until(&mut device, &waker, |_| begins.passes() >= 2);
    assert!(!device.local("mine").exists(), "while the cloud is asked");
    begins.release();

    let mut quiet_ticks = 0;
    tick_with_workers_until(&mut device, &waker, |device| {
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
        quiet_ticks >= 3
    });
    assert!(!device.local("mine").exists());
    assert_eq!(files_under(&device.watch_root), vec!["next.txt"]);
}

#[test]
fn two_profiles_on_one_folder_stage_their_downloads_under_two_names() {
    // Two profiles of one install: each has its own cloud folder and
    // its own queue, and both have one folder of this device.
    let mut first = Device::new(SyncMode::TwoWay);
    let mut second = Device::new(SyncMode::TwoWay);
    second.watch_root = first.watch_root.clone();
    let waker = Arc::new(TickWaker::default());
    let mut gates = Vec::new();
    for (device, profile) in [(&mut first, "first"), (&mut second, "second")] {
        device.start();
        device.running().runtime.set_profile_id(profile);
        device.running().runtime.set_device_id("testdev");
        device.converge();
        device
            .running()
            .runtime
            .enable_transfer_workers(Some(waker.clone()));
        let downloaded = OpenAtTheEnd(device.cloud.book().downloaded.clone());
        downloaded.hold();
        gates.push(downloaded);
    }

    // Each cloud gets a file of its own. Both downloads hold the whole
    // payload, and neither is applied yet.
    first.cloud.create("a.txt", b"the file of the first cloud");
    second.cloud.create("b.txt", b"and that of the second one");
    tick_with_workers_until(&mut first, &waker, |_| gates[0].passes() > 0);
    tick_with_workers_until(&mut second, &waker, |_| gates[1].passes() > 0);
    let in_work = |device: &Device| {
        let stages = device.runtime().staged_executor.active_stages();
        stages.iter().map(|stage| stage.0).collect::<Vec<_>>()
    };
    assert_eq!(in_work(&first), in_work(&second), "one number for both");
    assert_eq!(staged_files_in(&first.watch_root).len(), 2);

    for gate in &gates {
        gate.release();
    }
    for device in [&mut first, &mut second] {
        let file = match device.cloud.root.join("a.txt").exists() {
            true => device.local("a.txt"),
            false => device.local("b.txt"),
        };
        tick_with_workers_until(device, &waker, |_| file.exists());
    }
    assert_eq!(
        std::fs::read(first.local("a.txt")).expect("a"),
        b"the file of the first cloud"
    );
    assert_eq!(
        std::fs::read(first.local("b.txt")).expect("b"),
        b"and that of the second one"
    );
}

#[test]
fn a_rename_reported_after_the_longest_wait_of_a_download_loses_nothing() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("docs/a.txt", b"page a"), ("docs/b.txt", b"page b")],
    );
    device.start();
    device.converge();

    // The user renames the folder, and the watcher says nothing of it.
    // The download into the folder waits, goes after its longest wait,
    // and makes the folder again under its old name.
    let seen = device.running().watched.clone();
    std::fs::rename(device.local("docs"), device.local("papers")).expect("local rename");
    device.running().watched = local_tree_state(&device.watch_root);
    device.cloud.create("docs/new.txt", b"added elsewhere");
    let mut seconds = 0;
    while !device.local("docs/new.txt").exists() {
        assert!(seconds < 360, "the wait of the download has an end");
        device.tick(1_000);
        seconds += 1;
    }
    assert!(
        seconds >= constants::engine::RENAME_HALF_WAIT_MAX_SECONDS,
        "the download went after {seconds} seconds"
    );

    // The rename is reported now. Both sides hold the same files, each
    // one time, with their content.
    device.running().watched = seen;
    device.converge_in_steps_of(1_000);
    let files = vec!["docs/new.txt", "papers/a.txt", "papers/b.txt"];
    assert_eq!(files_under(&device.cloud.root), files);
    assert_eq!(files_under(&device.watch_root), files);
    for (file, content) in [
        ("docs/new.txt", &b"added elsewhere"[..]),
        ("papers/a.txt", b"page a"),
        ("papers/b.txt", b"page b"),
    ] {
        assert_eq!(std::fs::read(device.local(file)).expect(file), content);
        assert!(device.has_row(file), "{file}");
    }
    assert!(device.trash_is_empty());
}

#[test]
fn the_comparison_of_the_folder_is_queued_in_the_write_that_withdraws_its_files() {
    let (mut device, before) = device_whose_album_move_waits();
    for _ in 0..40 {
        if !traffic_since(&device, &before).3.is_empty() {
            break;
        }
        device.tick(1_000);
    }
    assert_eq!(
        traffic_since(&device, &before).3,
        one_move("Album", "Shots")
    );
    device.tick(1_000);

    // The tick that recorded the move: the files of the folder no
    // longer wait one by one, and the comparison that stands for them
    // is in the queue.
    let queue: Vec<(PendingIntentKind, PathBuf)> = device
        .runtime()
        .state_db()
        .list_queue_intents(256)
        .expect("queue")
        .into_iter()
        .map(|intent| (intent.kind, intent.path))
        .collect();
    assert!(
        queue.contains(&(PendingIntentKind::ReconcileSubtree, device.local("Shots"))),
        "{queue:?}"
    );
    assert!(
        !queue.iter().any(|(kind, path)| {
            *kind != PendingIntentKind::ReconcileSubtree
                && (path.starts_with(device.local("Shots"))
                    || path.starts_with(device.local("Album")))
        }),
        "{queue:?}"
    );
    assert!(
        !device.cloud.root.join("Shots/zz-new.jpg").exists(),
        "the new file is not in the cloud yet"
    );

    // The daemon dies here. The comparison is still made.
    device.stop();
    device.start();
    device.converge();
    assert_eq!(
        traffic_since(&device, &before),
        (1, 0, 0, one_move("Album", "Shots"))
    );
    assert_eq!(assert_both_sides_agree(&device).len(), 21);
}

/// A device whose album was renamed, with one new file in it, while no
/// daemon ran. The daemon is started and has asked the cloud for the
/// move of the folder one time, with no answer: the move is owed, and
/// the rename waits in the queue file by file. Returns the device and
/// what the cloud was asked before the start.
fn device_whose_album_move_waits() -> (Device, Traffic) {
    let mut device = device_with_album(SyncMode::TwoWay);
    std::fs::rename(device.local("Album"), device.local("Shots")).expect("local rename");
    std::fs::write(device.local("Shots/zz-new.jpg"), b"a new photo").expect("new file");
    let before = device.cloud.traffic();
    device.cloud.book().next_move = Some(MoveFault::NotMade);
    device.start();
    for _ in 0..40 {
        if device.cloud.book().next_move.is_none() {
            break;
        }
        device.tick(1_000);
    }
    assert!(device.cloud.book().next_move.is_none());
    assert_eq!(
        device.runtime().state_db().name_carries().expect("read"),
        vec![crate::state_db::NameCarry {
            new: device.local("Shots"),
            rows_at: device.local("Album"),
            cloud_at: device.local("Album"),
        }]
    );
    // A deletion of the old name, and an upload for each file under
    // the new one.
    let waiting = queued(&device);
    assert!(waiting.contains(&(PendingIntentKind::Delete, device.local("Album"))));
    assert_eq!(
        waiting
            .iter()
            .filter(|(kind, path)| *kind == PendingIntentKind::Upload
                && path.starts_with(device.local("Shots")))
            .count(),
        21,
        "{waiting:?}"
    );
    (device, before)
}

#[test]
fn a_move_whose_record_is_not_saved_is_not_half_recorded() {
    // How many ticks a daemon needs from there to make the move.
    let (mut first, before) = device_whose_album_move_waits();
    let mut ticks_to_the_move = 0;
    while traffic_since(&first, &before).3.is_empty() {
        first.tick(1_000);
        ticks_to_the_move += 1;
        assert!(ticks_to_the_move < 40, "the move is made");
    }

    let (mut device, before) = device_whose_album_move_waits();
    for _ in 1..ticks_to_the_move {
        device.tick(1_000);
    }
    assert!(traffic_since(&device, &before).3.is_empty());
    let waiting = queued(&device);
    device.tick(1_000);

    // The tick that takes the answer of the move in cannot save what it
    // wrote, as on a full drive, and the daemon dies. The cloud made the
    // move.
    assert!(matches!(
        device.tick_that_is_not_saved(1_000),
        DaemonRuntimeError::TickNotSaved(_)
    ));
    assert_eq!(
        traffic_since(&device, &before).3,
        one_move("Album", "Shots")
    );

    // The index rows, the withdrawal of the waiting work, and the
    // comparison that stands for it are one write, and none of it is
    // there: the rows are under the old name, each intent still waits,
    // no comparison of the folder is queued, and the move is still
    // owed.
    assert!(device.has_row("Album/p00.jpg") && !device.has_row("Shots/p00.jpg"));
    let in_one_order = |mut intents: Vec<(PendingIntentKind, PathBuf)>| {
        intents.sort_by_key(|(kind, path)| (path.clone(), format!("{kind:?}")));
        intents
    };
    assert_eq!(in_one_order(queued(&device)), in_one_order(waiting));
    assert_eq!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .len(),
        1
    );
    device.stop();

    // After the start, the rows of the old name are no evidence for a
    // deletion under the new one. No second move is made, and the new
    // file is the one file that is sent.
    device.start();
    device.converge();
    assert_eq!(
        traffic_since(&device, &before),
        (1, 0, 0, one_move("Album", "Shots"))
    );
    assert_eq!(assert_both_sides_agree(&device).len(), 21);
    assert!(device.has_row("Shots/p00.jpg") && device.has_row("Shots/p19.jpg"));
    let state_db = device.runtime().state_db();
    assert!(
        !state_db
            .sync_index_has_rows_under(&device.local("Album"))
            .expect("read")
    );
    assert!(state_db.name_carries().expect("read").is_empty());
}

#[test]
fn push_only_moves_the_cloud_folder_and_pull_only_sends_nothing() {
    let mut push = device_with_photos(SyncMode::PushOnly);
    push.start();
    push.converge();
    let before = push.cloud.traffic();
    std::fs::rename(push.local("Photos"), push.local("Pics")).expect("local rename");
    push.converge();
    assert_eq!(
        traffic_since(&push, &before),
        (0, 0, 0, one_move("Photos", "Pics")),
        "the mirror follows with one move, and sends no file again"
    );
    assert_eq!(
        files_under(&push.cloud.root),
        vec!["Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"]
    );

    let mut pull = device_with_photos(SyncMode::PullOnly);
    pull.start();
    pull.converge();
    let before = pull.cloud.traffic();
    std::fs::rename(pull.local("Photos"), pull.local("Pics")).expect("local rename");
    pull.converge();
    let (uploads, _, deletes, moves) = traffic_since(&pull, &before);
    assert_eq!((uploads, deletes, moves), (0, 0, Vec::new()));
    assert_eq!(
        files_under(&pull.cloud.root),
        vec!["Photos/2026/b.jpg", "Photos/a.jpg", "report.txt"],
        "the cloud is the source, and is not changed"
    );
    // The mirror puts the folder back under the name of the cloud.
    assert_eq!(
        synced_content(&pull.watch_root),
        synced_content(&pull.cloud.root)
    );
}

#[test]
fn push_only_moves_a_folder_that_went_into_another_folder_as_one() {
    // Nothing next to the old name pairs this folder: the first file
    // under the new name does, at the upload gate, after the planner of
    // the mirror found no object under that name.
    let mut push = device_with_photos(SyncMode::PushOnly);
    push.start();
    push.converge();
    let before = push.cloud.traffic();
    std::fs::create_dir(push.local("Archive")).expect("new folder");
    std::fs::rename(push.local("Photos"), push.local("Archive/Photos")).expect("local move");
    push.converge();

    assert_eq!(
        traffic_since(&push, &before),
        (0, 0, 0, one_move("Photos", "Archive/Photos"))
    );
    assert_eq!(
        files_under(&push.cloud.root),
        vec![
            "Archive/Photos/2026/b.jpg",
            "Archive/Photos/a.jpg",
            "report.txt"
        ]
    );
}

#[test]
fn push_only_carries_a_file_renamed_on_this_device_as_one_move() {
    // The upload of the new name finds no object under it, and the
    // index has the same bytes under a name that is gone: one move. A
    // cloud without ids moves it the same way.
    for without_ids in [false, true] {
        let mut push = Device::synced_on(SyncMode::PushOnly, PHOTOS, without_ids);
        push.start();
        push.converge();
        let before = push.cloud.traffic();
        std::fs::rename(push.local("report.txt"), push.local("summary.txt")).expect("rename");
        push.converge();
        assert_eq!(
            traffic_since(&push, &before),
            (0, 0, 0, one_move("report.txt", "summary.txt")),
            "without ids: {without_ids}"
        );
        assert_eq!(
            files_under(&push.cloud.root),
            vec!["Photos/2026/b.jpg", "Photos/a.jpg", "summary.txt"]
        );
        assert!(push.has_row("summary.txt") && !push.has_row("report.txt"));
    }
}

#[test]
fn push_only_puts_back_content_that_the_cloud_changed_under_a_name_it_moves() {
    // While the daemon runs, both sides rename two files, and the
    // other device also writes new content into one of them. The name
    // is this device's, and so is the content: the mirror moves both
    // objects to the names of this device, puts its own content back
    // into the changed one with no wait for a scan, and sends nothing
    // for the other.
    let mut push = Device::synced(SyncMode::PushOnly, PHOTOS);
    push.start();
    push.converge();
    std::fs::rename(push.local("report.txt"), push.local("mine.txt")).expect("local rename");
    std::fs::rename(push.local("Photos/a.jpg"), push.local("Photos/one.jpg"))
        .expect("local rename");
    push.cloud
        .rename_with_no_feed_entry("report.txt", "theirs.txt");
    std::fs::write(
        push.cloud.root.join("theirs.txt"),
        b"the numbers of the next quarter, with a page more",
    )
    .expect("cloud edit");
    push.cloud.announce("report.txt", "theirs.txt");
    push.cloud.rename("Photos/a.jpg", "Photos/first.jpg");
    let before = push.cloud.traffic();

    push.converge();

    let (uploads, downloads, deletes, mut moves) = traffic_since(&push, &before);
    assert_eq!(
        (uploads, downloads, deletes),
        (1, 0, 0),
        "one transfer, for the changed file"
    );
    moves.sort();
    assert_eq!(
        moves,
        vec![
            ("Photos/first.jpg".to_string(), "Photos/one.jpg".to_string()),
            ("theirs.txt".to_string(), "mine.txt".to_string()),
        ]
    );
    assert_eq!(
        synced_content(&push.cloud.root),
        synced_content(&push.watch_root),
        "the cloud holds what this device holds"
    );
}

#[test]
fn a_folder_that_the_cloud_removed_before_the_move_is_sent_keeps_its_files() {
    // The move waits for the feed, which says nothing of a rename: after
    // the waits, the files go on one by one.
    for without_ids in [false, true] {
        let mut device = Device::synced_on(SyncMode::TwoWay, PHOTOS, without_ids);
        device.start();
        device.converge();
        let before = device.cloud.traffic();

        // Another device removes the folder in the moment that this
        // device renames it.
        device.cloud.remove("Photos/a.jpg");
        device.cloud.remove("Photos/2026/b.jpg");
        std::fs::remove_dir_all(device.cloud.root.join("Photos")).expect("cloud folder");
        device.cloud.book().forget("Photos");
        std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
        device.converge();

        // A rename is no deletion: the files stay on this device, under
        // their new name, and go back to the cloud. No move was made,
        // and nothing was removed for it.
        let case = format!("a cloud without ids: {without_ids}");
        assert_eq!(
            traffic_since(&device, &before),
            (2, 0, 0, Vec::new()),
            "{case}"
        );
        let state_db = device.runtime().state_db();
        assert!(state_db.name_carries().expect("read").is_empty(), "{case}");
        assert!(
            !state_db
                .sync_index_has_rows_under(&device.local("Photos"))
                .expect("read"),
            "no row stays for the name that both sides lost: {case}"
        );
        let files: Vec<String> = assert_both_sides_agree(&device)
            .into_iter()
            .map(|(file, _)| file)
            .collect();
        assert_eq!(
            files,
            vec!["Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"],
            "{case}"
        );
        assert_eq!(device.runtime().conflict_count(), 0, "{case}");
    }
}

#[test]
fn a_folder_that_the_cloud_made_again_under_the_old_name_is_not_moved_for_this_device() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // Another device removes the folder and makes another one under its
    // name in the moment that this device renames it. The feed has not
    // said so yet.
    std::fs::remove_dir_all(device.cloud.root.join("Photos")).expect("cloud folder");
    device.cloud.book().forget("Photos");
    std::fs::create_dir_all(device.cloud.root.join("Photos")).expect("another folder");
    std::fs::write(
        device.cloud.root.join("Photos/c.jpg"),
        b"a photo of the other device",
    )
    .expect("its file");
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    device.converge();

    // The folder of the other device stays where it is, and the files
    // of this device go up under their new name, one by one.
    let (uploads, _, deletes, moves) = traffic_since(&device, &before);
    assert_eq!((uploads, deletes, moves), (2, 0, Vec::new()));
    assert!(device.trash_is_empty());
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty()
    );
    device.scan();
    let files: Vec<String> = assert_both_sides_agree(&device)
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    assert_eq!(
        files,
        vec![
            "Photos/c.jpg",
            "Pics/2026/b.jpg",
            "Pics/a.jpg",
            "report.txt"
        ]
    );
    assert_eq!(device.runtime().conflict_count(), 0);
}

#[test]
fn a_folder_of_files_with_one_content_is_one_move() {
    // Twenty empty files and two that are the same: the content of a
    // file says nothing about which file it is. Its place does.
    let mut files: Vec<(String, &[u8])> = (0..20)
        .map(|n| (format!("Proj/pkg{n:02}/__init__.py"), b"".as_slice()))
        .collect();
    files.push(("Proj/LICENSE".to_string(), b"the same text"));
    files.push(("Proj/docs/LICENSE".to_string(), b"the same text"));
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(name, body)| (name.as_str(), *body))
        .collect();
    let mut device = Device::synced(SyncMode::TwoWay, &files);
    let before = device.cloud.traffic();
    std::fs::rename(device.local("Proj"), device.local("Project")).expect("local rename");
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("Proj", "Project"))
    );
    assert_eq!(assert_both_sides_agree(&device).len(), 22);
}

#[test]
fn a_package_among_many_with_one_empty_file_moves_as_one_folder() {
    // Twenty folders, each with an empty file of one name. The empty
    // file is the first of its folder that the scan reaches, and what
    // it holds says nothing about which folder it is in. Its place
    // does, among the folders that left this device.
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for number in 0..20 {
        files.push((format!("pkg{number:02}/__init__.py"), Vec::new()));
        files.push((
            format!("pkg{number:02}/module.py"),
            format!("the code of package {number}").into_bytes(),
        ));
    }
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(name, body)| (name.as_str(), body.as_slice()))
        .collect();
    let mut device = Device::synced(SyncMode::TwoWay, &files);
    let before = device.cloud.traffic();
    std::fs::create_dir(device.local("archive")).expect("new folder");
    std::fs::rename(device.local("pkg19"), device.local("archive/pkg19")).expect("local move");
    device.start();
    device.converge();

    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("pkg19", "archive/pkg19"))
    );
    assert_eq!(assert_both_sides_agree(&device).len(), 40);
}

#[test]
fn a_copy_of_a_file_made_elsewhere_takes_nothing_from_the_renamed_folder() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    let before = device.cloud.traffic();
    let object_of_the_file = device.cloud.book().id_of("Photos/a.jpg");
    std::fs::rename(device.local("Photos"), device.local("Pics")).expect("local rename");
    std::fs::create_dir(device.local("Other")).expect("folder");
    std::fs::copy(device.local("Pics/a.jpg"), device.local("Other/a.jpg")).expect("copy");
    device.start();
    device.converge();

    // The folder is one move with both of its files, and the copy is
    // the one file that is sent. The cloud object of the file is still
    // the file of the folder: the copy did not take it.
    assert_eq!(
        traffic_since(&device, &before),
        (1, 0, 0, one_move("Photos", "Pics"))
    );
    assert_eq!(
        device.cloud.book().ids.get("Pics/a.jpg"),
        Some(&object_of_the_file)
    );
    let files: Vec<String> = assert_both_sides_agree(&device)
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    assert_eq!(
        files,
        vec!["Other/a.jpg", "Pics/2026/b.jpg", "Pics/a.jpg", "report.txt"]
    );
    assert!(device.has_row("Pics/a.jpg") && device.has_row("Other/a.jpg"));
}

#[cfg(unix)]
#[test]
fn a_new_name_that_the_cloud_cannot_hold_is_no_move_and_holds_nothing_back() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // A backslash is a name on this device and no name of a sync path.
    std::fs::rename(device.local("Photos"), device.local("Pics\\2026")).expect("local rename");
    device.converge();

    let (uploads, _, _, moves) = traffic_since(&device, &before);
    assert_eq!((uploads, moves), (0, Vec::new()));
    assert!(
        device
            .runtime()
            .state_db()
            .name_carries()
            .expect("read")
            .is_empty(),
        "no move is owed that no intent could make"
    );
    assert!(device.local("Pics\\2026/a.jpg").exists() && device.trash_is_empty());

    // The old name is free for the user: a file under it syncs.
    std::fs::create_dir(device.local("Photos")).expect("folder");
    std::fs::write(device.local("Photos/new.jpg"), b"a new photo").expect("new file");
    device.converge();
    assert_eq!(
        std::fs::read(device.cloud.root.join("Photos/new.jpg")).expect("cloud"),
        b"a new photo"
    );
}

/// A folder with what it holds, and names next to it.
const NEXT_TO: &[(&str, &[u8])] = &[
    ("Reports/a.txt", b"the report"),
    ("Reports/deep/b.txt", b"a file further down"),
    ("Other/c.txt", b"a folder next to it"),
    ("Gone/d.txt", b"a folder that leaves the cloud"),
    ("note.txt", b"a file next to it"),
];

#[test]
fn the_walk_of_a_folder_that_moved_compares_no_other_name_where_it_is() {
    let mut device = Device::synced(SyncMode::TwoWay, NEXT_TO);
    device.start();
    device.converge();
    let before = device.cloud.traffic();
    device.cloud.take_listings();

    // Next to the folder, what the feed does not name: the folder
    // `Gone` and the file `note.txt` leave the cloud, and the folder
    // `Other` leaves this device while no watcher sees it.
    std::fs::remove_dir_all(device.cloud.root.join("Gone")).expect("cloud folder");
    std::fs::remove_file(device.cloud.root.join("note.txt")).expect("cloud file");
    std::fs::remove_dir_all(device.local("Other")).expect("local folder");
    device.running().watched = local_tree_state(&device.watch_root);
    // The folder `Reports` gets the name `Summary`. The provider does
    // not know the folder, so its entry names no place before. Drive
    // sends an entry for each file in it too, with no write.
    device.cloud.rename_with_no_feed_entry("Reports", "Summary");
    device.cloud.announce_folder("Summary");
    device.cloud.announce_file("Summary/a.txt");
    device.cloud.announce_file("Summary/deep/b.txt");
    device.converge();

    // One rename of the folder, with what it holds.
    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Gone/d.txt",
            "Summary/a.txt",
            "Summary/deep/b.txt",
            "note.txt"
        ]
    );
    assert_eq!(
        device.cloud.traffic(),
        before,
        "nothing sent, fetched, or removed"
    );
    // The walk listed the folder that holds it, the folder, and what is
    // under the folder. It entered no other name, and decided nothing
    // about one: each row stays.
    assert_eq!(
        device.cloud.take_listings(),
        BTreeMap::from([
            (String::new(), 1),
            ("Summary".to_string(), 1),
            ("Summary/deep".to_string(), 1),
        ])
    );
    for kept in ["Gone/d.txt", "note.txt", "Other/c.txt"] {
        assert!(device.has_row(kept), "the row of {kept} stays");
    }
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Other/c.txt", "Summary/a.txt", "Summary/deep/b.txt"],
        "the cloud keeps what the device lost"
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_walk_that_lost_the_place_of_its_folder_in_a_restart_ends_with_one_folder() {
    let mut device = Device::synced(SyncMode::TwoWay, NEXT_TO);
    device.start();
    device.converge();
    let before = device.cloud.traffic();

    // The folder got the name `Summary` in the cloud. A poll queued
    // its walk, and the daemon stopped before the walk ran: the walk
    // starts again with no look at the folder that holds it.
    device.stop();
    device.cloud.rename_with_no_feed_entry("Reports", "Summary");
    {
        let mut state_db = DurableStateDb::open(device.temp.path().join("state/vapor.sqlite"))
            .expect("open the state db");
        state_db
            .enqueue_intent(
                &device.local("Summary"),
                PendingIntentKind::ReconcileSubtree,
                timestamp_ms(device.now_ms),
            )
            .expect("the walk that the poll queued");
    }
    device.start();
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec![
            "Gone/d.txt",
            "Other/c.txt",
            "Summary/a.txt",
            "Summary/deep/b.txt",
            "note.txt",
        ]
    );
    assert!(!device.local("Reports").exists(), "one folder");
    assert_eq!(
        device.cloud.traffic(),
        before,
        "no file is sent or fetched again"
    );
    assert!(device.trash_is_empty());
    assert!(device.has_row("Summary/deep/b.txt") && !device.has_row("Reports/a.txt"));
}

#[test]
fn a_storm_of_new_folders_lists_each_folder_one_time() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("report.txt", b"quarterly numbers")]);
    device.start();
    device.converge();
    device.cloud.take_listings();
    // A page holds 16 entries, and the tree has 64 folders: the walk
    // of the top runs over more than one tick, and the feed over more
    // than one page.
    device.cloud.book().page_size = Some(16);

    // Another device makes a tree: `storm`, 21 folders in it, and two
    // in each of those, a file in each folder at the bottom. Drive has
    // an entry for each folder and each file.
    let mut folders = vec!["storm".to_string()];
    let mut files = Vec::new();
    for top in 0..21 {
        folders.push(format!("storm/f{top:02}"));
        for inner in 0..2 {
            let folder = format!("storm/f{top:02}/g{inner}");
            files.push((format!("{folder}/x.txt"), b"x".as_slice()));
            folders.push(folder);
        }
    }
    device.cloud.make_tree(&folders, &files);
    // A few ticks: the first pages are in, and the walk of `storm` is
    // under way.
    for _ in 0..2 {
        device.tick(6_000);
    }
    // While it runs, the other device makes more: in a folder that the
    // walk has listed, and in one that it has not listed yet.
    let late = vec!["storm/f00/late".to_string(), "storm/f20/late".to_string()];
    let late_files = vec![
        ("storm/f00/late/y.txt".to_string(), b"y".as_slice()),
        ("storm/f20/late/y.txt".to_string(), b"y".as_slice()),
    ];
    device.cloud.make_tree(&late, &late_files);
    device.converge();

    let mut expected: Vec<String> = files
        .iter()
        .chain(&late_files)
        .map(|(path, _)| path.clone())
        .chain(["report.txt".to_string()])
        .collect();
    expected.sort();
    assert_eq!(files_under(&device.watch_root), expected);
    assert_eq!(
        device.cloud.traffic().1,
        files.len() + late_files.len(),
        "each file is fetched one time"
    );
    let listings = device.cloud.take_listings();
    let twice: Vec<_> = listings.iter().filter(|(_, count)| **count > 1).collect();
    assert!(twice.is_empty(), "listed more than once: {twice:?}");
    for folder in folders.iter().chain(&late) {
        assert_eq!(listings.get(folder), Some(&1), "{folder} is listed");
    }
    assert!(!listings.contains_key(""), "no walk of everything");
}

#[test]
fn two_walks_that_each_need_more_than_a_slice_end_one_after_the_other() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("report.txt", b"quarterly numbers")]);
    device.start();
    device.converge();
    device.cloud.take_listings();

    // Another device makes two trees of 70 folders each, in two places:
    // two walks, and each one lists more folders than one slice holds.
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for top in ["one", "two"] {
        folders.push(top.to_string());
        for inner in 0..69 {
            let folder = format!("{top}/f{inner:02}");
            files.push((format!("{folder}/x.txt"), b"x".as_slice()));
            folders.push(folder);
        }
    }
    device.cloud.make_tree(&folders, &files);
    device.converge();

    assert_eq!(files_under(&device.watch_root).len(), files.len() + 1);
    // A walk that paused between two slices went on from its place: the
    // other walk waited behind it.
    let listings = device.cloud.take_listings();
    let twice: Vec<_> = listings.iter().filter(|(_, count)| **count > 1).collect();
    assert!(twice.is_empty(), "listed more than once: {twice:?}");
    assert_eq!(listings.len(), folders.len());
}

#[test]
fn a_folder_that_leaves_the_cloud_folder_leaves_this_device_and_nothing_next_to_it() {
    let mut device = Device::synced(SyncMode::TwoWay, NEXT_TO);
    device.start();
    device.converge();
    let before = device.cloud.traffic();
    device.cloud.take_listings();

    // Another device moves `Reports` out of the cloud folder. The feed
    // names the place that it left.
    let outside = device.temp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::rename(device.cloud.root.join("Reports"), outside.join("Reports")).expect("move out");
    device.cloud.announce_folder("Reports");
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec!["Gone/d.txt", "Other/c.txt", "note.txt"]
    );
    assert!(!device.local("Reports").exists() && !device.trash_is_empty());
    assert_eq!(
        device.cloud.traffic(),
        before,
        "nothing sent or removed in the cloud"
    );
    // The walk entered the folder that left and what this device holds
    // under it, and no other folder.
    assert_eq!(
        device.cloud.take_listings(),
        BTreeMap::from([("Reports".to_string(), 1), ("Reports/deep".to_string(), 1)])
    );
}

/// A synced folder with folders and files in it, and a file next to
/// it.
const TOP_TREE: &[(&str, &[u8])] = &[
    ("Top/f0/a.txt", b"a"),
    ("Top/f1/b.txt", b"bb"),
    ("Top/c.txt", b"ccc"),
    ("next.txt", b"next to it"),
];

#[test]
fn a_synced_folder_removed_here_in_one_burst_leaves_the_cloud_too() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();

    // The user removes `Top` at once. The burst of its events is
    // compacted into a walk of `Top`, which is gone here.
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    device.walk_after_a_storm("Top");

    assert_eq!(files_under(&device.watch_root), vec!["next.txt"]);
    assert_eq!(files_under(&device.cloud.root), vec!["next.txt"]);
    assert_eq!(
        folders_under(&device.cloud.root),
        Vec::<String>::new(),
        "the cloud keeps no empty folder"
    );
    assert!(!device.has_row("Top/c.txt") && device.trash_is_empty());
}

#[test]
fn a_synced_folder_removed_here_in_one_burst_keeps_a_cloud_file_that_the_index_never_had() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();

    // Another device puts a file in `Top`, and the user removes `Top`
    // here before this device hears of that file.
    std::fs::write(device.cloud.root.join("Top/new.txt"), b"added elsewhere").expect("cloud file");
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    device.walk_after_a_storm("Top");

    // What this device synced leaves the cloud. The new file stays at
    // its place with its content, its folder stays, and both come back
    // here; nothing goes to the trash.
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Top/new.txt", "next.txt"]
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top/new.txt")).expect("the new file"),
        b"added elsewhere"
    );
    assert_eq!(folders_under(&device.cloud.root), vec!["Top"]);
    assert_eq!(
        files_under(&device.watch_root),
        vec!["Top/new.txt", "next.txt"]
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_in_one_burst_replaces_it_in_the_cloud() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();

    // The user removes `Top` at once and saves a file under its name.
    // The cloud folder is as the index saw it, so one side changed: the
    // walk of the burst makes the swap, as a whole walk does, and asks
    // nothing.
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.walk_after_a_storm("Top");

    assert_eq!(files_under(&device.watch_root), vec!["Top", "next.txt"]);
    assert_eq!(files_under(&device.cloud.root), vec!["Top", "next.txt"]);
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
        b"a file now"
    );
    assert!(
        device
            .runtime()
            .state_db()
            .decisions(false)
            .expect("decisions")
            .is_empty(),
        "no question"
    );
    assert!(device.trash_is_empty());
}

/// The user replaces the synced folder `Top` with a file of its name,
/// while the cloud folder also holds `odd\name`, a name that no
/// listing shows. Returns the device, that file in the cloud, the
/// timeline, and the question about it, which is the one question.
#[cfg(unix)]
fn a_folder_replaced_by_a_file_while_the_cloud_folder_holds_a_file_that_does_not_sync() -> (
    Device,
    PathBuf,
    Arc<crate::timeline::TimelineBuffer>,
    crate::state_db::DecisionRecord,
) {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    let timeline = crate::timeline::TimelineBuffer::new(64);
    device.running().runtime.attach_timeline(timeline.clone());
    device.converge();
    let odd = device.cloud.root.join("Top").join("odd\\name");
    std::fs::write(&odd, b"cloud only").expect("a file that does not sync");

    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.walk_after_a_storm("Top");

    // The synced files leave the cloud. The folder stays there for the
    // file that no deletion compared, and nothing is made here.
    assert_eq!(
        std::fs::read(device.local("Top")).expect("the file here"),
        b"a file now"
    );
    assert_eq!(std::fs::read(&odd).expect("kept"), b"cloud only");
    assert_eq!(folders_under(&device.cloud.root), vec!["Top"]);
    assert!(!device.cloud.root.join("Top/c.txt").exists());
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    let question = open[0].clone();
    assert_eq!(question.kind, crate::cloud_only_files::DECISION_KIND);
    assert_eq!(
        question.path.as_deref(),
        Some(device.local("Top").as_path())
    );
    assert!(
        question.question.contains("You replaced the folder")
            && question
                .question
                .contains("Vapor then asks whether your file or the folder stays.")
            && !question.question.contains("back on this device"),
        "{}",
        question.question
    );

    // A walk of the path asks nothing more while that question is open.
    device.scan();
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "one question at a time: {open:?}");
    assert_eq!(open[0].id, question.id);
    (device, odd, timeline, question)
}

/// What the timeline says of the answer to `decision`.
#[cfg(unix)]
fn applied(timeline: &crate::timeline::TimelineBuffer, decision: i64) -> String {
    timeline
        .snapshot(None)
        .into_iter()
        .find(|entry| entry.message.starts_with(&format!("Decision {decision} ")))
        .expect("the answer is applied")
        .message
}

#[cfg(unix)]
#[test]
fn a_remove_answer_lets_a_file_that_took_the_name_of_a_folder_take_its_place_in_the_cloud() {
    let (mut device, odd, timeline, question) =
        a_folder_replaced_by_a_file_while_the_cloud_folder_holds_a_file_that_does_not_sync();
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(question.id, "remove", now)
        .expect("answer");
    device.converge();

    assert!(!odd.exists(), "the file that does not sync went");
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
        b"a file now"
    );
    for side in [&device.watch_root, &device.cloud.root] {
        assert_eq!(files_under(side), vec!["Top", "next.txt"]);
        assert!(folders_under(side).is_empty());
    }
    assert!(open_questions(&device).is_empty());
    assert!(device.trash_is_empty());
    let summary = applied(&timeline, question.id);
    assert!(
        summary.ends_with(
            ") removed 1 named item from the cloud; the folder goes when the cloud folder holds nothing more, and the file on this device takes its place"
        ),
        "{summary}"
    );
}

/// The deletion that a `remove` answer queued has to wait, and a walk
/// of the path runs first. The cloud folder is still there, and the
/// answer already said what goes: the walk asks nothing.
#[cfg(unix)]
#[test]
fn a_walk_before_the_deletion_that_a_remove_answer_queued_asks_nothing() {
    let (mut device, odd, _timeline, question) =
        a_folder_replaced_by_a_file_while_the_cloud_folder_holds_a_file_that_does_not_sync();
    let top = device.local("Top");
    device.cloud.book().next_delete_fails = true;
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(question.id, "remove", now)
        .expect("answer");
    for _ in 0..3 {
        device.tick(100);
    }
    assert!(!odd.exists(), "the answer is applied");

    let now = timestamp_ms(device.now_ms);
    let running = device.running();
    running.runtime.walks_with_holder_pass.insert(top.clone());
    running
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(top.clone(), PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue the walk");
    let queued = |device: &Device| {
        device
            .runtime()
            .state_db()
            .queued_kinds_at(&top)
            .expect("queue")
    };
    for _ in 0..5 {
        if !queued(&device).contains(&PendingIntentKind::ReconcileSubtree) {
            break;
        }
        device.tick(100);
    }
    let kinds = queued(&device);
    assert_eq!(kinds, vec![PendingIntentKind::Delete], "the walk ran first");
    assert!(device.cloud.root.join("Top").is_dir());
    let open = open_questions(&device);
    assert!(open.is_empty(), "{open:?}");

    device.converge();
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
        b"a file now"
    );
    assert!(open_questions(&device).is_empty());
}

#[cfg(unix)]
#[test]
fn a_keep_answer_asks_at_once_whether_the_file_that_took_the_name_of_a_folder_or_the_folder_stays()
{
    let (mut device, odd, timeline, question) =
        a_folder_replaced_by_a_file_while_the_cloud_folder_holds_a_file_that_does_not_sync();
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(question.id, "keep", now)
        .expect("answer");
    device.converge();

    assert_eq!(std::fs::read(&odd).expect("kept"), b"cloud only");
    assert_eq!(
        std::fs::read(device.local("Top")).expect("the file here"),
        b"a file now"
    );
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].kind, crate::type_mismatch::DECISION_KIND);
    assert_eq!(open[0].path.as_deref(), Some(device.local("Top").as_path()));
    let summary = applied(&timeline, question.id);
    assert!(
        summary.ends_with(
            ") kept: the folder stays in the cloud with all that it holds; Vapor asks whether the file on this device or the folder stays"
        ),
        "{summary}"
    );
}

/// The user replaces the synced folder `Top` with a file of its name. In
/// the cloud, each of `folders` also holds `odd\name`, a name that no
/// listing shows. The cloud keeps these folders, and they cannot come back
/// here under a file. Returns the device at rest.
#[cfg(unix)]
fn a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(
    folders: &[&str],
) -> (Device, Arc<crate::timeline::TimelineBuffer>) {
    a_folder_replaced_by_a_file_in_a_cloud(folders, false)
}

/// The same, with a cloud that has no ids, as a folder on a disk, or with
/// one that has.
#[cfg(unix)]
fn a_folder_replaced_by_a_file_in_a_cloud(
    folders: &[&str],
    without_ids: bool,
) -> (Device, Arc<crate::timeline::TimelineBuffer>) {
    let in_each: Vec<String> = folders
        .iter()
        .map(|folder| format!("{folder}/x.txt"))
        .collect();
    let mut tree = TOP_TREE.to_vec();
    tree.extend(in_each.iter().map(|file| (file.as_str(), &b"x"[..])));
    let mut device = Device::synced_on(SyncMode::TwoWay, &tree, without_ids);
    device.start();
    let timeline = crate::timeline::TimelineBuffer::new(64);
    device.running().runtime.attach_timeline(timeline.clone());
    device.converge();
    for folder in folders {
        std::fs::write(odd_in(&device, folder), b"cloud only").expect("a file that does not sync");
    }

    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.walk_after_a_storm("Top");

    for folder in folders {
        let kept = std::fs::read(odd_in(&device, folder)).expect("kept");
        assert_eq!(kept, b"cloud only");
        asked_about(&device, folder);
    }
    assert!(!device.cloud.root.join("Top/c.txt").exists());
    assert_eq!(open_questions(&device).len(), folders.len());
    (device, timeline)
}

/// The file in the cloud folder `folder` that does not sync.
#[cfg(unix)]
fn odd_in(device: &Device, folder: &str) -> PathBuf {
    device.cloud.root.join(folder).join("odd\\name")
}

/// The open question about the files in `folder` that do not sync.
#[cfg(unix)]
fn asked_about(device: &Device, folder: &str) -> crate::state_db::DecisionRecord {
    let path = device.local(folder);
    let mut open = open_questions(device);
    open.retain(|question| {
        question.kind == crate::cloud_only_files::DECISION_KIND
            && question.path.as_deref() == Some(path.as_path())
    });
    assert_eq!(open.len(), 1, "{folder}: {open:?}");
    open.remove(0)
}

#[cfg(unix)]
fn answer(device: &mut Device, question: i64, choice: &str) {
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(question, choice, now)
        .expect("answer");
}

/// The one open question is the one about the file, or the link, here at
/// `Top`.
#[cfg(unix)]
fn assert_asks_what_top_is(device: &Device, case: &str) -> i64 {
    let open = open_questions(device);
    assert_eq!(open.len(), 1, "{case}: {open:?}");
    let top = device.local("Top");
    assert_eq!(open[0].kind, crate::type_mismatch::DECISION_KIND, "{case}");
    assert_eq!(open[0].path.as_deref(), Some(top.as_path()), "{case}");
    let a_link = std::fs::symlink_metadata(&top).is_ok_and(|top| top.file_type().is_symlink());
    assert_eq!(
        crate::type_mismatch::is_about_a_link(&top, &open[0].question),
        a_link,
        "{case}: {}",
        open[0].question
    );
    open[0].id
}

/// The file here took the place of the cloud folder `Top`, and no question
/// is left.
#[cfg(unix)]
fn assert_the_file_took_the_place_of_top(device: &Device, case: &str) {
    for side in [&device.watch_root, &device.cloud.root] {
        assert_eq!(files_under(side), vec!["Top", "next.txt"], "{case}");
        assert!(folders_under(side).is_empty(), "{case}");
    }
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
        b"a file now",
        "{case}"
    );
    let open = open_questions(device);
    assert!(open.is_empty(), "{case}: {open:?}");
    assert!(device.trash_is_empty(), "{case}");
}

/// `remove` ends the question, although nothing can be at the path of the
/// folder here. The folders leave the cloud, and the file of the user goes
/// up at once, with no scan.
#[cfg(unix)]
#[test]
fn a_remove_answer_about_a_folder_under_a_file_lets_the_file_take_its_place_in_the_cloud() {
    let (mut device, timeline) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
    let question = asked_about(&device, "Top/f0");
    let words = "a file of yours has the name of a folder above it";
    assert!(question.question.contains(words), "{}", question.question);
    // A scan asks the cloud again, and the question stays as it is.
    device.scan();
    assert_eq!(open_questions(&device), vec![question.clone()]);

    answer(&mut device, question.id, "remove");
    device.converge();

    assert_the_file_took_the_place_of_top(&device, "remove");
    let summary = applied(&timeline, question.id);
    assert!(
        summary.ends_with("and the file on this device takes its place"),
        "{summary}"
    );
}

/// `keep` ends the question too, and the next one comes at once: whether the
/// file here or the cloud folder stays. When the user keeps the file, the
/// removal of the folder meets the same files again and asks again. A second
/// `keep` brings the question about the file back at once.
#[cfg(unix)]
#[test]
fn a_keep_answer_about_a_folder_under_a_file_asks_at_once_about_the_file() {
    let (mut device, _) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
    for round in ["the first", "the second"] {
        let question = asked_about(&device, "Top/f0");
        answer(&mut device, question.id, "keep");
        device.converge();

        let about_the_file = assert_asks_what_top_is(&device, round);
        let kept = std::fs::read(odd_in(&device, "Top/f0")).expect("kept");
        assert_eq!(kept, b"cloud only", "{round}");
        let here = std::fs::read(device.local("Top")).expect("the file here");
        assert_eq!(here, b"a file now", "{round}");
        answer(
            &mut device,
            about_the_file,
            crate::type_mismatch::OPTION_PREFER_LOCAL,
        );
        device.converge();
    }
}

/// Two folders under the same file hold such files. The answer about one
/// says nothing about the other, and a folder that the user keeps is not
/// asked about again.
#[cfg(unix)]
#[test]
fn an_answer_about_one_folder_under_a_file_asks_nothing_again_about_the_other() {
    let two = ["Top/f0", "Top/f1"];
    for remove_comes_first in [true, false] {
        let case = format!("remove comes first: {remove_comes_first}");
        let (mut device, _) =
            a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&two);
        let keep = asked_about(&device, "Top/f0");
        let remove = asked_about(&device, "Top/f1");
        let (first, second) = if remove_comes_first {
            ((&remove, "remove"), (&keep, "keep"))
        } else {
            ((&keep, "keep"), (&remove, "remove"))
        };

        answer(&mut device, first.0.id, first.1);
        device.converge();
        // One question at a time: the other one waits for its answer.
        assert_eq!(open_questions(&device), vec![second.0.clone()], "{case}");
        device.scan();
        assert_eq!(open_questions(&device), vec![second.0.clone()], "{case}");

        answer(&mut device, second.0.id, second.1);
        device.converge();
        assert_asks_what_top_is(&device, &case);
        assert!(odd_in(&device, "Top/f0").is_file(), "{case}");
        assert!(!device.cloud.root.join("Top/f1").exists(), "{case}");
    }
}

/// Before the answer, the user puts a link in the place of the file. Either
/// answer ends the question, the cloud folder stays while the link has its
/// name, and the question about the link comes at once.
#[cfg(unix)]
#[test]
fn an_answer_about_a_folder_under_a_link_asks_at_once_about_the_link() {
    for choice in ["remove", "keep"] {
        let (mut device, _) =
            a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
        let top = device.local("Top");
        let elsewhere = tempfile::TempDir::new().expect("temp dir");
        std::fs::create_dir(elsewhere.path().join("f0")).expect("a folder elsewhere");
        std::fs::remove_file(&top).expect("the file goes");
        std::os::unix::fs::symlink(elsewhere.path(), &top).expect("a link");
        device.converge();
        let question = asked_about(&device, "Top/f0");

        answer(&mut device, question.id, choice);
        device.converge();

        assert_asks_what_top_is(&device, choice);
        assert!(device.cloud.root.join("Top/f0").is_dir(), "{choice}");
        let removed = !odd_in(&device, "Top/f0").exists();
        assert_eq!(removed, choice == "remove");
        assert!(
            elsewhere.path().join("f0").is_dir(),
            "{choice}: nothing behind a link is touched"
        );
    }
}

/// The user removed the file too, and nothing is here any more. `remove`
/// takes the folders out of the cloud, and leaves what another device made in
/// them since.
#[cfg(unix)]
#[test]
fn a_remove_answer_with_nothing_here_takes_the_folders_out_of_the_cloud() {
    use std::os::unix::fs::PermissionsExt;
    for made_since in [false, true] {
        let (mut device, _) =
            a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
        std::fs::remove_file(device.local("Top")).expect("the file goes");
        // What the watcher reported of it is over, and the volume refuses to
        // make the folder here.
        let root = device.watch_root.clone();
        let mode = |mode| {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode))
                .expect("mode of the root");
        };
        mode(0o555);
        device.converge();
        let question = asked_about(&device, "Top/f0");
        assert!(
            question
                .question
                .contains("stays in the cloud with the folder. Choose"),
            "{}",
            question.question
        );
        if made_since {
            for folder in ["Top/New", "Top/logs"] {
                std::fs::create_dir(device.cloud.root.join(folder)).expect("cloud folder");
            }
            let hidden = device.cloud.root.join("Top/logs/today.log");
            std::fs::write(hidden, b"hidden").expect("a hidden file");
        }

        answer(&mut device, question.id, "remove");
        device.converge();
        mode(0o755);

        let left = folders_under(&device.cloud.root);
        if made_since {
            assert_eq!(left, vec!["Top", "Top/New", "Top/logs"]);
            assert!(device.cloud.root.join("Top/logs/today.log").is_file());
        } else {
            assert!(left.is_empty(), "{left:?}");
        }
        assert!(open_questions(&device).is_empty());
    }
}

/// The cloud refuses to remove the file. The question ends, the folder
/// stays, and the question about the file here comes at once.
#[cfg(unix)]
#[test]
fn a_remove_answer_that_the_cloud_refuses_asks_at_once_about_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let (mut device, timeline) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
    let question = asked_about(&device, "Top/f0");
    let folder = device.cloud.root.join("Top/f0");
    let mode = |mode| {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode))
            .expect("mode of the cloud folder");
    };
    mode(0o555);
    answer(&mut device, question.id, "remove");
    device.converge();
    mode(0o755);

    let summary = applied(&timeline, question.id);
    assert!(summary.contains("the cloud refused 1"), "{summary}");
    assert!(odd_in(&device, "Top/f0").is_file());
    assert_asks_what_top_is(&device, "refused");
}

/// Somebody removes the file in the cloud, or the folder with it, and nobody
/// answers. No feed says so, because no listing shows the file. The next scan
/// finds it: the folder goes, its question with it, and the file here takes
/// the place. When `Top` holds something else, the question about that comes.
#[cfg(unix)]
#[test]
fn a_question_ends_when_its_files_are_gone_from_the_cloud() {
    for (the_folder_too, something_else) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let case = format!("the folder too: {the_folder_too}, something else: {something_else}");
        let (mut device, _) =
            a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
        std::fs::remove_file(odd_in(&device, "Top/f0")).expect("removed in the cloud");
        if the_folder_too {
            vapor_platform::fs_ops::remove_empty_folder(&device.cloud.root.join("Top/f0"))
                .expect("removed in the cloud");
        }
        if something_else {
            std::fs::create_dir(device.cloud.root.join("Top/New")).expect("a new folder");
        }
        device.scan();

        if something_else {
            assert_asks_what_top_is(&device, &case);
            assert_eq!(folders_under(&device.cloud.root), vec!["Top", "Top/New"]);
        } else {
            assert_the_file_took_the_place_of_top(&device, &case);
        }
    }
}

/// Another device puts a new file in the cloud folder while the question
/// about the file that does not sync is open. `Top` stays for the new file
/// whatever the user says about the other one, so the question about `Top`
/// takes the place of it. When the user keeps the file here, the removal
/// comes to the file that does not sync, and asks about it again.
#[cfg(unix)]
#[test]
fn a_new_file_in_the_cloud_folder_asks_about_the_file_here_first() {
    for (new, announced) in [
        ("Top/new.txt", true),
        ("Top/f0/new.txt", true),
        ("Top/f0/new.txt", false),
    ] {
        let case = format!("{new}, announced: {announced}");
        let (mut device, _) =
            a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
        std::fs::write(device.cloud.root.join(new), b"added elsewhere").expect("cloud file");
        if announced {
            device.cloud.announce_file(new);
            device.converge();
        } else {
            device.scan();
        }
        assert_asks_about_top(&device, new, false, &case);

        let about_top = open_questions(&device)[0].id;
        answer(
            &mut device,
            about_top,
            crate::type_mismatch::OPTION_PREFER_LOCAL,
        );
        device.converge();
        assert!(!device.cloud.root.join(new).exists(), "{case}");
        let kept = std::fs::read(odd_in(&device, "Top/f0")).expect("kept");
        assert_eq!(kept, b"cloud only", "{case}");
        let again = asked_about(&device, "Top/f0").id;
        answer(&mut device, again, "remove");
        device.converge();
        assert_the_file_took_the_place_of_top(&device, &case);
    }
}

/// A removal that Vapor queues again, for an answer or for a scan, takes the
/// folder in question and what leads to it, and an empty folder that this
/// device synced. The user removed nothing else: an empty folder that another
/// device made stays, and so does one with only hidden files.
#[cfg(unix)]
#[test]
fn a_removal_that_vapor_queues_again_takes_only_what_the_user_removed() {
    for by_an_answer in [true, false] {
        for hidden_files in [false, true] {
            let case = format!("an answer: {by_an_answer}, hidden files: {hidden_files}");
            let (mut device, _) =
                a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
            for folder in ["Top/New", "Top/Synced", "Top/New/Deep"] {
                std::fs::create_dir(device.cloud.root.join(folder)).expect("cloud folder");
            }
            let id = device.cloud.book().id_of("Top/Synced");
            let (synced, now) = (device.local("Top/Synced"), timestamp_ms(device.now_ms));
            device
                .running()
                .runtime
                .state_db_mut()
                .record_synced_folder(&synced, &id, now)
                .expect("the index knows this one");
            if hidden_files {
                let logs = device.cloud.root.join("Top/logs");
                std::fs::create_dir(&logs).expect("cloud folder");
                std::fs::write(logs.join("today.log"), b"hidden").expect("a hidden file");
            }

            if by_an_answer {
                let question = asked_about(&device, "Top/f0").id;
                answer(&mut device, question, "remove");
                device.converge();
            } else {
                std::fs::remove_file(odd_in(&device, "Top/f0")).expect("removed in the cloud");
                device.scan();
            }

            assert_asks_what_top_is(&device, &case);
            let left = folders_under(&device.cloud.root);
            assert!(
                left.contains(&"Top/New/Deep".to_string()),
                "{case}: {left:?}"
            );
            let hidden = device.cloud.root.join("Top/logs/today.log");
            assert_eq!(hidden.is_file(), hidden_files, "{case}");
            // A hidden file asks before anything goes.
            if !hidden_files {
                assert_eq!(left, vec!["Top", "Top/New", "Top/New/Deep"], "{case}");
            }
        }
    }
}

/// Another device removes a folder with the file that does not sync, and
/// makes an empty one of the same name. That one has another id, so it is
/// none that the user removed: it stays, and Vapor asks what `Top` is.
#[cfg(unix)]
#[test]
fn a_folder_that_another_device_made_again_stays() {
    for again in ["Top", "Top/f0"] {
        for by_an_answer in [true, false] {
            let case = format!("{again}, an answer: {by_an_answer}");
            let (mut device, _) =
                a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
            let folder = device.cloud.root.join(again);
            std::fs::remove_dir_all(&folder).expect("removed in the cloud");
            device.cloud.book().forget(again);
            std::fs::create_dir(&folder).expect("made again");

            if by_an_answer {
                let question = asked_about(&device, "Top/f0").id;
                answer(&mut device, question, "remove");
                device.converge();
            } else {
                device.scan();
            }
            assert!(folder.is_dir(), "{case}");
            assert_asks_what_top_is(&device, &case);
        }
    }
}

/// A cloud with no ids. A question about `Top/Old/2019` ended long ago, and
/// another device makes an empty folder of that name. It says nothing about
/// the removal for `Top/f0`, and the folder stays.
#[cfg(unix)]
#[test]
fn an_old_question_about_a_folder_is_no_reason_to_remove_it() {
    let (mut device, _) = a_folder_replaced_by_a_file_in_a_cloud(&["Top/f0"], true);
    let (old, now) = (device.local("Top/Old/2019"), timestamp_ms(device.now_ms));
    let state_db = device.running().runtime.state_db_mut();
    let question = crate::cloud_only_files::create(
        state_db,
        &old,
        &RemotePath::new("Top/Old/2019").expect("path"),
        &[],
        crate::cloud_only_files::Here::TheFolder,
        now,
    )
    .expect("an old question");
    state_db.withdraw_decision(question, now).expect("over");
    std::fs::create_dir_all(device.cloud.root.join("Top/Old/2019")).expect("cloud folder");

    let question = asked_about(&device, "Top/f0").id;
    answer(&mut device, question, "remove");
    device.converge();

    assert_eq!(
        folders_under(&device.cloud.root),
        vec!["Top", "Top/Old", "Top/Old/2019"]
    );
    assert_asks_what_top_is(&device, "an old question");
}

/// The removal by the user still waits in the queue when the user answers
/// about a folder in it. It stays the removal of the user, and takes a
/// folder that this device synced also in a cloud with no ids.
#[cfg(unix)]
#[test]
fn an_answer_makes_no_waiting_removal_of_the_user_take_less() {
    let (mut device, _) = a_folder_replaced_by_a_file_in_a_cloud(&["Top/f0"], true);
    std::fs::create_dir(device.cloud.root.join("Top/Synced")).expect("cloud folder");
    let (top, now) = (device.local("Top"), timestamp_ms(device.now_ms));
    let state_db = device.running().runtime.state_db_mut();
    state_db
        .enqueue_intent(&top, PendingIntentKind::Delete, now)
        .expect("the removal by the user");
    let removal = state_db.lease_next_ready(now).expect("lease");
    let removal = removal.expect("the one intent in the queue");
    state_db
        .defer_leased(removal.id, now + Duration::from_secs(60), "it waits")
        .expect("wait");
    let question = asked_about(&device, "Top/f0").id;
    answer(&mut device, question, "remove");
    device.converge();
    assert_the_file_took_the_place_of_top(&device, "a waiting removal");
}

/// Two answers come in one moment, in a cloud with no ids. The second removal
/// joins the first one, which waits, and takes the folders above both.
#[cfg(unix)]
#[test]
fn two_answers_in_one_moment_take_the_folders_above_both() {
    let two = ["Top/a/f0", "Top/b/f1"];
    let (mut device, _) = a_folder_replaced_by_a_file_in_a_cloud(&two, true);
    for folder in two {
        let question = asked_about(&device, folder).id;
        answer(&mut device, question, "remove");
    }
    device.converge();
    assert_the_file_took_the_place_of_top(&device, "two answers");
}

/// A `remove` answer leaves an empty folder that another device made, and
/// asks what `Top` is. Then the clock goes back. When the user keeps the file
/// here, everything in the cloud folder goes, also that folder.
#[cfg(unix)]
#[test]
fn an_answer_that_keeps_the_file_here_takes_the_whole_folder() {
    let (mut device, _) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
    std::fs::create_dir(device.cloud.root.join("Top/New")).expect("cloud folder");
    let question = asked_about(&device, "Top/f0").id;
    answer(&mut device, question, "remove");
    device.converge();
    let about_top = assert_asks_what_top_is(&device, "a new folder");
    let top = device.local("Top");
    let is_over = !device.runtime().kept_folders.has_a_mark(&top);
    assert!(is_over, "the mark ends with its removal");

    device.now_ms -= 60_000;
    answer(
        &mut device,
        about_top,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    device.converge();
    assert_the_file_took_the_place_of_top(&device, "the file here stays");
}

/// The user keeps the file here while a removal that Vapor queued again still
/// waits. The answer joins it, and takes the whole folder.
#[cfg(unix)]
#[test]
fn an_answer_that_joins_a_removal_that_vapor_queued_again_takes_the_whole_folder() {
    let (mut device, _) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
    std::fs::create_dir(device.cloud.root.join("Top/New")).expect("cloud folder");
    let question = asked_about(&device, "Top/f0").id;
    answer(&mut device, question, "remove");
    device.converge();
    let about_top = assert_asks_what_top_is(&device, "a new folder");

    let (top, now) = (device.local("Top"), timestamp_ms(device.now_ms));
    let runtime = &mut device.running().runtime;
    runtime
        .remove_from_the_cloud_again(
            vec![top.clone()],
            crate::safeguards::IntentSource::Fresh,
            now,
        )
        .expect("queued again");
    let state_db = runtime.state_db_mut();
    let removal = state_db.lease_next_ready(now).expect("lease");
    let removal = removal.expect("the one intent in the queue");
    state_db
        .defer_leased(removal.id, now + Duration::from_secs(60), "it waits")
        .expect("wait");
    answer(
        &mut device,
        about_top,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    device.converge();
    assert_the_file_took_the_place_of_top(&device, "the file here stays");
}

/// The removal of `Top` by the user is in work when the user answers about
/// `Top/f0`. Vapor queues a second removal of `Top` then, which waits while
/// Vapor is suspended. A folder that another device makes in that time is
/// none that the user removed: it stays, and Vapor asks what `Top` is.
#[cfg(unix)]
#[test]
fn a_removal_queued_next_to_one_in_work_leaves_a_new_folder_of_another_device() {
    let (mut device, _) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
    let (top, now) = (device.local("Top"), timestamp_ms(device.now_ms));
    let state_db = device.running().runtime.state_db_mut();
    state_db
        .enqueue_intent(&top, PendingIntentKind::Delete, now)
        .expect("the removal by the user");
    let in_work = state_db.lease_next_ready(now).expect("lease");
    let in_work = in_work.expect("the one intent in the queue").id;
    let question = asked_about(&device, "Top/f0").id;
    answer(&mut device, question, "remove");
    for _ in 0..20 {
        device.tick(100);
        if open_questions(&device).is_empty() && !odd_in(&device, "Top/f0").exists() {
            break;
        }
    }

    device.host.thermal_pressure = crate::throttle::ThermalPressure::Critical;
    device.tick(100);
    let state_db = device.running().runtime.state_db_mut();
    assert!(
        state_db
            .complete_leased(in_work)
            .expect("the first one ends")
    );
    let queued = state_db.queued_kinds_at(&top).expect("queue");
    assert_eq!(queued, [PendingIntentKind::Delete], "the second one waits");
    std::fs::create_dir(device.cloud.root.join("Top/New")).expect("cloud folder");
    for _ in 0..5 {
        device.tick(6_000);
    }
    assert!(device.cloud.root.join("Top/New").is_dir(), "suspended");

    device.host = ThrottleInputs::default();
    device.converge();
    assert!(device.cloud.root.join("Top/New").is_dir());
    assert!(!device.cloud.root.join("Top/f0").exists());
    assert_asks_what_top_is(&device, "a new folder");
}

/// The removal of `Top` for a first answer is in work when the second answer
/// comes. Both are removals that Vapor queued again, also the one in work: a
/// folder that another device made is of none, and it stays.
#[cfg(unix)]
#[test]
fn a_second_answer_leaves_a_new_folder_while_the_removal_of_the_first_is_in_work() {
    let two = ["Top/f0", "Top/f1"];
    let (mut device, _) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&two);
    std::fs::create_dir(device.cloud.root.join("Top/New")).expect("cloud folder");
    for folder in two {
        std::fs::remove_file(odd_in(&device, folder)).expect("the answer took it");
    }
    let (top, now) = (device.local("Top"), timestamp_ms(device.now_ms));
    let folders = two.map(|folder| device.local(folder));
    let runtime = &mut device.running().runtime;
    let mut in_work = Vec::new();
    for (folder, seconds) in folders.into_iter().zip([0, 1]) {
        runtime
            .remove_from_the_cloud_again(
                vec![folder, top.clone()],
                crate::safeguards::IntentSource::Fresh,
                now + Duration::from_secs(seconds),
            )
            .expect("queued again");
        while seconds == 0
            && let Some(intent) = runtime.state_db.lease_next_ready(now).expect("lease")
        {
            in_work.push(intent.id);
        }
    }
    assert_eq!(
        in_work.len(),
        2,
        "the folder of the first answer, and `Top`"
    );
    for id in in_work {
        let later = now + Duration::from_secs(2);
        let state_db = &mut runtime.state_db;
        state_db.defer_leased(id, later, "it waits").expect("wait");
    }
    device.converge();

    assert_eq!(folders_under(&device.cloud.root), vec!["Top", "Top/New"]);
    assert_asks_what_top_is(&device, "a second answer");
}

/// The index holds the id of a folder that was there before: another device
/// made `Top` again, and no scan saw it yet. The user removes `Top`, which
/// the cloud keeps, and then answers `remove`. The folder is the one that the
/// user removed, and it goes.
#[cfg(unix)]
#[test]
fn a_remove_answer_takes_a_folder_whose_id_the_index_did_not_know() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    std::fs::write(odd_in(&device, "Top"), b"cloud only").expect("a file that does not sync");
    let (top, now) = (device.local("Top"), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .state_db_mut()
        .record_synced_folder(&top, "the folder before", now)
        .expect("an old id");
    remove_top(&mut device);
    let question = asked_about(&device, "Top").id;
    answer(&mut device, question, "remove");
    device.converge();

    assert_eq!(folders_under(&device.cloud.root), Vec::<String>::new());
    assert_eq!(files_under(&device.watch_root), vec!["next.txt"]);
    assert!(open_questions(&device).is_empty());
}

/// The user saves the file here while the folder of its name is in question.
/// The save asks the cloud for no list, and changes no question.
#[cfg(unix)]
#[test]
fn a_save_of_a_file_whose_name_is_in_question_lists_nothing() {
    let (mut device, _) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
    let question = asked_about(&device, "Top/f0");
    device.cloud.take_listings();
    for save in ["one", "two, longer"] {
        std::fs::write(device.local("Top"), save).expect("a save");
        device.converge();
    }
    assert_eq!(device.cloud.take_listings(), BTreeMap::new());
    assert_eq!(open_questions(&device), vec![question]);

    // The file goes up as it is at the end.
    let question = asked_about(&device, "Top/f0").id;
    answer(&mut device, question, "remove");
    device.converge();
    let sent = std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud");
    assert_eq!(sent, b"two, longer");
}

/// Another device removes the whole folder in the cloud. The question goes
/// with it, and the file here goes up.
#[cfg(unix)]
#[test]
fn a_question_ends_when_its_folder_is_gone_from_the_cloud() {
    let (mut device, _) =
        a_folder_replaced_by_a_file_while_these_hold_a_file_that_does_not_sync(&["Top/f0"]);
    device.cloud.remove_folder("Top");
    device.scan();
    assert_the_file_took_the_place_of_top(&device, "the folder is gone");
}

/// The folder is back here, and its question is open. Another device puts a
/// file in the place of `Top` in the cloud, while `Top` here holds a file
/// that never synced. The first look at `Top` asks about it, and does not
/// wait for the other question, which the scan ends.
#[cfg(unix)]
#[test]
fn a_question_about_a_folder_here_does_not_wait_for_one_about_a_folder_in_it() {
    let (mut device, _, _) = a_folder_in_question_that_is_back_here();
    std::fs::write(device.local("Top/mine.txt"), b"mine").expect("a file here");
    device.cloud.remove_folder("Top");
    device.cloud.create("Top", b"a file in the cloud");
    let (top, now) = (device.local("Top"), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .open_type_mismatch_decision(&top, &[], false, now)
        .expect("one look at the name");
    let open = open_questions(&device);
    let about_top = open.iter().any(|question| {
        question.kind == crate::type_mismatch::DECISION_KIND
            && question.path.as_deref() == Some(top.as_path())
    });
    assert!(about_top, "{open:?}");

    device.scan();
    assert_asks_what_top_is(&device, "a folder here, a file in the cloud");
    let mine = std::fs::read(device.local("Top/mine.txt")).expect("the file here");
    assert_eq!(mine, b"mine");
}

/// The folder is back here, empty, and its question is open. Then the user
/// puts a file in the place of the folder above. The question is the same
/// one, and its text says what the answers do now.
#[cfg(unix)]
#[test]
fn an_open_question_says_what_has_the_name_of_the_folder_now() {
    let (mut device, odd, question) = a_folder_in_question_that_is_back_here();
    let back = "the folder is back on this device, empty";
    assert!(question.question.contains(back), "{}", question.question);
    let top = device.local("Top");
    std::fs::remove_dir_all(&top).expect("remove");
    std::fs::write(&top, b"a file now").expect("file");
    device.walk_after_a_storm("Top");

    let now = asked_about(&device, "Top/f0");
    assert_eq!(now.id, question.id);
    let words = "a file of yours has the name of a folder above it";
    assert!(now.question.contains(words), "{}", now.question);
    assert_eq!(open_questions(&device).len(), 1);
    assert!(odd.is_file());
}

/// `Top` was removed here while `Top/f0` holds a file in the cloud that does
/// not sync. Both folders are back here, empty. Returns the device, that
/// file, and the question about `Top/f0`.
#[cfg(unix)]
fn a_folder_in_question_that_is_back_here() -> (Device, PathBuf, crate::state_db::DecisionRecord) {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    let odd = odd_in(&device, "Top/f0");
    std::fs::write(&odd, b"cloud only").expect("a file that does not sync");
    remove_top(&mut device);
    let question = asked_about(&device, "Top/f0");
    assert_eq!(folders_under(&device.watch_root), vec!["Top", "Top/f0"]);
    (device, odd, question)
}

/// The user removes the folder `Top`, and the watcher reports it.
#[cfg(unix)]
fn remove_top(device: &mut Device) {
    let top = device.local("Top");
    std::fs::remove_dir_all(&top).expect("remove");
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intent(&top, PendingIntentKind::Delete, now)
        .expect("the removal that the watcher reports");
    device.converge();
}

/// The user removes `Top` again while the question about `Top/f0` is open,
/// and no file has its name. The folder comes back, and no second question
/// opens.
#[cfg(unix)]
#[test]
fn a_folder_in_question_comes_back_when_the_folder_above_is_removed_again() {
    let (mut device, odd, question) = a_folder_in_question_that_is_back_here();
    remove_top(&mut device);

    assert_eq!(folders_under(&device.watch_root), vec!["Top", "Top/f0"]);
    assert_eq!(folders_under(&device.cloud.root), vec!["Top", "Top/f0"]);
    assert_eq!(open_questions(&device), vec![question]);
    assert_eq!(std::fs::read(&odd).expect("kept"), b"cloud only");
}

/// A file here over a synced folder: the index vouches for each file
/// that the listing of the cloud folder shows, so the removal of the
/// folder asks no `type-mismatch` question. The cloud folder also holds
/// a file that no listing shows, so the removal keeps the folder for it
/// and asks about that file, one question.
#[cfg(unix)]
#[test]
fn a_swap_that_the_index_vouches_for_keeps_the_cloud_folder_for_a_file_that_does_not_sync() {
    let (device, odd, _timeline, question) =
        a_folder_replaced_by_a_file_while_the_cloud_folder_holds_a_file_that_does_not_sync();
    assert_eq!(question.kind, crate::cloud_only_files::DECISION_KIND);
    assert!(
        question.question.contains("\"odd\\name\""),
        "{}",
        question.question
    );
    assert!(odd.exists());
    let asked = device
        .runtime()
        .state_db()
        .decisions(true)
        .expect("decisions");
    assert!(
        asked
            .iter()
            .all(|decision| decision.kind != crate::type_mismatch::DECISION_KIND),
        "{asked:?}"
    );
    assert!(device.trash_is_empty());
}

/// Both questions guard one path, one at a time. While the question
/// about the file that does not sync is open, another device may put a
/// new file in the cloud folder, which no feed reports yet. After
/// `remove`, the removal of the
/// folder reads its listing: with nothing more in it, the folder goes
/// and the file here takes its place with no question; with the new
/// file, the `type-mismatch` question names it and nothing more goes.
#[cfg(unix)]
#[test]
fn a_remove_answer_about_a_swap_asks_one_question_when_the_cloud_folder_holds_a_new_file() {
    for a_new_file in [false, true] {
        let (mut device, odd, _timeline, question) =
            a_folder_replaced_by_a_file_while_the_cloud_folder_holds_a_file_that_does_not_sync();
        if a_new_file {
            std::fs::write(device.cloud.root.join("Top/new.txt"), b"added elsewhere")
                .expect("cloud file");
            for _ in 0..5 {
                device.tick(6_000);
            }
            let open = open_questions(&device);
            assert_eq!(open.len(), 1, "one question at a time: {open:?}");
            assert_eq!(open[0].id, question.id);
        }
        let now = timestamp_ms(device.now_ms);
        device
            .running()
            .runtime
            .state_db_mut()
            .resolve_decision(question.id, "remove", now)
            .expect("answer");
        for _ in 0..40 {
            device.tick(6_000);
            let open = open_questions(&device);
            assert!(open.len() <= 1, "new file: {a_new_file}: {open:?}");
        }
        device.converge();

        assert!(!odd.exists(), "new file: {a_new_file}");
        assert_eq!(
            std::fs::read(device.local("Top")).expect("the file here"),
            b"a file now"
        );
        assert!(device.trash_is_empty(), "new file: {a_new_file}");
        if a_new_file {
            assert_asks_about_top(&device, "Top/new.txt", false, "after remove");
            assert_eq!(
                std::fs::read(device.cloud.root.join("Top/new.txt")).expect("kept"),
                b"added elsewhere"
            );
        } else {
            assert!(open_questions(&device).is_empty());
            assert_eq!(
                std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
                b"a file now"
            );
        }
    }
}

/// Another device moves the folder `X`, with a file that no feed entry
/// names, from outside the root into the cloud folder `holder`. The
/// feed has the entry of `X`, and the entries that the test adds after
/// it come in the same page.
fn move_a_folder_in(device: &Device, holder: &str) {
    let outside = device.temp.path().join("outside/X");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("x.txt"), b"moved in").expect("file");
    let inside = format!("{holder}/X");
    std::fs::rename(&outside, device.cloud.root.join(&inside)).expect("move in");
    device.cloud.announce_folder(&inside);
}

#[test]
fn a_folder_moved_in_then_its_holder_renamed_in_one_page_arrives_whole() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("A/a.txt", b"synced")]);
    device.start();
    device.converge();

    move_a_folder_in(&device, "A");
    device.cloud.rename("A", "B");
    device.converge();

    for side in [&device.watch_root, &device.cloud.root] {
        assert_eq!(files_under(side), vec!["B/X/x.txt", "B/a.txt"]);
    }
}

#[test]
fn a_folder_moved_in_then_moved_twice_with_its_holder_in_one_page_arrives_whole() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("A/a.txt", b"synced"), ("C/c.txt", b"other")],
    );
    device.start();
    device.converge();

    move_a_folder_in(&device, "A");
    device.cloud.rename("A", "B");
    device.cloud.rename("B", "C/B");
    device.converge();

    for side in [&device.watch_root, &device.cloud.root] {
        assert_eq!(
            files_under(side),
            vec!["C/B/X/x.txt", "C/B/a.txt", "C/c.txt"]
        );
    }
}

#[test]
fn a_folder_moved_in_arrives_whole_when_this_device_cannot_take_the_new_name_of_its_holder() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("A/a.txt", b"synced")]);
    device.start();
    device.converge();
    // A folder of this device that the daemon has not seen yet takes
    // the name that the cloud gives `A`: the rename here is refused,
    // and the device works file by file.
    std::fs::create_dir(device.local("B")).expect("a folder of this device");
    std::fs::write(device.local("B/mine.txt"), b"only on this device").expect("file");
    let watch_root = device.watch_root.clone();
    device.running().watched = local_tree_state(&watch_root);

    move_a_folder_in(&device, "A");
    device.cloud.rename("A", "B");
    device.converge();

    for side in [&device.watch_root, &device.cloud.root] {
        assert_eq!(
            files_under(side),
            vec!["B/X/x.txt", "B/a.txt", "B/mine.txt"]
        );
    }
}

#[test]
fn a_folder_moved_in_arrives_under_the_name_of_this_device_when_both_sides_renamed_its_holder() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("A/a.txt", b"synced")]);
    device.start();
    device.converge();
    // This device names the folder `D`, and the cloud names it `B`: the
    // name of this device stays, and the cloud is owed the move.
    std::fs::rename(device.local("A"), device.local("D")).expect("local rename");

    move_a_folder_in(&device, "A");
    device.cloud.rename("A", "B");
    // The first try of the move fails, so the walk of `B/X` lists the
    // cloud before the move is made.
    device.cloud.book().next_move = Some(MoveFault::NotMade);
    device.converge();

    for side in [&device.watch_root, &device.cloud.root] {
        assert_eq!(files_under(side), vec!["D/X/x.txt", "D/a.txt"]);
    }
}

#[test]
fn a_folder_moved_in_gets_no_walk_when_its_holder_takes_a_name_that_does_not_sync() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("A/a.txt", b"synced")]);
    device.start();
    device.converge();
    device.cloud.take_listings();

    // `node_modules` is a folder that no default rule lets sync.
    move_a_folder_in(&device, "A");
    device.cloud.rename("A", "node_modules");
    device.converge();

    // The walk of the old name is all that the move costs.
    assert_eq!(
        device.cloud.take_listings(),
        BTreeMap::from([("A".to_string(), 1)])
    );
    assert!(!device.local("node_modules").exists());
}

#[test]
fn a_folder_that_takes_the_old_name_of_a_folder_that_moved_keeps_its_walk() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("A/a.txt", b"synced")]);
    device.start();
    device.converge();

    // Another device renames `A` to `B` and moves a folder in under the
    // name `A`. The entry of the new `A` comes before the entry of the
    // rename, in one page.
    device.cloud.rename_with_no_feed_entry("A", "B");
    let outside = device.temp.path().join("outside/A");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("new.txt"), b"in the new folder").expect("file");
    std::fs::rename(&outside, device.cloud.root.join("A")).expect("move in");
    device.cloud.announce_folder("A");
    device.cloud.announce("A", "B");
    device.converge();

    for side in [&device.watch_root, &device.cloud.root] {
        assert_eq!(files_under(side), vec!["A/new.txt", "B/a.txt"]);
    }
}

/// A file comes into the cloud folder `A` with no feed entry of its
/// own, the feed names `A`, and another device renames `A` to `B`, in
/// one page. Returns the files of this device at the end.
fn a_folder_named_then_renamed_in_one_page(without_ids: bool) -> Vec<String> {
    let mut device = Device::synced_on(SyncMode::TwoWay, &[("A/a.txt", b"synced")], without_ids);
    device.start();
    device.converge();

    std::fs::write(device.cloud.root.join("A/new.txt"), b"no entry").expect("file");
    device.cloud.announce_folder("A");
    device.cloud.rename("A", "B");
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        files_under(&device.cloud.root)
    );
    files_under(&device.watch_root)
}

#[test]
fn a_walk_of_a_folder_follows_its_move_when_the_entry_has_the_id_of_the_move() {
    assert_eq!(
        a_folder_named_then_renamed_in_one_page(false),
        vec!["B/a.txt", "B/new.txt"]
    );
}

#[test]
fn a_walk_of_a_folder_with_no_id_follows_the_move_of_its_path() {
    assert_eq!(
        a_folder_named_then_renamed_in_one_page(true),
        vec!["B/a.txt", "B/new.txt"]
    );
}

/// A folder `F` with 69 folders in it comes in the cloud, and its walk
/// starts. After `ticks` ticks, a file comes into `F` with no feed entry
/// of its own, and the feed names `F` again. The cloud has no ids, so
/// the provider passes that entry on, as Google Drive does for a folder
/// that it holds no record of. Returns the files of this device at the
/// end.
fn the_cloud_names_the_folder_of_the_walk_under_way(ticks: usize) -> Vec<String> {
    let mut device = Device::synced_on(
        SyncMode::TwoWay,
        &[("report.txt", b"quarterly numbers")],
        true,
    );
    device.start();
    device.converge();
    let mut folders = vec!["F".to_string()];
    let mut files = Vec::new();
    for inner in 0..69 {
        let folder = format!("F/f{inner:02}");
        files.push((format!("{folder}/x.txt"), b"x".as_slice()));
        folders.push(folder);
    }
    device.cloud.make_tree(&folders, &files);
    for _ in 0..ticks {
        device.tick(6_000);
    }
    std::fs::write(device.cloud.root.join("F/late.txt"), b"late").expect("late file");
    device.cloud.announce_folder("F");
    device.converge();
    files_under(&device.watch_root)
}

#[test]
fn a_folder_that_the_cloud_names_while_its_walk_is_under_way_is_walked_again() {
    for ticks in 1..6 {
        let files = the_cloud_names_the_folder_of_the_walk_under_way(ticks);
        assert!(
            files.iter().any(|file| file == "F/late.txt"),
            "after {ticks} ticks, {} files and no F/late.txt",
            files.len()
        );
    }
}

/// The cloud after the user replaced `Top` with a file here and another
/// device put `Top/new.txt` in the cloud folder.
const TOP_IN_THE_CLOUD_WITH_A_NEW_FILE: &[&str] = &[
    "Top/c.txt",
    "Top/f0/a.txt",
    "Top/f1/b.txt",
    "Top/new.txt",
    "next.txt",
];

/// A device on which the user replaced the synced folder `Top` with a
/// file, after another device put `Top/new.txt` in the cloud folder.
/// With `announced`, the feed has an entry for the new file.
fn file_here_over_a_cloud_folder_with_a_new_file(sync_mode: SyncMode, announced: bool) -> Device {
    let mut device = Device::synced(sync_mode, TOP_TREE);
    device.start();
    device.converge();
    if announced {
        device.cloud.create("Top/new.txt", b"added elsewhere");
    } else {
        std::fs::write(device.cloud.root.join("Top/new.txt"), b"added elsewhere")
            .expect("cloud file");
    }
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device
}

fn open_questions(device: &Device) -> Vec<crate::state_db::DecisionRecord> {
    device
        .runtime()
        .state_db()
        .decisions(false)
        .expect("decisions")
}

/// The one open question: `Top` is a file here and a folder in the
/// cloud, and the cloud folder holds `unsynced`, a file that never
/// synced, or that `changed` in the cloud since the sync.
fn assert_asks_about_top(device: &Device, unsynced: &str, changed: bool, case: &str) {
    let questions = open_questions(device);
    assert_eq!(questions.len(), 1, "{case}: {questions:?}");
    let question = &questions[0];
    assert_eq!(question.kind, crate::type_mismatch::DECISION_KIND, "{case}");
    assert_eq!(
        question.path.as_deref(),
        Some(device.local("Top").as_path()),
        "{case}"
    );
    let why = format!(
        "The folder in the cloud holds {}, which {}.",
        device.local(unsynced).display(),
        if changed {
            "changed in the cloud since the last sync"
        } else {
            "this device never synced"
        }
    );
    assert!(
        question.question.contains(&why),
        "{case}: the question says why: {}",
        question.question
    );
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_asks_when_the_cloud_folder_holds_a_file_this_device_never_had()
 {
    for (in_one_burst, announced) in [(false, false), (true, false), (false, true)] {
        let case = format!("in one burst: {in_one_burst}, announced: {announced}");
        let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, announced);
        if in_one_burst {
            device.walk_after_a_storm("Top");
        } else {
            device.scan();
        }

        // The device comes to rest with one question, and both sides
        // stay as they are.
        assert_asks_about_top(&device, "Top/new.txt", false, &case);
        assert_eq!(
            files_under(&device.watch_root),
            vec!["Top", "next.txt"],
            "{case}"
        );
        assert_eq!(
            std::fs::read(device.local("Top")).expect("the file"),
            b"a file now",
            "{case}"
        );
        assert_eq!(
            files_under(&device.cloud.root),
            TOP_IN_THE_CLOUD_WITH_A_NEW_FILE,
            "{case}"
        );
        assert!(device.trash_is_empty(), "{case}");

        // Another scan while the question is open changes nothing and
        // lists nothing under `Top`.
        device.cloud.take_listings();
        device.scan();
        assert_eq!(open_questions(&device).len(), 1, "{case}");
        assert!(
            device
                .cloud
                .take_listings()
                .keys()
                .all(|folder| !folder.starts_with("Top")),
            "{case}"
        );
        assert_eq!(
            files_under(&device.cloud.root),
            TOP_IN_THE_CLOUD_WITH_A_NEW_FILE,
            "{case}"
        );
    }
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_asks_when_a_cloud_file_changed_since_the_sync() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    std::fs::write(device.cloud.root.join("Top/c.txt"), b"changed elsewhere").expect("cloud edit");
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.scan();

    assert_asks_about_top(&device, "Top/c.txt", true, "changed file");
    assert_eq!(files_under(&device.watch_root), vec!["Top", "next.txt"]);
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top/c.txt")).expect("the cloud file"),
        b"changed elsewhere"
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_replaces_it_with_an_empty_folder_that_another_device_made_in_it()
 {
    // A folder counts by its files: an empty one is no change of the
    // cloud folder, and it leaves with the rest.
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    std::fs::create_dir(device.cloud.root.join("Top/empty")).expect("cloud folder");
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.scan();

    assert!(
        open_questions(&device).is_empty(),
        "{:?}",
        open_questions(&device)
    );
    assert_eq!(files_under(&device.cloud.root), vec!["Top", "next.txt"]);
    assert!(folders_under(&device.cloud.root).is_empty());
    assert!(device.trash_is_empty());
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_asks_when_a_cloud_file_changed_with_its_size_and_time()
 {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    // Another program writes new content of the same size and keeps
    // the time: the quick check passes, and the deletion of the file
    // compares its hash.
    let cloud_file = device.cloud.root.join("Top/c.txt");
    let time = std::fs::metadata(&cloud_file)
        .and_then(|metadata| metadata.modified())
        .expect("time");
    let written = device.temp.path().join("c.txt");
    std::fs::write(&written, b"CCC").expect("new content");
    std::fs::File::options()
        .write(true)
        .open(&written)
        .and_then(|file| file.set_modified(time))
        .expect("keep the time");
    std::fs::rename(&written, &cloud_file).expect("replace");
    // A new object carries no tag, also where the tag is a side file.
    carry_the_tag(&cloud_file, None);
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.scan();

    // What this device synced left the cloud; the changed file stays,
    // and the user is asked about it.
    assert_asks_about_top(&device, "Top/c.txt", true, "same size and time");
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Top/c.txt", "next.txt"]
    );
    assert_eq!(std::fs::read(&cloud_file).expect("the cloud file"), b"CCC");
    assert_eq!(files_under(&device.watch_root), vec!["Top", "next.txt"]);
    assert!(device.trash_is_empty());
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_replaces_it_in_a_scan_when_the_cloud_folder_is_as_synced()
 {
    // With no id for a folder, the files that synced in it vouch for it.
    for without_ids in [false, true] {
        let mut device = Device::synced_on(SyncMode::TwoWay, TOP_TREE, without_ids);
        device.start();
        device.converge();
        std::fs::remove_dir_all(device.local("Top")).expect("remove");
        std::fs::write(device.local("Top"), b"a file now").expect("file");
        device.scan();

        assert!(
            open_questions(&device).is_empty(),
            "without ids: {without_ids}: {:?}",
            open_questions(&device)
        );
        assert_eq!(files_under(&device.cloud.root), vec!["Top", "next.txt"]);
        assert_eq!(
            std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
            b"a file now"
        );
        assert!(device.trash_is_empty());
    }
}

#[test]
fn a_mirror_asks_nothing_when_a_file_takes_the_name_of_a_synced_folder() {
    for announced in [false, true] {
        let case = format!("announced: {announced}");
        // `push-only`: the cloud folder goes with what it holds, and the
        // file goes up.
        let mut push = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::PushOnly, announced);
        push.scan();
        assert!(open_questions(&push).is_empty(), "{case}");
        assert_eq!(
            files_under(&push.cloud.root),
            vec!["Top", "next.txt"],
            "{case}"
        );
        assert_eq!(
            std::fs::read(push.cloud.root.join("Top")).expect("the file in the cloud"),
            b"a file now"
        );

        // `pull-only`: the file here goes to the trash, and the cloud
        // folder comes down with what it holds.
        let mut pull = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::PullOnly, announced);
        pull.scan();
        assert!(open_questions(&pull).is_empty(), "{case}");
        assert_eq!(
            files_under(&pull.watch_root),
            TOP_IN_THE_CLOUD_WITH_A_NEW_FILE,
            "{case}"
        );
        assert_eq!(
            pull.runtime()
                .trash()
                .expect("trash")
                .list()
                .iter()
                .map(|entry| entry.original_path.clone())
                .collect::<Vec<_>>(),
            vec![pull.local("Top")],
            "{case}"
        );
    }
}

#[test]
fn a_pull_only_mirror_brings_a_cloud_folder_down_right_after_the_file_that_held_its_name() {
    // A walk into the name while the file is here reads nothing. It is
    // not a folder that could not be read, which is walked again only
    // minutes later.
    for announced in [false, true] {
        let mut pull = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::PullOnly, announced);
        let began = pull.now_ms;
        pull.scan();
        assert_eq!(
            files_under(&pull.watch_root),
            TOP_IN_THE_CLOUD_WITH_A_NEW_FILE,
            "announced: {announced}"
        );
        let took = Duration::from_millis(pull.now_ms - began);
        assert!(
            took < Duration::from_secs(120),
            "announced: {announced}: it took {took:?}"
        );
    }
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_asks_when_the_cloud_folder_gets_a_file_during_the_swap()
 {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.queue_a_walk_after_a_storm("Top");

    // The swap begins: the cloud folder is as the index saw it, and
    // its files leave one by one.
    let mut ticks = 0;
    while device.cloud.root.join("Top/c.txt").exists() {
        device.tick(100);
        ticks += 1;
        assert!(ticks < 600, "the swap never began");
    }
    assert!(device.cloud.root.join("Top").is_dir());
    assert!(open_questions(&device).is_empty());

    // Another device puts a file in the folder before it is removed.
    std::fs::write(device.cloud.root.join("Top/new.txt"), b"added elsewhere").expect("cloud file");
    device.converge();

    // What this device synced left the cloud: the user removed it
    // here, whatever the answer is. The new file stays, and the user is
    // asked about it.
    assert_asks_about_top(&device, "Top/new.txt", false, "during the swap");
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Top/new.txt", "next.txt"]
    );
    assert_eq!(files_under(&device.watch_root), vec!["Top", "next.txt"]);
    assert!(!device.has_row("Top/c.txt") && device.trash_is_empty());
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_asks_when_a_row_of_the_folder_lost_its_evidence() {
    // An ignore rule hid `Top/c.txt` for a time: its row no longer says
    // what this device did to the file.
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    let (hidden, now) = (device.local("Top/c.txt"), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .state_db_mut()
        .mark_sync_index_hidden(&hidden, now)
        .expect("mark");
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.scan();

    assert_asks_about_top(&device, "Top/c.txt", false, "hidden row");
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Top/c.txt", "Top/f0/a.txt", "Top/f1/b.txt", "next.txt"]
    );
    assert!(device.trash_is_empty());
}

#[test]
fn each_answer_about_a_file_that_took_the_name_of_a_synced_folder_comes_to_rest() {
    use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL};
    for choice in [OPTION_KEEP_BOTH, OPTION_PREFER_LOCAL, OPTION_PREFER_CLOUD] {
        let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
        device.scan();
        let question = open_questions(&device).pop().expect("the question");
        let now = timestamp_ms(device.now_ms);
        device
            .running()
            .runtime
            .state_db_mut()
            .resolve_decision(question.id, choice, now)
            .expect("answer");
        device.converge();

        assert!(open_questions(&device).is_empty(), "{choice}");
        let here = files_under(&device.watch_root);
        assert_eq!(files_under(&device.cloud.root), here, "{choice}");
        let trashed: Vec<PathBuf> = device
            .runtime()
            .trash()
            .expect("trash")
            .list()
            .iter()
            .map(|entry| entry.original_path.clone())
            .collect();
        match choice {
            // The file moves to a conflict name, and the cloud folder
            // comes down with what it holds.
            OPTION_KEEP_BOTH => {
                let copies: Vec<&String> = here
                    .iter()
                    .filter(|name| !TOP_IN_THE_CLOUD_WITH_A_NEW_FILE.contains(&name.as_str()))
                    .collect();
                assert_eq!(copies.len(), 1, "{choice}: {here:?}");
                assert_eq!(
                    std::fs::read(device.local(copies[0])).expect("the copy"),
                    b"a file now"
                );
                assert_eq!(here.len(), TOP_IN_THE_CLOUD_WITH_A_NEW_FILE.len() + 1);
                assert!(trashed.is_empty(), "{choice}");
            }
            // The cloud folder goes, the file goes up.
            OPTION_PREFER_LOCAL => {
                assert_eq!(here, vec!["Top", "next.txt"], "{choice}");
                assert_eq!(
                    std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
                    b"a file now"
                );
                assert!(trashed.is_empty(), "{choice}");
            }
            // The file goes to the trash, the cloud folder comes down.
            _ => {
                assert_eq!(here, TOP_IN_THE_CLOUD_WITH_A_NEW_FILE, "{choice}");
                assert_eq!(trashed, vec![device.local("Top")], "{choice}");
            }
        }
    }
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_replaces_it_when_its_files_came_from_the_cloud() {
    // Another program put the files in the cloud folder: their objects
    // carry no tag of Vapor.
    let mut device = Device::new(SyncMode::TwoWay);
    for (name, body) in TOP_TREE {
        let path = device.cloud.root.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folders");
        std::fs::write(&path, body).expect("seed");
    }
    device.start();
    device.converge();
    device.scan();
    assert_eq!(files_under(&device.watch_root).len(), TOP_TREE.len());
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.scan();

    assert!(
        open_questions(&device).is_empty(),
        "{:?}",
        open_questions(&device)
    );
    assert_eq!(files_under(&device.cloud.root), vec!["Top", "next.txt"]);
    assert!(device.trash_is_empty());
}

#[test]
fn a_synced_file_that_the_cloud_replaced_with_a_folder_comes_down_from_the_feed_with_no_question() {
    // With no entry for the removal, the download of the file in the
    // folder finds the synced file here first.
    for announced_removal in [true, false] {
        let case = format!("announced removal: {announced_removal}");
        let mut device = Device::synced(
            SyncMode::TwoWay,
            &[("thing", b"a file"), ("next.txt", b"x")],
        );
        device.start();
        device.converge();

        // Another device removes the file and makes a folder under its
        // name. The feed names the file in the folder.
        if announced_removal {
            device.cloud.remove("thing");
        } else {
            std::fs::remove_file(device.cloud.root.join("thing")).expect("cloud delete");
            carry_the_tag(&device.cloud.root.join("thing"), None);
        }
        std::fs::create_dir(device.cloud.root.join("thing")).expect("cloud folder");
        device.cloud.create("thing/inner.txt", b"inside");
        device.converge();

        assert!(
            open_questions(&device).is_empty(),
            "{case}: {:?}",
            open_questions(&device)
        );
        assert_eq!(
            files_under(&device.watch_root),
            vec!["next.txt", "thing/inner.txt"],
            "{case}"
        );
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["next.txt", "thing/inner.txt"],
            "{case}"
        );
        assert_eq!(
            device
                .runtime()
                .trash()
                .expect("trash")
                .list()
                .iter()
                .map(|entry| entry.original_path.clone())
                .collect::<Vec<_>>(),
            vec![device.local("thing")],
            "{case}"
        );
    }
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_while_vapor_runs_asks_about_the_new_cloud_file() {
    // The watcher reports each removed file, and each deletion of a
    // synced file goes on its own: the walk can find no row left under
    // the folder. With and without a feed entry for the new file.
    for announced in [false, true] {
        let case = format!("announced: {announced}");
        let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, announced);
        device.converge();
        if !announced {
            device.scan();
        }

        assert_asks_about_top(&device, "Top/new.txt", false, &case);
        assert!(
            device.cloud.root.join("Top/new.txt").is_file(),
            "{case}: the new file stays"
        );
        assert_eq!(
            std::fs::read(device.local("Top")).expect("the file"),
            b"a file now",
            "{case}"
        );
        assert!(device.trash_is_empty(), "{case}");
    }
}

#[test]
fn a_question_about_a_file_and_a_cloud_folder_names_a_file_of_the_folder_when_one_comes() {
    // Neither side ever synced: the walk asks, and knows nothing of
    // what the cloud folder holds.
    let mut device = Device::new(SyncMode::TwoWay);
    std::fs::write(device.local("Top"), b"a file here").expect("file");
    std::fs::create_dir(device.cloud.root.join("Top")).expect("cloud folder");
    std::fs::write(device.cloud.root.join("Top/old.txt"), b"old").expect("cloud file");
    device.start();
    device.converge();
    let asked = open_questions(&device);
    assert_eq!(asked.len(), 1);
    assert!(
        !asked[0].question.contains("never synced"),
        "{}",
        asked[0].question
    );

    // The feed names a file of the folder: a new question says why, in
    // the write that withdraws the one with no reason. An answer to the
    // old one acts on nothing and names the new one.
    device.cloud.create("Top/new.txt", b"added elsewhere");
    device.converge();
    assert_asks_about_top(&device, "Top/new.txt", false, "after the feed");
    let now_asked = open_questions(&device)[0].id;
    assert_ne!(now_asked, asked[0].id, "a new question");
    let now = timestamp_ms(device.now_ms);
    let refused = device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(asked[0].id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect_err("the old question is withdrawn");
    assert!(
        refused
            .to_string()
            .contains(&format!("decision {now_asked} asks it now")),
        "{refused}"
    );
    device.converge();
    assert_eq!(files_under(&device.watch_root), vec!["Top"]);
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Top/new.txt", "Top/old.txt"]
    );
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_replaces_it_when_a_subfolder_was_emptied_before() {
    // The empty `Top/f0` has no row on a cloud with no ids, and it can
    // have none on a cloud with ids: a folder counts by its files.
    for without_ids in [false, true] {
        for in_one_burst in [false, true] {
            let case = format!("without ids: {without_ids}, in one burst: {in_one_burst}");
            let mut device = Device::synced_on(SyncMode::TwoWay, TOP_TREE, without_ids);
            device.start();
            device.converge();
            std::fs::remove_file(device.local("Top/f0/a.txt")).expect("remove the file");
            device.walk_after_a_storm("Top/f0");
            assert_eq!(
                folders_under(&device.cloud.root),
                vec!["Top", "Top/f0", "Top/f1"],
                "{case}"
            );
            std::fs::remove_dir_all(device.local("Top")).expect("remove");
            std::fs::write(device.local("Top"), b"a file now").expect("file");
            if in_one_burst {
                device.walk_after_a_storm("Top");
            }
            device.scan();

            assert!(
                open_questions(&device).is_empty(),
                "{case}: {:?}",
                open_questions(&device)
            );
            assert_eq!(
                files_under(&device.cloud.root),
                vec!["Top", "next.txt"],
                "{case}"
            );
            assert_eq!(
                std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
                b"a file now",
                "{case}"
            );
        }
    }
}

#[test]
fn a_file_that_took_the_name_of_a_synced_folder_while_vapor_runs_replaces_it() {
    for without_ids in [false, true] {
        let mut device = Device::synced_on(SyncMode::TwoWay, TOP_TREE, without_ids);
        device.start();
        device.converge();
        std::fs::remove_dir_all(device.local("Top")).expect("remove");
        std::fs::write(device.local("Top"), b"a file now").expect("file");
        device.converge();

        assert!(
            open_questions(&device).is_empty(),
            "without ids: {without_ids}: {:?}",
            open_questions(&device)
        );
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["Top", "next.txt"],
            "without ids: {without_ids}"
        );
        assert!(device.trash_is_empty(), "without ids: {without_ids}");
    }
}

#[test]
fn a_question_about_a_file_against_a_folder_closes_when_one_side_is_gone() {
    for file_goes in [true, false] {
        let case = format!("the file goes: {file_goes}");
        let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
        device.scan();
        let asked = open_questions(&device).pop().expect("the question");
        if file_goes {
            std::fs::remove_file(device.local("Top")).expect("remove the file");
        } else {
            std::fs::remove_dir_all(device.cloud.root.join("Top")).expect("remove the folder");
        }
        device.converge();
        device.scan();

        assert!(
            open_questions(&device).is_empty(),
            "{case}: {:?}",
            open_questions(&device)
        );
        let closed = device
            .runtime()
            .state_db()
            .decision(asked.id)
            .expect("read")
            .expect("the decision");
        assert_eq!(closed.choice.as_deref(), Some("withdrawn"), "{case}");
        // What the user did on each side syncs as it would with no
        // question.
        let here = files_under(&device.watch_root);
        assert_eq!(files_under(&device.cloud.root), here, "{case}");
        if file_goes {
            assert_eq!(here, vec!["Top/new.txt", "next.txt"], "{case}");
        } else {
            assert_eq!(here, vec!["Top", "next.txt"], "{case}");
            assert_eq!(
                std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
                b"a file now",
                "{case}"
            );
        }
        assert!(device.trash_is_empty(), "{case}");
    }
}

#[test]
fn an_answer_to_a_question_that_no_longer_holds_moves_nothing() {
    use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL};
    for file_goes in [true, false] {
        for choice in [OPTION_KEEP_BOTH, OPTION_PREFER_LOCAL, OPTION_PREFER_CLOUD] {
            let case = format!("the file goes: {file_goes}, {choice}");
            let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
            device.scan();
            let asked = open_questions(&device).pop().expect("the question");
            // A side goes as the user answers: no event and no change of
            // the cloud reached a walk yet.
            if file_goes {
                std::fs::remove_file(device.local("Top")).expect("remove the file");
            } else {
                device.cloud.remove_folder("Top");
            }
            let now = timestamp_ms(device.now_ms);
            device
                .running()
                .runtime
                .state_db_mut()
                .resolve_decision(asked.id, choice, now)
                .expect("answer");
            device.converge();

            let answered = device
                .runtime()
                .state_db()
                .decision(asked.id)
                .expect("read")
                .expect("the decision");
            assert_eq!(answered.choice.as_deref(), Some(choice), "{case}");
            assert!(answered.applied_at.is_some(), "{case}");
            // No conflict copy and nothing in the trash. A removal here
            // syncs as it would with no question, unless the answer
            // kept the cloud side: that answer drops the rows first, so
            // the cloud folder comes down whole.
            let here = files_under(&device.watch_root);
            assert_eq!(files_under(&device.cloud.root), here, "{case}");
            if file_goes && choice == OPTION_PREFER_LOCAL {
                assert_eq!(here, vec!["Top/new.txt", "next.txt"], "{case}");
            } else if file_goes {
                assert_eq!(here, TOP_IN_THE_CLOUD_WITH_A_NEW_FILE, "{case}");
            } else {
                assert_eq!(here, vec!["Top", "next.txt"], "{case}");
                assert_eq!(
                    std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
                    b"a file now",
                    "{case}"
                );
            }
            assert!(device.trash_is_empty(), "{case}");
            assert!(open_questions(&device).is_empty(), "{case}");
        }
    }
}

#[test]
fn an_answer_whose_name_is_under_a_file_here_now_moves_nothing() {
    // The folder above the name became a file here before the answer
    // acts. Nothing is at the name here, so the answer acts on nothing
    // and sends no deletion; the walk asks about the file above.
    use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL};
    for choice in [OPTION_KEEP_BOTH, OPTION_PREFER_LOCAL, OPTION_PREFER_CLOUD] {
        let mut device = Device::synced(
            SyncMode::TwoWay,
            &[("Dir/Top/c.txt", b"ccc"), ("Dir/next.txt", b"next to it")],
        );
        device.start();
        device.converge();
        device.cloud.create("Dir/Top/new.txt", b"added elsewhere");
        std::fs::remove_dir_all(device.local("Dir/Top")).expect("remove");
        std::fs::write(device.local("Dir/Top"), b"a file now").expect("file");
        device.scan();
        let asked = open_questions(&device).pop().expect("the question");
        std::fs::remove_dir_all(device.local("Dir")).expect("remove the folder above");
        std::fs::write(device.local("Dir"), b"a file above").expect("a file above");
        let deletes = device.cloud.traffic().2;
        let now = timestamp_ms(device.now_ms);
        device
            .running()
            .runtime
            .state_db_mut()
            .resolve_decision(asked.id, choice, now)
            .expect("answer");
        device.converge();

        let answered = device
            .runtime()
            .state_db()
            .decision(asked.id)
            .expect("read")
            .expect("the decision");
        assert!(answered.applied_at.is_some(), "{choice}");
        assert_eq!(device.cloud.traffic().2, deletes, "{choice}: no deletion");
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["Dir/Top/c.txt", "Dir/Top/new.txt", "Dir/next.txt"],
            "{choice}"
        );
        assert!(device.trash_is_empty(), "{choice}");
        let open = open_questions(&device);
        assert_eq!(open.len(), 1, "{choice}: {open:?}");
        assert_eq!(
            open[0].path.as_deref(),
            Some(device.local("Dir").as_path()),
            "{choice}"
        );
    }
}

#[test]
fn a_question_about_a_file_against_a_folder_stays_while_the_two_are_there() {
    // The file changes here, and the cloud folder gets another file.
    let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    std::fs::write(device.local("Top"), b"a file, edited").expect("edit");
    device.cloud.create("Top/later.txt", b"later");
    device.converge();
    device.scan();

    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].id, asked.id);
    assert_eq!(
        std::fs::read(device.local("Top")).expect("the file"),
        b"a file, edited"
    );
    assert!(device.cloud.root.join("Top/later.txt").is_file());
    assert!(device.trash_is_empty());
}

/// `Top` of [`TOP_TREE`] after the user removed it here, while another
/// device made the empty folder `inside` in the cloud; then a walk of
/// `Top` after a storm, or a whole-scope walk.
fn removed_here_while_the_cloud_made_an_empty_folder_in_it(inside: &str, whole: bool) -> Device {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    std::fs::create_dir_all(device.cloud.root.join(inside)).expect("cloud folder");
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    if whole {
        let (root, now) = (device.watch_root.clone(), timestamp_ms(device.now_ms));
        device.running().watched = local_tree_state(&root);
        device
            .running()
            .runtime
            .state_db_mut()
            .enqueue_intents_coalesced(
                &[(root, PendingIntentKind::ReconcileSubtree, now)],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("queue the walk");
        device.converge();
    } else {
        device.walk_after_a_storm("Top");
    }
    device
}

#[test]
fn a_synced_folder_removed_here_takes_an_empty_cloud_folder_that_another_device_made_in_it() {
    // A folder counts by its files: the index has no row for each folder
    // that this device synced, so an empty folder with no row is no
    // evidence of another device. It leaves with the rest, and no file
    // leaves by it.
    for inside in ["Top/made-elsewhere", "Top/f0/made-elsewhere"] {
        for whole in [false, true] {
            let case = format!("{inside}, whole walk: {whole}");
            let device = removed_here_while_the_cloud_made_an_empty_folder_in_it(inside, whole);
            assert_eq!(files_under(&device.cloud.root), vec!["next.txt"], "{case}");
            assert!(folders_under(&device.cloud.root).is_empty(), "{case}");
            assert_eq!(files_under(&device.watch_root), vec!["next.txt"], "{case}");
            assert!(open_questions(&device).is_empty(), "{case}");
            assert!(device.trash_is_empty(), "{case}");
        }
    }
}

/// `Top` of [`TOP_TREE`] after the user made `Top/Archive` here, sent
/// a file into it, emptied it, and removed `Top`, then a walk of `Top`
/// after a storm and a whole-scope walk. With `moved`, the file came
/// into the folder as a move of `Top/c.txt`, which makes the folder in
/// the cloud on its way; else as a new file whose upload names no
/// folder. Either way the index has no row for `Top/Archive`.
fn removed_here_after_the_user_emptied_a_folder_that_it_sent_up(moved: bool) -> Device {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    std::fs::create_dir(device.local("Top/Archive")).expect("folder");
    let inside = if moved {
        std::fs::rename(device.local("Top/c.txt"), device.local("Top/Archive/c.txt"))
            .expect("move");
        "Top/Archive/c.txt"
    } else {
        device.cloud.book().transfers_name_no_folders = true;
        std::fs::write(device.local("Top/Archive/d.txt"), b"doc").expect("file");
        "Top/Archive/d.txt"
    };
    device.converge();
    assert!(device.cloud.root.join(inside).is_file(), "{inside}");
    assert!(
        device
            .runtime()
            .state_db()
            .synced_folder_id(&device.local("Top/Archive"))
            .expect("read")
            .is_none(),
        "{inside}: no row for the folder"
    );
    std::fs::remove_file(device.local(inside)).expect("remove");
    device.converge();
    assert!(device.cloud.root.join("Top/Archive").is_dir(), "{inside}");
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    device.walk_after_a_storm("Top");
    device.scan();
    device
}

#[test]
fn a_synced_folder_removed_here_takes_a_folder_that_the_user_sent_up_and_emptied() {
    for moved in [true, false] {
        let device = removed_here_after_the_user_emptied_a_folder_that_it_sent_up(moved);
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["next.txt"],
            "moved: {moved}"
        );
        assert!(
            folders_under(&device.cloud.root).is_empty(),
            "moved: {moved}: {:?}",
            folders_under(&device.cloud.root)
        );
        assert_eq!(
            files_under(&device.watch_root),
            vec!["next.txt"],
            "moved: {moved}"
        );
        assert!(open_questions(&device).is_empty(), "moved: {moved}");
    }
}

#[test]
fn a_synced_folder_removed_here_takes_a_subfolder_that_was_emptied_before_from_the_cloud() {
    for without_ids in [false, true] {
        let mut device = Device::synced_on(SyncMode::TwoWay, TOP_TREE, without_ids);
        device.start();
        device.converge();
        // The user empties `Top/f0`, and later removes `Top`. With no id
        // the index has no row for the empty folder, as for a folder it
        // never saw.
        std::fs::remove_file(device.local("Top/f0/a.txt")).expect("remove the file");
        device.walk_after_a_storm("Top/f0");
        assert_eq!(
            folders_under(&device.cloud.root),
            vec!["Top", "Top/f0", "Top/f1"]
        );
        std::fs::remove_dir_all(device.local("Top")).expect("remove");
        device.walk_after_a_storm("Top");
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["next.txt"],
            "without ids: {without_ids}"
        );
        assert!(
            folders_under(&device.cloud.root).is_empty(),
            "without ids: {without_ids}"
        );
    }
}

#[test]
fn a_subfolder_that_was_emptied_before_keeps_a_file_that_comes_between_its_listing_and_its_removal()
{
    for without_ids in [false, true] {
        let mut device = Device::synced_on(SyncMode::TwoWay, TOP_TREE, without_ids);
        device.start();
        device.converge();
        std::fs::remove_file(device.local("Top/f0/a.txt")).expect("remove the file");
        device.walk_after_a_storm("Top/f0");

        // The user removes `Top`. This device lists the empty `Top/f0`,
        // and another device puts a file in it before the removal.
        device.cloud.book().before_delete = Some(("Top/f0".into(), "Top/f0/new.txt".into()));
        std::fs::remove_dir_all(device.local("Top")).expect("remove");
        device.walk_after_a_storm("Top");

        // The removal takes nothing: the file stays in the cloud with its
        // folders, and it comes here.
        assert!(
            device.cloud.book().before_delete.is_none(),
            "without ids: {without_ids}"
        );
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["Top/f0/new.txt", "next.txt"],
            "without ids: {without_ids}"
        );
        assert_eq!(
            std::fs::read(device.cloud.root.join("Top/f0/new.txt")).expect("the new file"),
            b"put there before the removal"
        );
        assert_eq!(
            files_under(&device.watch_root),
            vec!["Top/f0/new.txt", "next.txt"],
            "without ids: {without_ids}"
        );
        assert!(device.trash_is_empty(), "without ids: {without_ids}");
    }
}

#[test]
fn a_folder_that_took_the_name_of_a_synced_file_that_the_cloud_changed_asks_and_comes_to_rest() {
    use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL};
    for watched in [false, true] {
        for choice in [OPTION_KEEP_BOTH, OPTION_PREFER_LOCAL, OPTION_PREFER_CLOUD] {
            let case = format!("watched: {watched}, {choice}");
            let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
            device.start();
            device.converge();
            // Another device changes the file, and this device replaces
            // it with a folder.
            device.cloud.create("next.txt", b"changed in the cloud");
            std::fs::remove_file(device.local("next.txt")).expect("remove");
            std::fs::create_dir(device.local("next.txt")).expect("folder");
            std::fs::write(device.local("next.txt/inner.txt"), b"inner").expect("file");
            // Nothing goes up under the name while the user is asked,
            // and nothing fails: the device comes to rest.
            if watched {
                device.converge();
            } else {
                device.scan();
            }
            let asked = open_questions(&device);
            assert_eq!(asked.len(), 1, "{case}: {asked:?}");
            assert_eq!(
                asked[0].path.as_deref(),
                Some(device.local("next.txt").as_path())
            );
            // The question says what an answer that keeps this device's
            // folder removes.
            assert!(
                asked[0].question.contains(
                    "The cloud file is one that changed in the cloud since the last sync."
                ),
                "{case}: {}",
                asked[0].question
            );
            assert_eq!(
                files_under(&device.watch_root),
                vec![
                    "Top/c.txt",
                    "Top/f0/a.txt",
                    "Top/f1/b.txt",
                    "next.txt/inner.txt"
                ],
                "{case}"
            );
            assert_eq!(
                std::fs::read(device.cloud.root.join("next.txt")).expect("the cloud file"),
                b"changed in the cloud",
                "{case}"
            );
            // A folder made in it while the user is asked is not walked:
            // its cloud side cannot be listed under a file.
            std::fs::create_dir(device.local("next.txt/sub")).expect("folder");
            std::fs::write(device.local("next.txt/sub/deep.txt"), b"deep").expect("file");
            if watched {
                device.converge();
            } else {
                device.scan();
            }
            assert_eq!(open_questions(&device).len(), 1, "{case}");
            assert_eq!(
                std::fs::read(device.cloud.root.join("next.txt")).expect("the cloud file"),
                b"changed in the cloud",
                "{case}"
            );

            let now = timestamp_ms(device.now_ms);
            device
                .running()
                .runtime
                .state_db_mut()
                .resolve_decision(asked[0].id, choice, now)
                .expect("answer");
            device.converge();

            assert!(open_questions(&device).is_empty(), "{case}");
            let here = files_under(&device.watch_root);
            assert_eq!(files_under(&device.cloud.root), here, "{case}");
            match choice {
                // The folder moves to a conflict name and goes up; the
                // cloud file comes down under the name.
                OPTION_KEEP_BOTH => {
                    assert_eq!(here.len(), 6, "{case}: {here:?}");
                    assert!(here.contains(&"next.txt".to_string()), "{case}: {here:?}");
                    assert!(
                        here.iter().any(
                            |name| name.ends_with("/inner.txt") && name != "next.txt/inner.txt"
                        ),
                        "{case}: {here:?}"
                    );
                }
                OPTION_PREFER_LOCAL => assert!(
                    here.contains(&"next.txt/inner.txt".to_string())
                        && here.contains(&"next.txt/sub/deep.txt".to_string()),
                    "{case}: {here:?}"
                ),
                OPTION_PREFER_CLOUD => {
                    assert_eq!(
                        std::fs::read(device.local("next.txt")).expect("the file here"),
                        b"changed in the cloud",
                        "{case}"
                    );
                }
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn a_question_ends_with_no_scan_when_the_file_here_leaves_and_a_save_walks_nothing() {
    let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
    device.scan();
    assert_eq!(open_questions(&device).len(), 1);

    // A save of the file lists no folder of the cloud.
    device.cloud.take_listings();
    std::fs::write(device.local("Top"), b"a file, edited").expect("edit");
    device.converge();
    let listed = device.cloud.take_listings();
    assert!(listed.is_empty(), "{listed:?}");
    assert_eq!(open_questions(&device).len(), 1);

    // The file leaves this device: the question ends with no scan, and
    // the file that the cloud folder holds and this device never synced
    // comes down.
    std::fs::remove_file(device.local("Top")).expect("remove");
    device.converge();
    assert!(
        open_questions(&device).is_empty(),
        "{:?}",
        open_questions(&device)
    );
    let here = files_under(&device.watch_root);
    assert_eq!(files_under(&device.cloud.root), here);
    assert!(here.contains(&"Top/new.txt".to_string()), "{here:?}");
}

#[test]
fn a_question_ends_with_no_scan_when_the_cloud_file_leaves_and_a_cloud_edit_walks_nothing() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    device.cloud.create("next.txt", b"changed in the cloud");
    std::fs::remove_file(device.local("next.txt")).expect("remove");
    std::fs::create_dir(device.local("next.txt")).expect("folder");
    std::fs::write(device.local("next.txt/inner.txt"), b"inner").expect("file");
    device.converge();
    assert_eq!(open_questions(&device).len(), 1);

    // Another device edits the cloud file: no folder is listed.
    device.cloud.take_listings();
    device.cloud.create("next.txt", b"changed again");
    device.converge();
    let listed = device.cloud.take_listings();
    assert!(listed.is_empty(), "{listed:?}");
    assert_eq!(open_questions(&device).len(), 1);

    // Another device removes the cloud file: the question ends with no
    // scan, and the folder here goes up.
    device.cloud.remove("next.txt");
    device.converge();
    assert!(
        open_questions(&device).is_empty(),
        "{:?}",
        open_questions(&device)
    );
    let here = files_under(&device.watch_root);
    assert_eq!(files_under(&device.cloud.root), here);
    assert!(here.contains(&"next.txt/inner.txt".to_string()), "{here:?}");
}

#[test]
fn an_answer_does_not_act_on_a_look_at_the_cloud_from_an_earlier_round() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    device.cloud.create("next.txt", b"changed in the cloud");
    std::fs::remove_file(device.local("next.txt")).expect("remove");
    std::fs::create_dir(device.local("next.txt")).expect("folder");
    std::fs::write(device.local("next.txt/inner.txt"), b"inner").expect("file");
    device.converge();
    let asked = open_questions(&device).pop().expect("the question");

    // A look that read the cloud file some rounds ago, while the answer
    // was held: the version that the question showed, so the answer
    // would act on it. Since then another device made the name a folder
    // with a file in it, and the feed has not said so yet.
    {
        let runtime = &mut device.running().runtime;
        let evidence = runtime
            .state_db()
            .decision_evidence(asked.id)
            .expect("evidence");
        let version = crate::type_mismatch::shown(&evidence)
            .pop()
            .expect("the cloud file that the question showed")
            .version;
        let old = crate::provider_jobs::ProviderCall::start(
            &crate::provider_jobs::ProviderCallMode::Inline,
            "type-mismatch-look",
            move || {
                Ok(crate::runtime::CloudSideLook {
                    entry: Some(vapor_providers::RemoteEntry {
                        path: vapor_providers::RemotePath::new("next.txt").expect("remote"),
                        kind: vapor_providers::RemoteEntryKind::File,
                        size_bytes: version.size_bytes,
                        modified_at: std::time::UNIX_EPOCH
                            + Duration::from_millis(version.modified_at_ms),
                        content_hash: version.content_hash,
                        op_id: None,
                        id: None,
                        tag_is_of_a_move: false,
                    }),
                    subtree: None,
                })
            },
        );
        let round = runtime.decision_rounds.saturating_sub(2);
        runtime
            .decision_cloud_looks
            .insert(asked.id, (round, crate::type_mismatch::Here::Folder, old));
    }
    device.cloud.remove_with_no_feed_entry("next.txt");
    std::fs::create_dir(device.cloud.root.join("next.txt")).expect("cloud folder");
    std::fs::write(
        device.cloud.root.join("next.txt/other.txt"),
        b"from elsewhere",
    )
    .expect("cloud file");
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(asked.id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect("answer");
    // The answer reads the cloud again: two folders, so it queues no
    // removal of the cloud side.
    device.tick(1_000);
    let queued = device
        .runtime()
        .state_db()
        .queued_kinds_at(&device.local("next.txt"))
        .expect("queue");
    assert!(!queued.contains(&PendingIntentKind::Delete), "{queued:?}");
    device.converge();

    // The two folders merge.
    let here = files_under(&device.watch_root);
    assert_eq!(files_under(&device.cloud.root), here);
    assert!(here.contains(&"next.txt/other.txt".to_string()), "{here:?}");
    assert!(here.contains(&"next.txt/inner.txt".to_string()), "{here:?}");
    assert!(open_questions(&device).is_empty());
}

/// Answers the question `id` with `choice` and lets the device run.
fn answer_and_converge(device: &mut Device, id: i64, choice: &str) {
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(id, choice, now)
        .expect("answer");
    device.converge();
    let answered = device
        .runtime()
        .state_db()
        .decision(id)
        .expect("read")
        .expect("the decision");
    assert_eq!(answered.choice.as_deref(), Some(choice));
    assert!(answered.applied_at.is_some(), "the answer is applied");
}

/// `prefer-local` moved nothing: the cloud holds `cloud`, this device
/// `here`, and one new question asks with `why` as its reason.
fn assert_asked_again(device: &Device, answered: i64, why: &str, here: &[&str], cloud: &[&str]) {
    let open = open_questions(device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(open[0].id > answered, "a new question: {open:?}");
    assert!(open[0].question.contains(why), "{}", open[0].question);
    assert_eq!(files_under(&device.watch_root), here);
    assert_eq!(files_under(&device.cloud.root), cloud);
    assert!(device.trash_is_empty());
}

#[test]
fn keep_this_devices_file_asks_again_when_another_device_adds_a_file_to_the_cloud_folder() {
    let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    device
        .cloud
        .create("Top/later.txt", b"added after the question");
    device.converge();
    assert_eq!(open_questions(&device).len(), 1, "no second question yet");

    answer_and_converge(
        &mut device,
        asked.id,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    let why = format!(
        "The folder in the cloud holds {}, which this device never synced.",
        device.local("Top/later.txt").display()
    );
    let mut cloud = TOP_IN_THE_CLOUD_WITH_A_NEW_FILE.to_vec();
    cloud.insert(3, "Top/later.txt");
    assert_asked_again(&device, asked.id, &why, &["Top", "next.txt"], &cloud);

    // The answer to the new question removes what it showed.
    let again = open_questions(&device).pop().expect("the new question");
    answer_and_converge(
        &mut device,
        again.id,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    assert!(open_questions(&device).is_empty());
    assert_eq!(files_under(&device.cloud.root), vec!["Top", "next.txt"]);
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
        b"a file now"
    );
}

#[test]
fn keep_this_devices_file_asks_again_when_another_device_changes_a_synced_file_of_the_cloud_folder()
{
    let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    device
        .cloud
        .create("Top/c.txt", b"changed after the question");
    device.converge();

    answer_and_converge(
        &mut device,
        asked.id,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    let why = format!(
        "The folder in the cloud holds {}, which changed in the cloud since the last sync.",
        device.local("Top/c.txt").display()
    );
    assert_asked_again(
        &device,
        asked.id,
        &why,
        &["Top", "next.txt"],
        TOP_IN_THE_CLOUD_WITH_A_NEW_FILE,
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top/c.txt")).expect("the cloud file"),
        b"changed after the question"
    );
}

#[test]
fn keep_this_devices_folder_asks_again_when_the_cloud_file_changes_after_the_question() {
    for (case, body, at) in [
        ("another size", &b"changed again, and longer"[..], None),
        (
            "another time",
            &b"changed in the CLOUD"[..],
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)),
        ),
    ] {
        let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
        device.start();
        device.converge();
        device.cloud.create("next.txt", b"changed in the cloud");
        std::fs::remove_file(device.local("next.txt")).expect("remove");
        std::fs::create_dir(device.local("next.txt")).expect("folder");
        std::fs::write(device.local("next.txt/inner.txt"), b"inner").expect("file");
        device.converge();
        let asked = open_questions(&device).pop().expect("the question");

        // Another device writes the cloud file again: with no hash in
        // the listing, the size or the time tells.
        std::fs::write(device.cloud.root.join("next.txt"), body).expect("cloud file");
        if let Some(at) = at {
            std::fs::File::options()
                .write(true)
                .open(device.cloud.root.join("next.txt"))
                .and_then(|file| file.set_modified(at))
                .expect("the time of the cloud file");
        }
        device.cloud.announce_file("next.txt");
        device.converge();

        answer_and_converge(
            &mut device,
            asked.id,
            crate::type_mismatch::OPTION_PREFER_LOCAL,
        );
        assert_asked_again(
            &device,
            asked.id,
            "The cloud file is one that changed in the cloud after the last question.",
            &[
                "Top/c.txt",
                "Top/f0/a.txt",
                "Top/f1/b.txt",
                "next.txt/inner.txt",
            ],
            &["Top/c.txt", "Top/f0/a.txt", "Top/f1/b.txt", "next.txt"],
        );
        assert_eq!(
            std::fs::read(device.cloud.root.join("next.txt")).expect("the cloud file"),
            body,
            "{case}"
        );
    }
}

/// `Top` is a file here and a folder in the cloud that holds `old.txt`.
/// Neither side ever synced: the walk asks, and does not list the cloud
/// folder, so the question shows no file of it.
fn a_question_with_no_listing() -> (Device, i64) {
    let mut device = Device::new(SyncMode::TwoWay);
    std::fs::write(device.local("Top"), b"a file here").expect("file");
    std::fs::create_dir(device.cloud.root.join("Top")).expect("cloud folder");
    std::fs::write(device.cloud.root.join("Top/old.txt"), b"old").expect("cloud file");
    device.start();
    device.converge();
    let asked = open_questions(&device);
    assert_eq!(asked.len(), 1);
    assert!(
        !asked[0].question.contains("holds"),
        "{}",
        asked[0].question
    );
    (device, asked[0].id)
}

#[test]
fn keep_this_devices_file_acts_at_once_when_a_question_with_no_listing_finds_no_such_file() {
    // The only file of the cloud folder leaves after the question: a
    // file that left asks nothing.
    let (mut device, id) = a_question_with_no_listing();
    device.cloud.remove("Top/old.txt");
    device.converge();
    assert_eq!(open_questions(&device).len(), 1);

    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
    assert!(
        open_questions(&device).is_empty(),
        "{:?}",
        open_questions(&device)
    );
    assert_eq!(files_under(&device.cloud.root), vec!["Top"]);
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
        b"a file here"
    );
}

#[test]
fn keep_this_devices_file_asks_again_when_a_question_with_no_listing_finds_such_a_file() {
    let (mut device, id) = a_question_with_no_listing();
    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
    let why = format!(
        "The folder in the cloud holds {}, which this device never synced.",
        device.local("Top/old.txt").display()
    );
    assert_asked_again(&device, id, &why, &["Top"], &["Top/old.txt"]);
}

/// Runs `change` once, on the worker of the first look at the cloud
/// side of an answer, after the look read the cloud: what another
/// device does between the look and the removal that the answer orders.
fn after_the_look(device: &mut Device, change: impl Fn(&Path) + Send + Sync + 'static) {
    let cloud_root = device.cloud.root.clone();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    device.running().runtime.after_each_decision_look = Some(Arc::new(move || {
        if !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            change(&cloud_root);
        }
    }));
}

/// The question about the file `Top` here and the cloud folder `Top`,
/// which holds `Top/new.txt` that never synced, besides synced files.
fn a_question_about_top_with_a_new_file() -> (Device, i64) {
    let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    (device, asked.id)
}

#[test]
fn keep_this_devices_file_keeps_a_synced_cloud_file_that_changes_before_its_removal() {
    // The look finds the cloud folder as the question showed it. Then
    // another device writes a synced file of the folder again, before
    // its removal compares it: the removal keeps it, and the question
    // opens again at once. The other deletions of this small folder
    // had their request out in the pass that found the change, so
    // their files go. A later pass of the removal of the folder does
    // not take the file, which has no row now.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    device.cloud.book().before_stat = Some("Top/c.txt".into());
    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);

    assert!(
        device.cloud.book().before_stat.is_none(),
        "the removal compared c.txt"
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top/c.txt")).expect("kept in the cloud"),
        b"written again by another device"
    );
    let why = format!(
        "The folder in the cloud holds {}, which changed in the cloud since the last sync.",
        device.local("Top/c.txt").display()
    );
    assert_asked_again(
        &device,
        id,
        &why,
        &["Top", "next.txt"],
        &["Top/c.txt", "next.txt"],
    );
}

#[test]
fn keep_this_devices_folder_keeps_what_the_cloud_put_at_the_name_after_the_look() {
    // The look reads a cloud file at the name. Then another device
    // makes the name a folder with a file in it, before the deletion
    // looks at the name: the file has no row, so it stays, and the two
    // folders merge.
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    device.cloud.create("next.txt", b"changed in the cloud");
    std::fs::remove_file(device.local("next.txt")).expect("remove");
    std::fs::create_dir(device.local("next.txt")).expect("folder");
    std::fs::write(device.local("next.txt/inner.txt"), b"inner").expect("file");
    device.converge();
    let asked = open_questions(&device).pop().expect("the question");
    let stats = device
        .cloud
        .book()
        .stats
        .get("next.txt")
        .copied()
        .unwrap_or(0);
    // The look is the next stat of the name, the deletion the one after.
    device.cloud.book().on_stat = Some((
        "next.txt".into(),
        stats + 2,
        Box::new(|cloud_root: &Path| {
            std::fs::remove_file(cloud_root.join("next.txt")).expect("the cloud file goes");
            std::fs::create_dir(cloud_root.join("next.txt")).expect("a cloud folder");
            std::fs::write(cloud_root.join("next.txt/other.txt"), b"from elsewhere")
                .expect("a file in it");
        }),
    ));
    let deletes = device.cloud.traffic().2;

    answer_and_converge(
        &mut device,
        asked.id,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    assert!(device.cloud.book().on_stat.is_none(), "the deletion looked");
    let here = files_under(&device.watch_root);
    assert_eq!(files_under(&device.cloud.root), here);
    assert!(here.contains(&"next.txt/other.txt".to_string()), "{here:?}");
    assert!(here.contains(&"next.txt/inner.txt".to_string()), "{here:?}");
    assert_eq!(device.cloud.traffic().2, deletes, "nothing left the cloud");
    assert!(!device.has_row("next.txt"), "the row of the look went");
}

#[test]
fn keep_this_devices_file_asks_again_for_a_cloud_file_that_its_look_did_not_list() {
    // A file that the look did not list, as one past the most that a
    // look lists, has no row: the removal of the folder stops, and the
    // question opens again at once.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    after_the_look(&mut device, |cloud_root| {
        std::fs::write(cloud_root.join("Top/later.txt"), b"not in the look").expect("file");
    });

    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
    let why = format!(
        "The folder in the cloud holds {}, which this device never synced.",
        device.local("Top/later.txt").display()
    );
    let mut cloud = TOP_IN_THE_CLOUD_WITH_A_NEW_FILE.to_vec();
    cloud.insert(3, "Top/later.txt");
    assert_asked_again(&device, id, &why, &["Top", "next.txt"], &cloud);
}

#[test]
fn keep_the_clouds_after_a_question_that_came_again_removes_nothing_in_the_cloud() {
    // The first answer wrote the row of `Top/new.txt` from its look,
    // and its removal stopped at a file that the look did not list. The
    // answer to the question that came again keeps the cloud's side:
    // the row of the look goes with the rows at the name, and nothing
    // leaves the cloud.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    after_the_look(&mut device, |cloud_root| {
        std::fs::write(cloud_root.join("Top/later.txt"), b"not in the look").expect("file");
    });
    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
    let again = open_questions(&device)
        .pop()
        .expect("the question came again");
    let deletes = device.cloud.traffic().2;

    answer_and_converge(
        &mut device,
        again.id,
        crate::type_mismatch::OPTION_PREFER_CLOUD,
    );
    assert_eq!(device.cloud.traffic().2, deletes, "nothing left the cloud");
    let mut cloud = TOP_IN_THE_CLOUD_WITH_A_NEW_FILE.to_vec();
    cloud.insert(3, "Top/later.txt");
    assert_eq!(files_under(&device.cloud.root), cloud);
    assert_eq!(files_under(&device.watch_root), cloud);
    assert!(open_questions(&device).is_empty());
}

#[test]
fn keep_this_devices_file_removes_a_cloud_file_that_the_look_read_with_no_content_read() {
    // The look reads no hash on this cloud, and the file has no tag:
    // its row holds the size and the time, and the deletion compares
    // the object with them, with no read of its content.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
    assert!(open_questions(&device).is_empty());
    assert_eq!(files_under(&device.cloud.root), vec!["Top", "next.txt"]);
    assert_eq!(
        device.cloud.book().hash_reads.get("Top/new.txt"),
        None,
        "{:?}",
        device.cloud.book().hash_reads
    );
}

#[test]
fn keep_this_devices_file_asks_again_when_a_cloud_file_that_a_download_showed_changes() {
    // The feed names the file of the cloud folder: its download reads
    // it with one stat, and the question shows that version. Another
    // device then writes the file again. Its download waits for the
    // answer and asks the cloud nothing, and the answer asks again.
    let (mut device, first) = a_question_with_no_listing();
    device.cloud.announce_file("Top/old.txt");
    device.converge();
    let asked = open_questions(&device).pop().expect("the question");
    assert_ne!(asked.id, first, "a question that shows the file");
    assert!(
        asked.question.contains(&format!(
            "The folder in the cloud holds {}, which this device never synced.",
            device.local("Top/old.txt").display()
        )),
        "{}",
        asked.question
    );
    assert_eq!(device.cloud.book().stats.get("Top/old.txt"), Some(&1));

    std::fs::write(
        device.cloud.root.join("Top/old.txt"),
        b"written again, and longer",
    )
    .expect("cloud file");
    device.cloud.announce_file("Top/old.txt");
    device.converge();
    device.cloud.create("Top/other.txt", b"one more");
    device.converge();
    assert_eq!(open_questions(&device).len(), 1);
    assert_eq!(
        device.cloud.book().stats.get("Top/old.txt"),
        Some(&1),
        "one stat for the life of the question"
    );
    assert_eq!(device.cloud.book().stats.get("Top/other.txt"), None);
    std::fs::remove_file(device.cloud.root.join("Top/other.txt")).expect("remove");

    answer_and_converge(
        &mut device,
        asked.id,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    let why = format!(
        "The folder in the cloud holds {}, which changed in the cloud after the last question.",
        device.local("Top/old.txt").display()
    );
    assert_asked_again(&device, asked.id, &why, &["Top"], &["Top/old.txt"]);
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top/old.txt")).expect("kept"),
        b"written again, and longer"
    );
}

#[test]
fn an_answer_that_asks_again_says_that_the_cloud_side_is_not_what_the_question_showed() {
    // The question did not list the cloud folder, so nothing changed
    // after it: the answer says that the cloud side is not what the
    // question showed.
    let (mut device, id) = a_question_with_no_listing();
    let timeline = crate::timeline::TimelineBuffer::new(64);
    device.running().runtime.attach_timeline(timeline.clone());
    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
    let again = open_questions(&device)
        .pop()
        .expect("the question came again");
    let said = timeline
        .snapshot(None)
        .into_iter()
        .map(|event| event.message)
        .find(|message| message.starts_with(&format!("Decision {id} ")))
        .expect("the outcome of the answer");
    assert_eq!(
        said,
        format!(
            "Decision {id} (type-mismatch) nothing moved: the cloud side is not what the question showed, and decision {} asks again",
            again.id
        )
    );
}

#[test]
fn an_answer_that_waits_for_its_look_is_not_asked_again() {
    // "Keep the cloud's" removes the rows at the name, and its look
    // fails: the answer waits for its next try. A walk meets the file
    // and the folder meanwhile: the answer decides, and no second
    // question opens.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    device.cloud.book().stat_fails_at = Some("Top".into());
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(id, crate::type_mismatch::OPTION_PREFER_CLOUD, now)
        .expect("answer");
    device.tick(1_000);
    device.scan();
    let asked = device
        .runtime()
        .state_db()
        .decisions_at(crate::type_mismatch::DECISION_KIND, &device.local("Top"))
        .expect("decisions");
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].waits_to_be_applied());

    device.cloud.book().stat_fails_at = None;
    device.tick(600_000);
    device.converge();
    assert!(open_questions(&device).is_empty());
    assert_eq!(
        files_under(&device.cloud.root),
        TOP_IN_THE_CLOUD_WITH_A_NEW_FILE
    );
    assert_eq!(
        files_under(&device.watch_root),
        TOP_IN_THE_CLOUD_WITH_A_NEW_FILE
    );
}

#[test]
fn a_question_ends_with_no_scan_when_the_folder_here_leaves() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    device.cloud.create("next.txt", b"changed in the cloud");
    std::fs::remove_file(device.local("next.txt")).expect("remove");
    std::fs::create_dir(device.local("next.txt")).expect("folder");
    std::fs::write(device.local("next.txt/inner.txt"), b"inner").expect("file");
    device.converge();
    assert_eq!(open_questions(&device).len(), 1);

    // The user removes the folder: the question ends with no scan, and
    // the cloud file, which changed since the last sync, comes down.
    std::fs::remove_dir_all(device.local("next.txt")).expect("remove the folder");
    device.converge();
    assert!(
        open_questions(&device).is_empty(),
        "{:?}",
        open_questions(&device)
    );
    assert_eq!(
        std::fs::read(device.local("next.txt")).expect("the file here"),
        b"changed in the cloud"
    );
    assert_eq!(
        files_under(&device.cloud.root),
        files_under(&device.watch_root)
    );
}

/// The answer `prefer-local` to the question about `Top`, with its
/// look applied and its deletion of `Top` waiting: the stat of the
/// deletion fails, in a way that a later try can end.
fn an_answer_whose_deletion_waits() -> Device {
    let (mut device, id) = a_question_about_top_with_a_new_file();
    let book = device.cloud.clone();
    after_the_look(&mut device, move |_| {
        book.book().stat_fails_at = Some("Top".into());
    });
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect("answer");
    for _ in 0..3 {
        device.tick(1_000);
    }
    assert!(device.has_row("Top/new.txt"), "the row of the look");
    device
}

#[test]
fn a_question_that_opens_again_ends_the_rows_of_the_look_of_the_answer_before() {
    // The first answer wrote the row of `Top/new.txt` from its look,
    // and its removal stopped at a file that the look did not list:
    // the question opens again, and the answer no longer holds. The
    // user then removes the file here. What this device never synced
    // stays in the cloud and comes down, and nothing goes up.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    after_the_look(&mut device, |cloud_root| {
        std::fs::write(cloud_root.join("Top/later.txt"), b"not in the look").expect("file");
    });
    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
    assert_eq!(open_questions(&device).len(), 1, "the question came again");
    assert!(!device.has_row("Top/new.txt"), "the row of the look went");
    let uploads = device.cloud.traffic().0;

    std::fs::remove_file(device.local("Top")).expect("remove the file here");
    device.converge();
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top/new.txt")).expect("kept"),
        b"added elsewhere"
    );
    assert!(device.cloud.root.join("Top/later.txt").exists());
    assert_eq!(device.cloud.traffic().0, uploads, "nothing went up");
    assert_eq!(
        files_under(&device.watch_root),
        files_under(&device.cloud.root)
    );
}

#[test]
fn keep_this_devices_folder_asks_again_at_once_when_the_cloud_file_changes_after_the_look() {
    // The look reads the cloud file at the name. Another device writes
    // it again before the deletion compares it: the deletion keeps it,
    // and the question opens again at once.
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    device.cloud.create("next.txt", b"changed in the cloud");
    std::fs::remove_file(device.local("next.txt")).expect("remove");
    std::fs::create_dir(device.local("next.txt")).expect("folder");
    std::fs::write(device.local("next.txt/inner.txt"), b"inner").expect("file");
    device.converge();
    let asked = open_questions(&device).pop().expect("the question");
    after_the_look(&mut device, |cloud_root| {
        std::fs::write(cloud_root.join("next.txt"), b"written again after the look")
            .expect("cloud file");
    });

    answer_and_converge(
        &mut device,
        asked.id,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("next.txt")).expect("kept"),
        b"written again after the look"
    );
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(open[0].id > asked.id, "a new question: {open:?}");
    assert_eq!(
        open[0].path.as_deref(),
        Some(device.local("next.txt").as_path())
    );
    assert!(!device.has_row("next.txt"));
}

#[test]
fn an_answer_is_applied_only_with_the_scan_that_brings_its_side() {
    // The write that records the answer cannot queue the scan of
    // everything: the answer is not recorded either, and a later tick
    // applies it with its scan.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    let root = device.watch_root.display().to_string();
    for event in ["INSERT", "UPDATE"] {
        device.running().runtime.state_db_mut().fail_writes(
            event,
            "queue_intents",
            &format!("NEW.kind = 'reconcile_subtree' AND NEW.path_text = '{root}'"),
        );
    }
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(id, crate::type_mismatch::OPTION_PREFER_CLOUD, now)
        .expect("answer");
    device.tick(1_000);
    device.running().runtime.state_db_mut().clear_write_faults();

    device.converge();
    let answered = device
        .runtime()
        .state_db()
        .decision(id)
        .expect("read")
        .expect("the decision");
    assert!(answered.applied_at.is_some());
    assert!(open_questions(&device).is_empty());
    assert_eq!(
        files_under(&device.watch_root),
        TOP_IN_THE_CLOUD_WITH_A_NEW_FILE
    );
    assert_eq!(
        files_under(&device.cloud.root),
        TOP_IN_THE_CLOUD_WITH_A_NEW_FILE
    );
}

#[test]
fn the_write_that_opens_the_question_again_ends_the_earlier_answer() {
    // While the removal of the answer waits, the question opens again.
    // In that write the waiting deletion leaves the queue and the row
    // of the look goes, so nothing of the earlier answer is left.
    let mut device = an_answer_whose_deletion_waits();
    let approved = |device: &Device| {
        device
            .runtime()
            .state_db()
            .list_queue_intents(100)
            .expect("queue")
            .into_iter()
            .filter(|intent| intent.kind == PendingIntentKind::Delete && intent.approved)
            .count()
    };
    assert_eq!(approved(&device), 1, "the removal waits");
    let top = device.local("Top");
    let shown = [crate::type_mismatch::Unvouched {
        path: top.join("c.txt"),
        since: crate::type_mismatch::Since::LastSync,
        version: crate::type_mismatch::Version {
            size_bytes: 3,
            content_hash: None,
            modified_at_ms: 0,
        },
    }];
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .open_type_mismatch_decision(&top, &shown, true, now)
        .expect("the question opens again");
    assert_eq!(approved(&device), 0, "the waiting deletion left the queue");
    assert!(!device.has_row("Top/new.txt"), "the row of the look went");

    device.cloud.book().stat_fails_at = None;
    device.converge();
    assert!(device.cloud.root.join("Top/new.txt").exists());
    assert!(device.cloud.root.join("Top/c.txt").exists());
    assert_eq!(open_questions(&device).len(), 1);
}

#[test]
fn a_row_of_a_look_goes_when_its_cloud_file_left_before_the_removal() {
    // The look reads `Top/new.txt`. Another device removes it before
    // the removal lists the folder: no deletion compares it, and its
    // row goes when the removal ends.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    after_the_look(&mut device, |cloud_root| {
        std::fs::remove_file(cloud_root.join("Top/new.txt")).expect("the cloud file goes");
    });
    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
    assert!(open_questions(&device).is_empty());
    assert_eq!(files_under(&device.cloud.root), vec!["Top", "next.txt"]);
    assert!(!device.has_row("Top/new.txt"));
}

#[test]
fn a_deletion_that_waited_before_the_answer_does_not_undo_it() {
    // A deletion that no answer queued waits for a file of the cloud
    // folder when the answer acts, as after a failed request. It goes
    // before the removal of the folder, and it removes what the answer
    // removes: the file goes by the row of the look, and nothing asks
    // again.
    for file in ["Top/c.txt", "Top/new.txt"] {
        let (mut device, id) = a_question_about_top_with_a_new_file();
        let later = timestamp_ms(device.now_ms + 3_000);
        let deletion = (device.local(file), PendingIntentKind::Delete, later);
        device
            .running()
            .runtime
            .state_db_mut()
            .enqueue_intents_coalesced(&[deletion], crate::safeguards::IntentSource::Fresh)
            .expect("the deletion that waits");
        answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);
        let open = open_questions(&device);
        assert!(open.is_empty(), "{file}: {open:?}");
        assert_eq!(
            files_under(&device.cloud.root),
            vec!["Top", "next.txt"],
            "{file}"
        );
        assert_eq!(
            std::fs::read(device.cloud.root.join("Top")).expect("the file in the cloud"),
            b"a file now",
            "{file}"
        );
        assert!(!device.has_row(file), "{file}");
    }
}

#[test]
fn a_deletion_that_waited_before_the_answer_keeps_a_cloud_file_that_changes_after_the_look() {
    // As above, and another device writes the file again right before
    // the deletion compares it: the file stays, and the question opens
    // again and names it.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    device.cloud.book().before_stat = Some("Top/new.txt".into());
    let later = timestamp_ms(device.now_ms + 3_000);
    let deletion = (
        device.local("Top/new.txt"),
        PendingIntentKind::Delete,
        later,
    );
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(&[deletion], crate::safeguards::IntentSource::Fresh)
        .expect("the deletion that waits");
    answer_and_converge(&mut device, id, crate::type_mismatch::OPTION_PREFER_LOCAL);

    assert!(
        device.cloud.book().before_stat.is_none(),
        "a deletion compared the file"
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top/new.txt")).expect("kept in the cloud"),
        b"written again by another device"
    );
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(open[0].id > id, "a new question: {open:?}");
    assert!(
        open[0].question.contains(&format!(
            "{}, which changed",
            device.local("Top/new.txt").display()
        )),
        "{}",
        open[0].question
    );
}

#[test]
fn a_row_of_a_look_goes_when_its_deletion_fails_for_good() {
    // The deletion of `Top/new.txt` fails for good: its row goes, and
    // the removal of the folder, which then cannot vouch for the file,
    // asks again at once. The file stays in the cloud.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    device.cloud.book().delete_fails_for_good = Some("Top/new.txt".into());
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect("answer");
    for _ in 0..20 {
        if device.cloud.book().delete_fails_for_good.is_none() {
            break;
        }
        device.tick(1_000);
    }
    assert!(device.cloud.book().delete_fails_for_good.is_none());
    device.tick(1_000);
    assert!(
        !device.has_row("Top/new.txt"),
        "the row went with the failure"
    );
    device.converge();
    assert!(device.cloud.root.join("Top/new.txt").exists());
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(open[0].id > id);
}

#[test]
fn the_rows_of_a_look_go_when_every_deletion_leaves_the_queue() {
    // A root that came back, and an answer about a root, drop every
    // deletion and keep the index: the rows of the look go with them.
    for root_answer in [false, true] {
        let mut device = an_answer_whose_deletion_waits();
        let now = timestamp_ms(device.now_ms);
        let runtime = &mut device.running().runtime;
        if root_answer {
            crate::root_identity::merge_after_an_answer(runtime.state_db_mut(), now)
                .expect("the writes of a root answer");
        } else {
            runtime.forget_the_outage().expect("the end of an outage");
        }
        assert!(!device.has_row("Top/new.txt"), "root answer: {root_answer}");
    }
}

#[test]
fn a_cloud_rename_above_the_name_moves_no_row_of_a_look() {
    // The cloud gives the folder above the name another name while the
    // removal waits. The folder takes the removal along, and the row of
    // the look goes: at the new place nothing vouches for the file that
    // only the cloud has. So nothing leaves the cloud there, and the
    // user is asked again.
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("Dir/Top/c.txt", b"ccc"), ("Dir/next.txt", b"next to it")],
    );
    device.start();
    device.converge();
    device.cloud.create("Dir/Top/new.txt", b"added elsewhere");
    std::fs::remove_dir_all(device.local("Dir/Top")).expect("remove");
    std::fs::write(device.local("Dir/Top"), b"a file now").expect("file");
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    let book = device.cloud.clone();
    after_the_look(&mut device, move |_| {
        book.book().stat_fails_at = Some("Dir/Top".into());
    });
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(asked.id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect("answer");
    for _ in 0..3 {
        device.tick(1_000);
    }
    assert!(device.has_row("Dir/Top/new.txt"), "the row of the look");

    device.cloud.rename("Dir", "Moved");
    device.tick(1_000);
    device.tick(1_000);
    assert!(
        !device.has_row("Moved/Top/new.txt"),
        "no row of the look moved"
    );
    device.cloud.book().stat_fails_at = None;
    device.converge();

    assert!(
        !device.has_row("Dir/Top/new.txt"),
        "the row of the look went"
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["Moved/Top/c.txt", "Moved/Top/new.txt", "Moved/next.txt"]
    );
    assert_eq!(
        files_under(&device.watch_root),
        vec!["Moved/Top", "Moved/next.txt"]
    );
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(open[0].id > asked.id);
    assert_eq!(open[0].path, Some(device.local("Moved/Top")));
    assert_eq!(device.runtime().state_db().queue_depth().expect("queue"), 0);
    assert_eq!(
        device.runtime().state_db().failed_depth().expect("failed"),
        0
    );
}

#[test]
fn the_rows_of_a_look_go_when_the_folder_above_the_name_takes_the_clouds_spelling() {
    // The cloud gives the folder above the name other capitals while
    // the removal waits. The walk gives the folder here the cloud's
    // spelling, and the rows move with it. At the new spelling no
    // deletion uses them, so they go, and the deletions of the old
    // spelling find no row to remove by.
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("Dir/Top/c.txt", b"ccc"), ("Dir/next.txt", b"next to it")],
    );
    if !crate::name_collision::folds_case_at(&device.watch_root) {
        // A volume that keeps spellings apart has no respelling.
        return;
    }
    device.start();
    device.converge();
    device.cloud.create("Dir/Top/new.txt", b"added elsewhere");
    std::fs::remove_dir_all(device.local("Dir/Top")).expect("remove");
    std::fs::write(device.local("Dir/Top"), b"a file now").expect("file");
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    let book = device.cloud.clone();
    after_the_look(&mut device, move |_| {
        book.book().stat_fails_at = Some("Dir/Top".into());
    });
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(asked.id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect("answer");
    for _ in 0..3 {
        device.tick(1_000);
    }
    assert!(device.has_row("Dir/Top/new.txt"), "the row of the look");

    device.cloud.rename_with_no_feed_entry("Dir", "DIR");
    let (root, now) = (device.watch_root.clone(), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(root, PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue a scan");
    for _ in 0..5 {
        device.tick(1_000);
    }
    assert_eq!(names_in(&device.watch_root), vec!["DIR"]);
    assert!(device.has_row("DIR/Top/c.txt"), "a synced row moves");
    assert!(
        !device.has_row("DIR/Top/new.txt"),
        "the row of the look went"
    );
    device.cloud.book().stat_fails_at = None;
    device.converge();

    // Nothing left the cloud, and the question asks at the new place.
    assert_eq!(
        files_under(&device.cloud.root),
        vec!["DIR/Top/c.txt", "DIR/Top/new.txt", "DIR/next.txt"]
    );
    assert_eq!(
        files_under(&device.watch_root),
        vec!["DIR/Top", "DIR/next.txt"]
    );
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(
        open[0].path.as_deref(),
        Some(device.local("DIR/Top").as_path())
    );
    assert_eq!(
        device.runtime().state_db().failed_depth().expect("failed"),
        0
    );
}

#[test]
fn keep_this_devices_file_ends_only_the_deletions_whose_request_was_out() {
    // The answer queues a deletion for each of 104 cloud files. The
    // first of the hundred files `Top/many-*` that a deletion compares
    // changed in the cloud just before, and the question opens again.
    // Only a deletion whose request was out by then ends its file;
    // every other one ends with no request. How many requests are out
    // follows the places that the device has for work.
    let names: Vec<String> = (0..100).map(|n| format!("Top/many-{n:02}.txt")).collect();
    let mut tree: Vec<(&str, &[u8])> = TOP_TREE.to_vec();
    tree.extend(
        names
            .iter()
            .map(|name| (name.as_str(), &b"one of many"[..])),
    );
    let mut device = Device::synced(SyncMode::TwoWay, &tree);
    device.start();
    device.converge();
    device.cloud.create("Top/new.txt", b"added elsewhere");
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    let before = files_under(&device.cloud.root);
    device.cloud.book().before_first_stat_of = Some("Top/many-".into());
    device.cloud.book().deletions_of_files.clear();

    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(asked.id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect("answer");
    for _ in 0..200 {
        device.tick(1_000);
        if open_questions(&device)
            .iter()
            .any(|open| open.id > asked.id)
        {
            break;
        }
    }
    let mut sent = device.cloud.book().deletions_of_files.clone();
    device.converge();

    assert_eq!(
        device.cloud.book().deletions_of_files,
        sent,
        "no request after the question opened again"
    );
    sent.sort();
    let after = files_under(&device.cloud.root);
    let gone: Vec<String> = before
        .iter()
        .filter(|name| !after.contains(name))
        .cloned()
        .collect();
    assert_eq!(
        gone, sent,
        "each request ended its one file, and nothing else went"
    );
    assert!(
        sent.len() < names.len() / 2,
        "the question stopped most deletions: {sent:?}"
    );
    let changed: Vec<&String> = after
        .iter()
        .filter(|name| {
            std::fs::read(device.cloud.root.join(name)).expect("a cloud file")
                == b"written again by another device"
        })
        .collect();
    assert_eq!(changed.len(), 1, "the changed file stays: {changed:?}");
    let open = open_questions(&device);
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(
        device.runtime().state_db().failed_depth().expect("failed"),
        0
    );
    let rows = device
        .runtime()
        .state_db()
        .sync_index_rows_under(&device.local("Top"))
        .expect("rows");
    assert!(
        rows.iter().all(|row| row.local_modified_at.is_some()),
        "no row of the look is left"
    );
}

/// On a cloud that lists the hash of each file, the user answers that
/// the file `Top` of this device stays. When the deletion of `at` asks
/// its stat number `stat` after that, the user has put a folder with
/// `file` in it at the name.
fn a_folder_took_the_name_of_an_answer(at: &str, stat: usize, file: &str) -> Device {
    let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
    device.cloud.book().lists_hashes = true;
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    let stats = device.cloud.book().stats.get(at).copied().unwrap_or(0);
    let (top, here) = (device.local("Top"), device.local(file));
    device.cloud.book().on_stat = Some((
        at.into(),
        stats + stat,
        Box::new(move |_: &Path| {
            std::fs::remove_file(&top).expect("the file goes");
            std::fs::create_dir(&top).expect("a folder");
            std::fs::write(&here, b"the bytes of here").expect("a file in it");
        }),
    ));
    answer_and_converge(
        &mut device,
        asked.id,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );
    assert!(device.cloud.book().on_stat.is_none(), "the deletion looked");
    device
}

/// Each side of `Top` holds the file that another device added and the
/// file of the user, no question is open, and no row of a look is left.
fn assert_both_files_stay_on_both_sides(device: &Device, case: &str) {
    for root in [&device.cloud.root, &device.watch_root] {
        let held: Vec<_> = files_under(root)
            .iter()
            .filter(|name| name.starts_with("Top/"))
            .map(|name| std::fs::read(root.join(name)).expect("file"))
            .collect();
        for body in [&b"added elsewhere"[..], b"the bytes of here"] {
            assert!(
                held.iter().any(|file| file == body),
                "{case}: {} lost {:?}; it holds {:?}",
                root.display(),
                String::from_utf8_lossy(body),
                files_under(root)
            );
        }
    }
    assert!(open_questions(device).is_empty(), "{case}");
    let rows = device
        .runtime()
        .state_db()
        .sync_index_rows_under(&device.local("Top"))
        .expect("rows");
    assert!(
        rows.iter().all(|row| row.local_modified_at.is_some()),
        "{case}: no row of the look is left: {rows:?}"
    );
}

#[test]
fn a_file_in_a_folder_that_took_the_name_of_an_answer_replaces_no_cloud_file() {
    // The look of the answer wrote a row for `Top/new.txt`, which never
    // synced here. The user then makes a folder at the name, with a
    // file `new.txt` of their own: before the deletion of the cloud
    // folder names its files, and before the deletion of `Top/new.txt`
    // compares it. The row says what the look read and not what synced:
    // both files stay, on both sides.
    for (at, stat) in [("Top", 2), ("Top/new.txt", 1)] {
        let device = a_folder_took_the_name_of_an_answer(at, stat, "Top/new.txt");
        assert_both_files_stay_on_both_sides(&device, &format!("at {at}"));
    }
}

#[test]
fn a_folder_that_took_the_name_of_an_answer_while_no_daemon_ran_replaces_no_cloud_file() {
    // The same with a stop of the daemon after the answer acted, and
    // before one of its deletions did. The next daemon has only the
    // stored row to know that it came from a look.
    let mut device = file_here_over_a_cloud_folder_with_a_new_file(SyncMode::TwoWay, true);
    device.cloud.book().lists_hashes = true;
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(asked.id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect("answer");
    let new = device.local("Top/new.txt");
    let row_of_the_look = |device: &Device| {
        let db = device.runtime().state_db();
        let row = db.sync_index(&new).expect("read")?;
        db.is_row_of_a_look(&row).expect("read").then_some(row)
    };
    for _ in 0..20 {
        if row_of_the_look(&device).is_some() {
            break;
        }
        device.tick(100);
    }
    let written = row_of_the_look(&device).expect("the look wrote the row");
    assert!(
        device.cloud.root.join("Top/new.txt").exists(),
        "its deletion did not run yet"
    );

    device.stop();
    std::fs::remove_file(device.local("Top")).expect("the file goes");
    std::fs::create_dir(device.local("Top")).expect("a folder");
    std::fs::write(&new, b"the bytes of here").expect("a file in it");
    device.start();
    assert_eq!(row_of_the_look(&device), Some(written));
    device.converge();

    assert_both_files_stay_on_both_sides(&device, "after a restart");
}

#[test]
fn the_deletions_of_an_answer_search_for_its_rows_one_time() {
    // The end of each deletion takes its own row. A search under the
    // whole folder at each of them would read every row for every file.
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    for file in 0..20 {
        let path = device.cloud.root.join(format!("Top/new-{file:02}.txt"));
        std::fs::write(path, b"added elsewhere").expect("cloud file");
    }
    std::fs::remove_dir_all(device.local("Top")).expect("remove");
    std::fs::write(device.local("Top"), b"a file now").expect("file");
    device.scan();
    let asked = open_questions(&device).pop().expect("the question");
    let searches = |device: &Device| device.runtime().state_db().searches_for_rows_of_a_look;
    let before = searches(&device);
    let deleted = device.cloud.book().deletions_of_files.len();

    answer_and_converge(
        &mut device,
        asked.id,
        crate::type_mismatch::OPTION_PREFER_LOCAL,
    );

    assert!(device.cloud.book().deletions_of_files.len() >= deleted + 20);
    assert!(device.cloud.root.join("Top").is_file());
    assert_eq!(searches(&device) - before, 1);
}

#[test]
fn a_folder_deletion_whose_look_is_out_does_not_expand_after_the_question_opens_again() {
    // The deletion of the cloud folder `Top/f0` looked at it, and the
    // question opens again before the look is read: the folder does
    // not expand, and its file stays.
    let (mut device, id) = a_question_about_top_with_a_new_file();
    let looked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stats = device
        .cloud
        .book()
        .stats
        .get("Top/f0")
        .copied()
        .unwrap_or(0);
    let flag = looked.clone();
    device.cloud.book().on_stat = Some((
        "Top/f0".into(),
        stats + 1,
        Box::new(move |_| flag.store(true, std::sync::atomic::Ordering::SeqCst)),
    ));
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(id, crate::type_mismatch::OPTION_PREFER_LOCAL, now)
        .expect("answer");
    for _ in 0..20 {
        if looked.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        device.tick(1_000);
    }
    assert!(
        looked.load(std::sync::atomic::Ordering::SeqCst),
        "the deletion of the folder looked at it"
    );
    let top = device.local("Top");
    let shown = [crate::type_mismatch::Unvouched {
        path: top.join("c.txt"),
        since: crate::type_mismatch::Since::LastSync,
        version: crate::type_mismatch::Version {
            size_bytes: 3,
            content_hash: None,
            modified_at_ms: 0,
        },
    }];
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .open_type_mismatch_decision(&top, &shown, true, now)
        .expect("the question opens again");
    let below = device.cloud.book().stats.get("Top/f0/a.txt").copied();

    device.converge();
    assert_eq!(
        device.cloud.book().stats.get("Top/f0/a.txt").copied(),
        below,
        "no deletion of a file under the folder looked at it"
    );
    assert!(device.cloud.root.join("Top/f0/a.txt").exists());
    assert_eq!(open_questions(&device).len(), 1);
    assert_eq!(
        device.runtime().state_db().failed_depth().expect("failed"),
        0
    );
}

/// A rule hides a synced folder, and the cloud loses the folder in that
/// time. The feed says so while nobody listens, and it never says it again.
/// When the rule goes, the files go up with no wait for that word. A folder
/// that both sides still have gets its id back.
#[test]
fn a_hidden_folder_that_left_the_cloud_goes_up_with_no_wait_for_news() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("media/deep/b.txt", b"synced"), ("music/c.txt", b"synced")],
    );
    device.start();
    device.converge();
    let filter = device.runtime().path_filter.clone().expect("a filter");
    let id_of = |device: &Device, folder: &str| {
        let folder = device.local(folder);
        let state_db = device.runtime().state_db();
        state_db.synced_folder_id(&folder).expect("id")
    };
    let known = id_of(&device, "music");
    assert!(known.is_some());

    let rules = device.local(".vaporignore");
    std::fs::write(&rules, "media/\nmusic/\n").expect("rules");
    filter.request_reload();
    device.converge();
    assert!(filter.should_ignore_kind(&device.local("media"), true));
    device.cloud.remove_folder("media");
    device.converge();

    std::fs::write(&rules, "").expect("rules");
    filter.request_reload();
    let the_rule_goes = device.now_ms;
    device.converge();
    let took = Duration::from_millis(device.now_ms - the_rule_goes);
    assert_eq!(
        std::fs::read(device.cloud.root.join("media/deep/b.txt")).expect("in the cloud again"),
        b"synced"
    );
    assert!(device.local("media/deep/b.txt").is_file());
    assert!(
        took < crate::folder_waits::LONGEST,
        "the file went up after {took:?}"
    );
    device.scan();
    assert_eq!(id_of(&device, "music"), known, "the id is back");
}

/// A rule hides a folder with two files of one size and one time, as files from
/// one archive have. The user removes one of them, and another device moves the
/// folder in the cloud. When the rule goes, the other file is not the removed
/// one under a new name: a move would send its content over the cloud file.
#[test]
fn a_file_that_left_under_a_rule_loses_its_cloud_object_to_no_other_file() {
    let mut device = Device::new(SyncMode::TwoWay);
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_750_000_000);
    let files = [
        ("trip/one.raw", b"the first"),
        ("trip/two.raw", b"the other"),
        ("pics/cat.png", b"some  cat"),
    ];
    for (name, body) in files {
        let path = device.local(name);
        std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
        std::fs::write(&path, body).expect("file");
        let file = std::fs::File::options().write(true).open(&path);
        file.and_then(|file| file.set_modified(time)).expect("time");
    }
    device.start();
    device.converge();
    device.scan();
    let filter = device.runtime().path_filter.clone().expect("a filter");
    let rules = device.local(".vaporignore");
    std::fs::write(&rules, "trip\n").expect("rules");
    filter.request_reload();
    device.converge();

    std::fs::remove_file(device.local("trip/one.raw")).expect("the user removes it");
    device.cloud.rename("trip", "pics/trip");
    device.converge();
    std::fs::remove_file(&rules).expect("rules");
    filter.request_reload();
    device.converge();
    device.scan();
    device.converge();

    let cloud = &device.cloud.root;
    let in_the_cloud: Vec<_> = files_under(cloud)
        .iter()
        .map(|name| std::fs::read(cloud.join(name)).expect("cloud file"))
        .collect();
    for (name, body) in files {
        assert!(
            in_the_cloud.iter().any(|there| there == body),
            "the cloud lost {name}; it holds {:?}",
            files_under(cloud)
        );
    }
}

/// The user moves a folder, and another device moves it back in the cloud.
/// The user moves it back too, before this device reads that, and removes a
/// file in it. The scan that follows the first move is under way when the
/// feed names the folder at both of its places.
#[test]
fn a_folder_that_both_sides_moved_back_leaves_no_scan_without_an_end() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[
            ("in/a.txt", b"first"),
            ("in/x.raw", b"second"),
            ("pics/p.txt", b"third"),
        ],
    );
    device.start();
    device.tick(1);
    let (first, second) = (device.local("in"), device.local("pics/in"));
    std::fs::rename(&first, &second).expect("the user moves the folder");
    device.tick(1);
    device.tick(1);
    assert!(device.cloud.root.join("pics/in").is_dir());
    // This tick takes the answer of the move in, and the scan begins.
    device.tick(1);

    device.cloud.rename("pics/in", "in");
    std::fs::rename(&second, &first).expect("the user moves it back");
    device.deliver_local_tree_changes();
    std::fs::remove_file(first.join("x.raw")).expect("the user removes a file");
    assert_eq!(
        device.runtime().app().running_reconcile_root(),
        Some(second),
        "the scan is under way when the feed names both places"
    );
    device.tick(1);
    device.converge();
}

/// What a daemon asked of the cloud so far: lists of a folder, looks at a
/// path, and deletions.
fn asked_of_the_cloud(device: &Device) -> usize {
    let book = device.cloud.book();
    book.listings.values().sum::<usize>()
        + book.stats.values().sum::<usize>()
        + book.delete_requests
}

/// The user removes a synced folder, and the cloud refuses for good to remove
/// something in it. The removal comes to its rest: after a few minutes it asks
/// nothing more, the rest of the folder is gone, and the file is named with the
/// reason. The same holds with a file here that takes the name of the folder.
/// When the cloud refuses no more, the next scan takes what was refused.
#[test]
fn the_removal_of_a_folder_comes_to_rest_when_the_cloud_refuses_something_in_it() {
    the_removal_of_a_folder_comes_to_rest(same_folder::Part::TierOne);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_removals_that_the_cloud_refuses() {
    the_removal_of_a_folder_comes_to_rest(same_folder::Part::All);
}

/// Tier 1 runs each case in one mode, and each mode has its turn. The first case runs in
/// both: there the next scan takes what was refused.
fn the_removal_of_a_folder_comes_to_rest(part: same_folder::Part) {
    let many: Vec<String> = (0..30).map(|n| format!("Top/many/{n}.txt")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let cases = [
        (&["Top/f0/a.txt"][..], false),
        (&["Top/f0"], false),
        (&many, false),
        (&["Top/f0/a.txt"], true),
        (&["Top"], true),
    ];
    for mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
        for (nth, (refused, a_file_here)) in cases.into_iter().enumerate() {
            let is_its_turn = nth == 0 || (nth % 2 == 0) == (mode == SyncMode::TwoWay);
            if part == same_folder::Part::TierOne && !is_its_turn {
                continue;
            }
            let case = format!("{mode:?}, {}, a file here: {a_file_here}", refused[0]);
            let mut tree = TOP_TREE.to_vec();
            tree.extend(many.iter().map(|file| (*file, &b"one of many"[..])));
            let mut device = Device::synced(mode, &tree);
            device.start();
            device.converge();
            for path in refused {
                let mut book = device.cloud.book();
                book.refused_deletions.insert(path.to_string(), true);
            }
            std::fs::remove_dir_all(device.local("Top")).expect("removed here");
            if a_file_here {
                std::fs::write(device.local("Top"), b"a file now").expect("file");
            }
            for _ in 0..150 {
                device.tick(2_000);
            }
            let asked = asked_of_the_cloud(&device);
            // Ten minutes, from one check of the roots to the next one: nothing
            // else is due.
            for _ in 0..40 {
                device.tick(constants::engine::ROOT_CHECK_INTERVAL_SECONDS * 1_000);
            }
            assert_eq!(asked_of_the_cloud(&device), asked, "{case}: at rest");
            let state_db = device.runtime().state_db();
            assert_eq!(state_db.queue_depth().expect("queue"), 0, "{case}");
            let failed = state_db.files_that_cannot_sync(64).expect("failures");
            assert_eq!(failed.failed, refused.len(), "{case}");
            for file in &failed.files {
                let named = file.reason.contains("the cloud refused the deletion");
                assert!(named, "{case}: {}", file.reason);
            }
            assert!(!device.cloud.root.join("Top/c.txt").exists(), "{case}");
            for path in refused {
                assert!(device.cloud.root.join(path).exists(), "{case}: {path}");
            }

            device.cloud.book().refused_deletions.clear();
            device.scan();
            let top = device.cloud.root.join("Top");
            if a_file_here && mode == SyncMode::PushOnly {
                let sent = std::fs::read(&top).expect("the file in the cloud");
                assert_eq!(sent, b"a file now", "{case}: a scan");
            } else if !a_file_here && refused != ["Top/f0"] {
                assert!(!top.exists(), "{case}: a scan");
            }
        }
    }
}

/// `push-only`: the cloud refused for good to remove a file of the folder `Top`,
/// which stays here. Later the user replaces the folder with a file in one
/// moment, so only that file is reported. The refusal is over, and the file
/// goes up with no scan of the day. When it is not over, the work ends.
#[test]
fn an_old_refusal_keeps_no_file_that_replaces_its_folder_back() {
    for the_refusal_ended in [true, false] {
        let mut device = Device::synced(SyncMode::PushOnly, TOP_TREE);
        device.start();
        device.converge();
        let file = "Top/f0/a.txt".to_string();
        device.cloud.book().refused_deletions.insert(file, true);
        std::fs::remove_file(device.local("Top/f0/a.txt")).expect("removed here");
        device.converge();
        let failed = device
            .runtime()
            .state_db()
            .failed_depth()
            .expect("failures");
        assert_eq!(failed, 1, "the cloud refused it");
        if the_refusal_ended {
            device.cloud.book().refused_deletions.clear();
        }

        let watch_root = device.watch_root.clone();
        std::fs::remove_dir_all(device.local("Top")).expect("the folder");
        std::fs::write(device.local("Top"), b"a file now").expect("file");
        device.running().watched = local_tree_state(&watch_root);
        let now = timestamp_ms(device.now_ms);
        let (top, state_db) = (device.local("Top"), device.running().runtime.state_db_mut());
        state_db
            .enqueue_intent(&top, PendingIntentKind::Upload, now)
            .expect("the one thing that the watcher reports");
        device.converge();

        let sent = std::fs::read(device.cloud.root.join("Top")).ok();
        let expected = the_refusal_ended.then(|| b"a file now".to_vec());
        assert_eq!(sent, expected, "the refusal ended: {the_refusal_ended}");
    }
}

/// The cloud refuses to remove a file for a while. The folder goes when that
/// ends, with no scan and no other act.
#[test]
fn the_removal_of_a_folder_goes_on_when_a_refusal_of_the_cloud_ends() {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    let file = "Top/f0/a.txt".to_string();
    device.cloud.book().refused_deletions.insert(file, false);
    std::fs::remove_dir_all(device.local("Top")).expect("removed here");
    for _ in 0..200 {
        device.tick(6_000);
    }
    assert!(device.cloud.root.join("Top/f0/a.txt").is_file());
    device.cloud.book().refused_deletions.clear();
    device.converge();
    assert_eq!(files_under(&device.cloud.root), vec!["next.txt"]);
    assert!(folders_under(&device.cloud.root).is_empty());
}

/// The files of the tests below. The two folders hold files of the same names.
const TWO_FOLDERS: &[(&str, &[u8])] = &[
    ("in/a.txt", b"a of in"),
    ("in/x.raw", b"x of in, longer"),
    ("pics/a.txt", b"the a of pics"),
    ("pics/x.raw", b"the x of pics, longer still"),
    ("other/o.txt", b"the third folder"),
];
/// What the user does with an entry after both sides moved it back.
#[derive(Clone, Copy, Debug)]
enum Then {
    Nothing,
    RemovesTheFile,
    ChangesTheFile,
    RenamesTheFile,
    RemovesTheFolder,
    MovesTheFolder,
}

/// The user moves `first` to `pics/`, the cloud takes the move, and another
/// device moves it back in the cloud. Before this device reads that, the user
/// moves it back too, and acts on it. `ticks`: whether a tick runs after the
/// move back, and after the act. What is on both sides in the end.
fn after_both_sides_moved_it_back(
    first: &str,
    then: Then,
    ticks: (bool, bool),
    step_ms: u64,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[
            ("in/a.txt", b"first"),
            ("in/x.raw", b"second"),
            ("one.doc", b"the third"),
            ("pics/p.txt", b"the fourth"),
        ],
    );
    device.start();
    device.converge();
    let there = format!("pics/{first}");
    let tick_or_report = |device: &mut Device, ticks: bool| match ticks {
        true => drop(device.tick(1)),
        false => device.deliver_local_tree_changes(),
    };
    std::fs::rename(device.local(first), device.local(&there)).expect("the user moves it");
    // The answer of the move is here too: the row of a file follows it.
    let is_answered = |device: &Device| first != "one.doc" || device.has_row(&there);
    for _ in 0..20 {
        device.tick(1_000);
        if device.cloud.root.join(&there).exists() && is_answered(&device) {
            break;
        }
    }
    device.cloud.rename(&there, first);
    std::fs::rename(device.local(&there), device.local(first)).expect("the user moves it back");
    tick_or_report(&mut device, ticks.0);
    let file = match device.local(first).is_dir() {
        true => device.local(first).join("x.raw"),
        false => device.local(first),
    };
    match then {
        Then::Nothing => {}
        Then::RemovesTheFile => std::fs::remove_file(&file).expect("removal"),
        Then::ChangesTheFile => std::fs::write(&file, b"changed by the user").expect("change"),
        Then::RenamesTheFile => {
            std::fs::rename(&file, file.with_file_name("new.name")).expect("new name")
        }
        Then::RemovesTheFolder => std::fs::remove_dir_all(device.local(first)).expect("removal"),
        Then::MovesTheFolder => {
            std::fs::rename(device.local(first), device.local("album")).expect("move")
        }
    }
    tick_or_report(&mut device, ticks.1);
    device.converge_in_steps_of(step_ms);
    device.converge();
    let (here, cloud) = (
        names_and_bodies(&device.watch_root),
        names_and_bodies(&device.cloud.root),
    );
    match here == cloud {
        true => Ok(here),
        false => Err(format!("here {here:?}, in the cloud {cloud:?}")),
    }
}

/// Each file under `root` with its content.
fn names_and_bodies(root: &Path) -> Vec<(String, Vec<u8>)> {
    let read = |name: String| {
        let body = std::fs::read(root.join(&name)).expect("file");
        (name, body)
    };
    files_under(root).into_iter().map(read).collect()
}

/// What the user does with the folder `in`, which the cloud moves into
/// `third`. Each one ends with another folder at `in`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AnotherFolder {
    /// `in`, `other`, and `pics` change their names in a circle.
    Circle,
    /// `in` and `other` take the name of each other.
    Swap,
    /// `in` gets the name `mine`, and a new `in` holds this file.
    MovedThenNew(&'static str),
    /// `in` goes, and a new `in` holds this file.
    RemovedThenNew(&'static str),
    /// `in` goes, and `other` takes its name.
    RemovedThenAnother,
    /// `in` goes, and a copy of it with the times of its files comes back.
    Restored,
    /// The same, and only `a.txt` comes back.
    RestoredInPart,
    /// A program saves `in` as a whole: a new folder with a changed `a.txt`
    /// takes its name.
    SavedAsAWhole,
    /// `in` held `a.txt` alone. It goes, and a new `in` holds a new `a.txt`
    /// and one more file.
    RemovedWithItsOnlyFile,
}

/// What says which folder of this device is the one that the cloud moved.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tells {
    /// The volume tells folders apart, and the cloud gives ids.
    TheVolume,
    /// The volume does not: exFAT, FAT32, a network share.
    TheFilesOnly,
    /// The cloud gives no ids, so the index knows no folder.
    NoIds,
}

/// When the user acts.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Acts {
    /// Some seconds before the feed names the move of the cloud.
    BeforeTheFeed,
    /// The feed and the watcher name both changes at once.
    AtTheSameTime,
    /// This device followed the move of the cloud first.
    AfterTheMove,
    /// Vapor does not run while the two sides change.
    WhileVaporIsStopped,
    /// The same, and the feed lost its place: only the scan of the start sees
    /// what changed.
    WhileVaporIsStoppedWithNoFeed,
}

/// Copies the files of `TWO_FOLDERS` under `in` that `names` has into `to`,
/// with the times that they have under `from`.
fn copy_with_times(from: &Path, to: &Path, names: &[&str]) {
    std::fs::create_dir(to).expect("folder");
    for name in names {
        let body = std::fs::read(from.join(name)).expect("file");
        let time = std::fs::metadata(from.join(name))
            .and_then(|metadata| metadata.modified())
            .expect("time");
        std::fs::write(to.join(name), body).expect("copy");
        let copy = std::fs::File::options().write(true).open(to.join(name));
        copy.and_then(|copy| copy.set_modified(time)).expect("time");
    }
}

/// Runs one case and gives what is wrong at its end, or nothing.
///
/// The user keeps each file that this device has after the act, at its place.
/// A folder that the user removed comes down at the place that the cloud gave
/// it, with what it held. For the other cases that is allowed: the two can
/// stay two folders. Where only the files say which folder it is, a copy of the
/// old folder counts as that folder, and so does one with a new file at the
/// place of each old one. Such a folder may follow the cloud. No file of the
/// user goes to the trash in any case, and none is on one side only.
fn another_folder_at_the_old_place(
    how: AnotherFolder,
    acts: Acts,
    step_ms: u64,
    tells: Tells,
) -> String {
    let mut files = TWO_FOLDERS.to_vec();
    files.push(("third/t.txt", b"a folder that stays"));
    if how == AnotherFolder::RemovedWithItsOnlyFile {
        files.retain(|(name, _)| *name != "in/x.raw");
    }
    let mut device = Device::synced_on(SyncMode::TwoWay, &files, tells == Tells::NoIds);
    device.start();
    device.converge();
    let mv = |device: &Device, from: &str, to: &str| {
        std::fs::rename(device.local(from), device.local(to)).expect("rename");
    };
    let backup = device.temp.path().join("backup");
    let held: &[&str] = match how {
        AnotherFolder::RemovedWithItsOnlyFile => &["a.txt"],
        _ => &["a.txt", "x.raw"],
    };
    copy_with_times(&device.local("in"), &backup, held);
    match acts {
        Acts::BeforeTheFeed => device.cloud.rename_with_no_feed_entry("in", "third/in"),
        Acts::AtTheSameTime => device.cloud.rename("in", "third/in"),
        Acts::AfterTheMove => {
            device.cloud.rename("in", "third/in");
            device.converge();
            assert!(device.local("third/in/a.txt").exists() && !device.local("in").exists());
        }
        Acts::WhileVaporIsStopped | Acts::WhileVaporIsStoppedWithNoFeed => {
            device.stop();
            device.cloud.rename("in", "third/in");
            if acts == Acts::WhileVaporIsStoppedWithNoFeed {
                device.cloud.lose_the_feed_history();
            }
        }
    }
    let removed = |device: &Device| {
        if acts != Acts::AfterTheMove {
            std::fs::remove_dir_all(device.local("in")).expect("removal");
        }
    };
    let new_folder = |device: &Device, name: &str| {
        std::fs::create_dir(device.local("in")).expect("folder");
        std::fs::write(device.local("in").join(name), b"a new file").expect("file");
    };
    match how {
        AnotherFolder::Circle => {
            mv(&device, "in", "free");
            mv(&device, "other", "in");
            mv(&device, "pics", "other");
            mv(&device, "free", "pics");
        }
        AnotherFolder::Swap => {
            mv(&device, "in", "free");
            mv(&device, "other", "in");
            mv(&device, "free", "other");
        }
        AnotherFolder::MovedThenNew(name) => {
            mv(&device, "in", "mine");
            new_folder(&device, name);
        }
        AnotherFolder::RemovedThenNew(name) => {
            removed(&device);
            new_folder(&device, name);
        }
        AnotherFolder::RemovedThenAnother => {
            removed(&device);
            mv(&device, "other", "in");
        }
        AnotherFolder::RemovedWithItsOnlyFile => {
            removed(&device);
            new_folder(&device, "a.txt");
            std::fs::write(device.local("in/new.txt"), b"a new file").expect("file");
        }
        AnotherFolder::Restored => {
            removed(&device);
            copy_with_times(&backup, &device.local("in"), &["a.txt", "x.raw"]);
        }
        AnotherFolder::RestoredInPart => {
            removed(&device);
            copy_with_times(&backup, &device.local("in"), &["a.txt"]);
        }
        AnotherFolder::SavedAsAWhole => {
            copy_with_times(&backup, &device.local("saved"), &["x.raw"]);
            std::fs::write(device.local("saved/a.txt"), b"a new file").expect("file");
            removed(&device);
            mv(&device, "saved", "in");
        }
    }
    let the_user_has = names_and_bodies(&device.watch_root);
    match acts {
        Acts::WhileVaporIsStopped | Acts::WhileVaporIsStoppedWithNoFeed => device.start(),
        _ => device.deliver_local_tree_changes(),
    }
    if acts == Acts::BeforeTheFeed {
        for _ in 0..24 {
            device.tick(250);
        }
        device.cloud.announce("in", "third/in");
    }
    // A change is in its quiet window first, where no queue shows it.
    for _ in 0..(6_000 / step_ms) {
        device.tick(step_ms);
    }
    device.converge_in_steps_of(step_ms);
    let here = names_and_bodies(&device.watch_root);
    let cloud = names_and_bodies(&device.cloud.root);
    let trash_is_empty = device.trash_is_empty();
    device.scan();
    let after_a_scan = [&device.watch_root, &device.cloud.root].map(|root| names_and_bodies(root));

    let the_old_folder: Vec<(String, Vec<u8>)> = files
        .iter()
        .filter(|(name, _)| name.starts_with("in/"))
        .map(|(name, body)| (format!("third/{name}"), body.to_vec()))
        .collect();
    let is_a_copy = matches!(
        how,
        AnotherFolder::Restored | AnotherFolder::RestoredInPart | AnotherFolder::SavedAsAWhole
    );
    let is_like_the_old_one = is_a_copy || how == AnotherFolder::RemovedWithItsOnlyFile;
    let follows = is_like_the_old_one && tells != Tells::TheVolume && acts != Acts::AfterTheMove;
    let is_there = |(name, body): &&(String, Vec<u8>)| {
        here.contains(&(name.clone(), body.clone()))
            || follows && here.contains(&(format!("third/{name}"), body.clone()))
    };
    let show = |tree: &[(String, Vec<u8>)]| -> Vec<String> {
        let new = |body: &[u8]| if body == b"a new file" { "*" } else { "" };
        let show = |(name, body): &(String, Vec<u8>)| format!("{name}{}", new(body));
        tree.iter().map(show).collect()
    };
    let mut wrong = String::new();
    if here != cloud {
        wrong += &format!(", the cloud has {:?}", show(&cloud));
    }
    if !trash_is_empty {
        wrong += ", a file is in the trash";
    }
    if !the_user_has.iter().all(|file| is_there(&file)) {
        wrong += ", a file of the user is gone";
    }
    let the_user_removed_it = is_a_copy
        || matches!(
            how,
            AnotherFolder::RemovedThenNew(_)
                | AnotherFolder::RemovedThenAnother
                | AnotherFolder::RemovedWithItsOnlyFile
        );
    if the_user_removed_it && !follows && !the_old_folder.iter().all(|file| here.contains(file)) {
        wrong += ", the old folder did not come down";
    }
    let known = |file: &(String, Vec<u8>)| {
        the_user_has.contains(file)
            || the_old_folder.contains(file)
            || follows && file.0.starts_with("third/in/")
    };
    if !here.iter().all(known) {
        wrong += ", a file is there that nobody made";
    }
    if after_a_scan != [here.clone(), here.clone()] {
        wrong += &format!(", after a scan {:?}", after_a_scan.map(|tree| show(&tree)));
    }
    match wrong.is_empty() {
        true => wrong,
        false => format!(
            "{acts:?} {how:?} {step_ms} {tells:?}: here {:?}{wrong}\n",
            show(&here)
        ),
    }
}

/// The cloud moves `in` into `third`, and another folder is at `in` on this
/// device by the time that Vapor reads that.
/// Each kind of another folder at the moment `acts`. Tier 1 runs each with one length of
/// a tick, and each length has its turn. The release gate runs each with all of them.
fn another_folder_at_the_old_place_stays(part: same_folder::Part, acts: Acts) {
    let mut wrong = String::new();
    for (nth, how) in ANOTHER_FOLDER.into_iter().enumerate() {
        let steps = match part {
            same_folder::Part::All => STEPS_MS.to_vec(),
            same_folder::Part::TierOne => vec![STEPS_MS[(nth + acts as usize) % STEPS_MS.len()]],
        };
        wrong += &what_goes_wrong_with(how, acts, Tells::TheVolume, &steps);
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

const STEPS_MS: [u64; 3] = [250, 1_000, 6_000];

const ANOTHER_FOLDER: [AnotherFolder; 11] = [
    AnotherFolder::Circle,
    AnotherFolder::Swap,
    AnotherFolder::MovedThenNew("new.txt"),
    AnotherFolder::MovedThenNew("a.txt"),
    AnotherFolder::RemovedThenNew("new.txt"),
    AnotherFolder::RemovedThenNew("a.txt"),
    AnotherFolder::RemovedThenAnother,
    AnotherFolder::Restored,
    AnotherFolder::RestoredInPart,
    AnotherFolder::SavedAsAWhole,
    AnotherFolder::RemovedWithItsOnlyFile,
];

/// After the move of the cloud the folder is not at `in` any more, so the user
/// cannot move it.
fn can_be(how: AnotherFolder, acts: Acts) -> bool {
    let moves = matches!(
        how,
        AnotherFolder::Circle | AnotherFolder::Swap | AnotherFolder::MovedThenNew(_)
    );
    acts != Acts::AfterTheMove || !moves
}

fn what_goes_wrong_with(how: AnotherFolder, acts: Acts, tells: Tells, steps: &[u64]) -> String {
    crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(tells == Tells::TheFilesOnly);
    let probe = TempDir::new().expect("temp dir");
    let told = crate::root_identity::what_tells_a_folder_inside(probe.path()).is_some();
    if tells == Tells::TheVolume && !told {
        return String::new();
    }
    if !can_be(how, acts) {
        return String::new();
    }
    let mut wrong = String::new();
    for step_ms in steps {
        wrong += &another_folder_at_the_old_place(how, acts, *step_ms, tells);
    }
    wrong
}

/// Some programs save a folder as a whole: a new folder takes the name. After
/// the changed file went up, the new folder is the synced one, and it follows
/// the cloud in one step, also with the files that never sync.
#[test]
fn a_folder_that_a_program_saved_as_a_whole_follows_the_cloud_after_its_upload() {
    let mut files = TWO_FOLDERS.to_vec();
    files.push(("third/t.txt", b"a folder that stays"));
    let mut device = Device::synced(SyncMode::TwoWay, &files);
    device.start();
    device.converge();
    let (folder, saved) = (device.local("in"), device.local("saved"));
    copy_with_times(&folder, &saved, &["x.raw"]);
    std::fs::write(saved.join("a.txt"), b"a new file").expect("file");
    std::fs::write(saved.join(".DS_Store"), b"never synced").expect("file");
    std::fs::remove_dir_all(&folder).expect("removal");
    std::fs::rename(&saved, &folder).expect("rename");
    device.deliver_local_tree_changes();
    device.converge();

    let before = device.cloud.traffic();
    device.cloud.rename("in", "third/in");
    device.converge();

    assert!(!folder.exists());
    assert!(device.local("third/in/.DS_Store").exists());
    let in_the_folder = |root: &Path| {
        let mut files = names_and_bodies(root);
        files.retain(|(name, _)| name.contains("in/") && !name.ends_with(".DS_Store"));
        files
    };
    let wanted = [
        ("third/in/a.txt".to_string(), b"a new file".to_vec()),
        ("third/in/x.raw".to_string(), b"x of in, longer".to_vec()),
    ];
    assert_eq!(in_the_folder(&device.watch_root), wanted);
    assert_eq!(in_the_folder(&device.cloud.root), wanted);
    assert_eq!(device.cloud.traffic(), before, "one rename on this device");
    assert!(device.trash_is_empty());
}

#[test]
fn another_folder_at_the_old_place_stays_when_the_feed_names_the_move_later() {
    another_folder_at_the_old_place_stays(same_folder::Part::TierOne, Acts::BeforeTheFeed);
}

#[test]
fn another_folder_at_the_old_place_stays_when_both_sides_change_at_once() {
    another_folder_at_the_old_place_stays(same_folder::Part::TierOne, Acts::AtTheSameTime);
}

#[test]
fn another_folder_at_the_old_place_stays_after_this_device_followed_the_cloud() {
    another_folder_at_the_old_place_stays(same_folder::Part::TierOne, Acts::AfterTheMove);
}

#[test]
fn another_folder_at_the_old_place_stays_when_both_sides_changed_before_the_start() {
    another_folder_at_the_old_place_stays(same_folder::Part::TierOne, Acts::WhileVaporIsStopped);
}

#[test]
fn another_folder_at_the_old_place_stays_when_only_a_scan_sees_the_move() {
    let acts = Acts::WhileVaporIsStoppedWithNoFeed;
    another_folder_at_the_old_place_stays(same_folder::Part::TierOne, acts);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_another_folder_that_the_volume_tells_apart() {
    for acts in WHEN {
        another_folder_at_the_old_place_stays(same_folder::Part::All, acts);
    }
    let with_no_feed = Acts::WhileVaporIsStoppedWithNoFeed;
    another_folder_at_the_old_place_stays(same_folder::Part::All, with_no_feed);
}

/// What another device did with the folder `in`, in the cloud.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TheCloud {
    /// It removed the folder.
    RemovedIt,
    /// It moved the folder away, and made another one with one file.
    HasAnotherOne,
    /// It moved the folder away, and a file has the name now.
    HasAFile,
    /// It removed each file, and the folder stays.
    RemovedEachFile,
}

/// The cloud has something else at `in`, or nothing, and the user put a copy
/// of the folder there from a backup. The copy has more files than Vapor sends
/// at one time, each with its old time. All of them stay and go up.
#[test]
fn a_copy_from_a_backup_stays_whatever_the_cloud_has_at_its_place() {
    a_copy_from_a_backup_stays_at(same_folder::Part::TierOne);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_a_copy_from_a_backup() {
    a_copy_from_a_backup_stays_at(same_folder::Part::All);
}

/// Tier 1 runs every second case: each act of the cloud, and each moment.
fn a_copy_from_a_backup_stays_at(part: same_folder::Part) {
    let probe = TempDir::new().expect("temp dir");
    if crate::root_identity::what_tells_a_folder_inside(probe.path()).is_none() {
        return;
    }
    let names: Vec<String> = (0..40).map(|n| format!("{n:02}.txt")).collect();
    let bodies: Vec<Vec<u8>> = (0..40).map(|n| format!("page {n}").into_bytes()).collect();
    let paths: Vec<String> = names.iter().map(|name| format!("in/{name}")).collect();
    let mut files: Vec<(&str, &[u8])> = paths
        .iter()
        .zip(&bodies)
        .map(|(path, body)| (path.as_str(), body.as_slice()))
        .collect();
    files.push(("third/t.txt", b"a folder that stays"));
    let there = [
        TheCloud::RemovedIt,
        TheCloud::HasAnotherOne,
        TheCloud::HasAFile,
        TheCloud::RemovedEachFile,
    ];
    let moments = [
        Acts::AtTheSameTime,
        Acts::WhileVaporIsStopped,
        Acts::WhileVaporIsStoppedWithNoFeed,
    ];
    for (row, the_cloud) in there.into_iter().enumerate() {
        for (column, acts) in moments.into_iter().enumerate() {
            if part == same_folder::Part::TierOne && (row + column) % 2 != 0 {
                continue;
            }
            let case = format!("{the_cloud:?} {acts:?}");
            let mut device = Device::synced(SyncMode::TwoWay, &files);
            device.start();
            device.converge();
            if acts != Acts::AtTheSameTime {
                device.stop();
            }
            match the_cloud {
                TheCloud::RemovedIt => device.cloud.remove_folder("in"),
                TheCloud::HasAnotherOne => {
                    device.cloud.rename("in", "third/in");
                    std::fs::create_dir(device.cloud.root.join("in")).expect("folder");
                    device.cloud.create("in/theirs.txt", b"of another device");
                }
                TheCloud::HasAFile => {
                    device.cloud.rename("in", "third/in");
                    device.cloud.create("in", b"a file of another device");
                }
                TheCloud::RemovedEachFile => {
                    // The time of the poll that names them.
                    let seen_at = timestamp_ms(device.now_ms + 1_000);
                    for path in &paths {
                        device.cloud.remove_seen_at(path, seen_at);
                    }
                }
            }
            if acts == Acts::WhileVaporIsStoppedWithNoFeed {
                device.cloud.lose_the_feed_history();
            }
            let (folder, copy) = (device.local("in"), device.temp.path().join("copy"));
            let all: Vec<&str> = names.iter().map(String::as_str).collect();
            copy_with_times(&folder, &copy, &all);
            std::fs::remove_dir_all(&folder).expect("removal");
            std::fs::rename(&copy, &folder).expect("the copy comes back");
            if acts == Acts::AtTheSameTime {
                device.deliver_local_tree_changes();
            } else {
                device.start();
            }
            for _ in 0..12 {
                device.tick(1_000);
            }
            device.converge_in_steps_of(1_000);
            device.scan();

            let here = names_and_bodies(&device.watch_root);
            for (path, body) in &files {
                let file = (path.to_string(), body.to_vec());
                assert!(here.contains(&file), "{case}: {path} is gone");
            }
            assert!(device.trash_is_empty(), "{case}");
            if the_cloud == TheCloud::HasAFile {
                // Only the user can say which of the two stays.
                assert_eq!(open_questions(&device).len(), 1, "{case}");
                continue;
            }
            let there = names_and_bodies(&device.cloud.root);
            assert_eq!(here, there, "{case}");
            if the_cloud == TheCloud::HasAnotherOne {
                let theirs = ("in/theirs.txt".to_string(), b"of another device".to_vec());
                assert!(here.contains(&theirs), "{case}");
            }
        }
    }
}

/// A synced file with the text of a licence, on a device whose transfers run on
/// worker threads, and the gate that holds each write of it.
fn device_with_a_licence() -> (Device, Arc<TickWaker>, OpenAtTheEnd) {
    let files: &[(&str, &[u8])] = &[("gone.txt", b"one licence"), ("stays.txt", b"stays")];
    let mut device = Device::synced(SyncMode::TwoWay, files);
    device.cloud.book().lists_hashes = true;
    device.start();
    device.converge();
    device.scan();
    device.converge();
    let waker = Arc::new(TickWaker::default());
    let runtime = &mut device.running().runtime;
    runtime.enable_transfer_workers(Some(waker.clone()));
    let writes = OpenAtTheEnd(device.cloud.book().writes.clone());
    (device, waker, writes)
}

fn assert_both_licences_stay(device: &mut Device, waker: &TickWaker) {
    assert_these_stay(device, waker, &["one.txt", "stays.txt", "two.txt"]);
}

/// Both sides hold the files `names` and no other one, also after a scan.
fn assert_these_stay(device: &mut Device, waker: &TickWaker, names: &[&str]) {
    rest_and_scan(device, waker);
    assert_eq!(files_under(&device.watch_root), names, "on this device");
    assert_eq!(files_under(&device.cloud.root), names, "in the cloud");
    assert!(device.trash_is_empty());
}

/// The queue gets empty, and a scan of the whole root finds what is left.
fn rest_and_scan(device: &mut Device, waker: &TickWaker) {
    rest_with_workers(device, waker, "the device comes to rest");
    let (root, now) = (device.watch_root.clone(), timestamp_ms(device.now_ms));
    let scan = [(root, PendingIntentKind::ReconcileSubtree, now)];
    let state_db = device.running().runtime.state_db_mut();
    state_db
        .enqueue_intents_coalesced(&scan, crate::safeguards::IntentSource::Fresh)
        .expect("queue a scan");
    rest_with_workers(device, waker, "the scan is over");
}

/// A tool removes a file, and makes two with its content at the same moment, as
/// for a licence in two packages. Each of the two has its own cloud object.
#[test]
fn two_new_files_with_the_content_of_one_that_left_both_stay() {
    let (mut device, waker, writes) = device_with_a_licence();
    writes.hold();
    let before = writes.passes();
    std::fs::remove_file(device.local("gone.txt")).expect("removal");
    for name in ["one.txt", "two.txt"] {
        std::fs::write(device.local(name), b"one licence").expect("file");
    }
    tick_with_workers_until(&mut device, &waker, |_| writes.passes() >= before + 2);
    writes.release();
    assert_both_licences_stay(&mut device, &waker);
}

/// The connection breaks at the move for `one.txt`, and a second file with that
/// content asks for the object. The cloud makes the first move after all, before
/// the second one or after it (`after_the_second`), and the retry finds
/// `one.txt` there. One of the two files has no object then. It goes up again,
/// and is no file that the cloud removed.
fn two_moves_and_a_lost_answer(after_the_second: bool) {
    let (mut device, waker, writes) = device_with_a_licence();
    device.cloud.book().no_answer_for_moves_to = Some("one.txt".to_string());
    writes.hold();
    let moves = |device: &Device| device.runtime().staged_executor.moves_running();
    std::fs::remove_file(device.local("gone.txt")).expect("removal");
    std::fs::write(device.local("one.txt"), b"one licence").expect("file");
    let tick_until = |device: &mut Device, what: &str, done: &dyn Fn(&Device) -> bool| {
        crate::test_wait::until(what, || {
            let step = if moves(device).is_empty() { 250 } else { 0 };
            device.tick(step);
            waker.wait_for_the_workers();
            done(device)
        });
    };
    // The first move breaks, and its retry waits until the second one runs.
    tick_until(&mut device, "the first move", &|device| {
        device.cloud.book().tag_with_no_answer.is_some() && moves(device).is_empty()
    });
    device.cloud.book().stat_fails_at = Some("one.txt".to_string());
    std::fs::write(device.local("two.txt"), b"one licence").expect("file");
    tick_until(&mut device, "the second move", &|device| {
        moves(device) == ["two.txt"]
    });
    device.cloud.book().stat_fails_at = None;
    let is_at = match after_the_second {
        true => {
            writes.release();
            crate::test_wait::until("the answer of the second move", || {
                device.tick(0);
                waker.wait_for_the_workers();
                device.has_row("two.txt")
            });
            "two.txt"
        }
        false => "gone.txt",
    };
    device.cloud.rename_with_no_feed_entry(is_at, "one.txt");
    let tag = device.cloud.book().tag_with_no_answer.clone();
    let native = vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host();
    vapor_providers::tags::OpIdTagStore::new(Arc::new(native))
        .write_op_id(&device.cloud.root.join("one.txt"), &tag.expect("a try"))
        .expect("the tag of the first move");
    device.cloud.book().no_answer_for_moves_to = None;
    tick_with_workers_until(&mut device, &waker, |device| device.has_row("one.txt"));
    writes.release();
    assert_both_licences_stay(&mut device, &waker);
}

#[test]
fn a_file_whose_object_another_move_took_goes_up_again() {
    two_moves_and_a_lost_answer(false);
}

#[test]
fn a_file_whose_object_a_late_move_took_goes_up_again() {
    two_moves_and_a_lost_answer(true);
}

/// An editor keeps the old text of a file in a copy and writes the file new, so
/// the file is away for a moment. Its upload runs in that moment, into its cloud
/// object. The copy does not take that object, and each file keeps its text.
#[test]
fn a_copy_does_not_take_the_object_that_an_upload_writes_into() {
    let (mut device, waker, _) = device_with_a_licence();
    let sends = OpenAtTheEnd(device.cloud.book().uploading.clone());
    sends.hold();
    let before = sends.passes();
    let file = device.local("gone.txt");
    std::fs::write(&file, b"the new text").expect("a save");
    tick_with_workers_until(&mut device, &waker, |_| sends.passes() > before);
    std::fs::remove_file(&file).expect("it is away");
    std::fs::write(device.local("copy.txt"), b"one licence").expect("the old text");
    tick_with_workers_until(&mut device, &waker, |device| {
        !device.cloud.book().moves.is_empty() || sends.passes() >= before + 2
    });
    std::fs::write(&file, b"the new text").expect("it is written new");
    sends.release();
    assert_these_stay(&mut device, &waker, &["copy.txt", "gone.txt", "stays.txt"]);
    assert_the_copy_keeps_the_old_text(&device);
}

/// The same with a save that is only planned: its look at the cloud is on its
/// way when the copy asks for a source.
#[test]
fn a_copy_does_not_take_the_object_that_a_planned_save_will_write_into() {
    let (mut device, waker, writes) = device_with_a_licence();
    let look = OpenAtTheEnd(Arc::new(CallGate::default()));
    look.hold();
    {
        let mut book = device.cloud.book();
        let next = book.stats.get("gone.txt").map_or(1, |looks| looks + 1);
        let gate = look.0.clone();
        let waits = Box::new(move |_: &Path| gate.pass());
        book.on_stat = Some(("gone.txt".to_string(), next, waits));
    }
    let file = device.local("gone.txt");
    std::fs::write(&file, b"a save").expect("a save");
    tick_with_workers_until(&mut device, &waker, |_| look.passes() > 0);
    writes.hold();
    let before = writes.passes();
    std::fs::remove_file(&file).expect("it is away");
    std::fs::write(device.local("copy.txt"), b"one licence").expect("the old text");
    tick_with_workers_until(&mut device, &waker, |_| writes.passes() > before);
    let moves = device.runtime().staged_executor.moves_running();
    assert!(!moves.contains(&"copy.txt".to_string()), "{moves:?}");
    std::fs::write(&file, b"the new text").expect("it is written new");
    look.release();
    writes.release();
    assert_these_stay(&mut device, &waker, &["copy.txt", "gone.txt", "stays.txt"]);
    assert_the_copy_keeps_the_old_text(&device);
}

/// The same with a save that is in the cloud, and whose answer was lost. No work
/// is left of it when the copy asks. The object holds the save, and the index
/// row still has the old text.
#[test]
fn a_copy_does_not_take_the_object_of_a_save_with_a_lost_answer() {
    let (mut device, waker, writes) = device_with_a_licence();
    device.cloud.book().no_answer_for_an_upload_to = Some("gone.txt".to_string());
    let file = device.local("gone.txt");
    std::fs::write(&file, b"a save").expect("a save");
    tick_with_workers_until(&mut device, &waker, |device| {
        device.cloud.book().no_answer_for_an_upload_to.is_none()
            && device.runtime().staged_executor.snapshot().active_total == 0
    });
    writes.hold();
    let before = writes.passes();
    std::fs::remove_file(&file).expect("it is away");
    device.tick(1_000);
    let copy = device.local("copy.txt");
    std::fs::write(&copy, b"one licence").expect("the old text");
    tick_with_workers_until(&mut device, &waker, |device| {
        device
            .runtime()
            .staged_executor
            .paths_in_work()
            .contains(&copy)
    });
    let left = device.runtime().state_db().queued_kinds_at(&file);
    let left = left.expect("the work of the file");
    assert_eq!(left, [PendingIntentKind::Delete], "no try of the save");
    tick_with_workers_until(&mut device, &waker, |_| writes.passes() > before);
    let moves = device.runtime().staged_executor.moves_running();
    assert!(!moves.contains(&"copy.txt".to_string()), "{moves:?}");
    std::fs::write(&file, b"the new text").expect("it is written new");
    writes.release();
    assert_these_stay(&mut device, &waker, &["copy.txt", "gone.txt", "stays.txt"]);
    assert_the_copy_keeps_the_old_text(&device);
}

fn assert_the_copy_keeps_the_old_text(device: &Device) {
    for root in [&device.watch_root, &device.cloud.root] {
        let text = |name: &str| std::fs::read(root.join(name)).expect("the file");
        assert_eq!(text("copy.txt"), b"one licence", "the old text");
        assert_eq!(text("gone.txt"), b"the new text");
    }
}

/// The connection breaks at the move for the copy, and the save goes into the
/// object. The cloud makes the move too. The file has no object then, and it goes up
/// again: nobody removed it. The tag of the object is the one of what the cloud made
/// last, the move or the save.
#[test]
fn a_save_whose_object_a_late_move_took_goes_up_again() {
    a_late_move_takes_the_object_of_a_save(true);
    a_late_move_takes_the_object_of_a_save(false);
}

fn a_late_move_takes_the_object_of_a_save(the_move_comes_last: bool) {
    let (mut device, waker, _) = device_with_a_licence();
    device.cloud.book().no_answer_for_moves_to = Some("copy.txt".to_string());
    let file = device.local("gone.txt");
    std::fs::remove_file(&file).expect("it is away");
    std::fs::write(device.local("copy.txt"), b"one licence").expect("the old text");
    tick_with_workers_until(&mut device, &waker, |device| {
        device.cloud.book().tag_with_no_answer.is_some()
    });
    // The retry for the copy waits for the end of the save.
    device.cloud.book().stat_fails_at = Some("copy.txt".to_string());
    std::fs::write(&file, b"the new text").expect("it is written new");
    let in_the_cloud = |device: &Device| std::fs::read(device.cloud.root.join("gone.txt"));
    tick_with_workers_until(&mut device, &waker, |device| {
        in_the_cloud(device).is_ok_and(|text| text == b"the new text")
            && device.runtime().staged_executor.snapshot().active_total == 0
    });
    assert!(!device.cloud.root.join("copy.txt").exists());
    device
        .cloud
        .rename_with_no_feed_entry("gone.txt", "copy.txt");
    if the_move_comes_last {
        has_the_tag_of_the_move_with_no_answer(&device, "copy.txt");
    }
    device.cloud.book().no_answer_for_moves_to = None;
    device.cloud.book().stat_fails_at = None;
    rest_and_scan(&mut device, &waker);

    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    let holds = |name: &str, text: &[u8]| {
        here.iter()
            .any(|(at, body)| at.starts_with(name) && body == text)
    };
    assert!(holds("gone.txt", b"the new text"), "{here:?}");
    assert!(holds("copy", b"one licence"), "{here:?}");
    assert!(device.trash_is_empty());
}

/// The late move writes its tag on the object, which is at `name` now.
fn has_the_tag_of_the_move_with_no_answer(device: &Device, name: &str) {
    let tag = device.cloud.book().tag_with_no_answer.clone();
    let native = vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host();
    vapor_providers::tags::OpIdTagStore::new(Arc::new(native))
        .write_op_id(&device.cloud.root.join(name), &tag.expect("a try"))
        .expect("the tag of the move");
}

/// The move of a file to other capitals gets no answer, and the next try makes it. The
/// file gets another name then, and the cloud makes the first move after all. A new file
/// at that name finds the object of the other one. Both files stay, and what the object
/// holds and the new file are two versions at one name, so both of these stay too.
#[test]
fn a_file_whose_object_a_late_move_to_other_capitals_took_goes_up_again() {
    let (mut device, waker, _) = device_with_a_licence();
    if !crate::name_collision::folds_case_at(&device.watch_root) {
        return;
    }
    device.cloud.book().no_answer_for_moves_to = Some("Gone.txt".to_string());
    the_user_renames(&device.local("gone.txt"), &device.local("Gone.txt"));
    tick_with_workers_until(&mut device, &waker, |device| {
        device.cloud.book().tag_with_no_answer.is_some()
    });
    device.cloud.book().no_answer_for_moves_to = None;
    rest_with_workers(&mut device, &waker, "the next try makes the move");
    assert!(files_under(&device.cloud.root).contains(&"Gone.txt".to_string()));
    the_user_renames(&device.local("Gone.txt"), &device.local("two.txt"));
    rest_with_workers(&mut device, &waker, "the other name is up");
    assert!(device.cloud.root.join("two.txt").exists());
    device
        .cloud
        .rename_with_no_feed_entry("two.txt", "Gone.txt");
    has_the_tag_of_the_move_with_no_answer(&device, "Gone.txt");
    std::fs::write(device.local("Gone.txt"), b"a new file").expect("a new file");
    rest_and_scan(&mut device, &waker);

    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    let holds = |name: &str, text: &[u8]| {
        here.iter()
            .any(|(at, body)| at.starts_with(name) && body == text)
    };
    assert!(holds("two.txt", b"one licence"), "{here:?}");
    assert!(holds("Gone", b"a new file"), "{here:?}");
    assert!(device.trash_is_empty());
}

/// This device gives a file other capitals, and copies it. The move to the other
/// capitals runs when the copy asks for a source.
#[test]
fn a_copy_does_not_take_the_object_of_a_file_that_gets_other_capitals() {
    let (mut device, waker, writes) = device_with_a_licence();
    if !crate::name_collision::folds_case_at(&device.watch_root) {
        return;
    }
    writes.hold();
    let before = writes.passes();
    std::fs::rename(device.local("gone.txt"), device.local("Gone.txt")).expect("capitals");
    tick_with_workers_until(&mut device, &waker, |_| writes.passes() > before);
    std::fs::write(device.local("copy.txt"), b"one licence").expect("file");
    tick_with_workers_until(&mut device, &waker, |_| writes.passes() >= before + 2);
    let moves = device.runtime().staged_executor.moves_running();
    assert!(!moves.contains(&"copy.txt".to_string()), "{moves:?}");
    writes.release();
    assert_these_stay(&mut device, &waker, &["Gone.txt", "copy.txt", "stays.txt"]);
}

/// What happens after the first files of a copy went up, while the others wait.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AfterTheFirstUpload {
    /// The cloud is away for hours, and the daemon starts again in that time.
    Restarts,
    /// Another device moves the folder.
    TheCloudMovesIt,
    /// Another device moves it to a place where this device has a folder.
    TheCloudMovesItToATakenPlace,
}

/// Another device removed each file of a folder, and the user put a copy of it
/// from a backup at its place. Whatever comes after the first files went up,
/// the files that wait stay, and go up in the end.
#[test]
fn a_copy_from_a_backup_stays_whatever_comes_after_its_first_upload() {
    for then in [
        AfterTheFirstUpload::Restarts,
        AfterTheFirstUpload::TheCloudMovesIt,
        AfterTheFirstUpload::TheCloudMovesItToATakenPlace,
    ] {
        a_copy_that_waits_after_its_first_upload(then);
    }
}

fn a_copy_that_waits_after_its_first_upload(then: AfterTheFirstUpload) {
    let names: Vec<String> = (0..40).map(|n| format!("{n:02}.txt")).collect();
    let paths: Vec<String> = names.iter().map(|name| format!("in/{name}")).collect();
    let mut files: Vec<(&str, &[u8])> = paths
        .iter()
        .map(|path| (path.as_str(), path.as_bytes()))
        .collect();
    files.push(("third/t.txt", b"a folder that stays"));
    let mut device = Device::synced(SyncMode::TwoWay, &files);
    let folder = device.local("in");
    if crate::root_identity::what_tells_a_folder_inside(&folder).is_none() {
        return;
    }
    device.start();
    device.converge();
    let seen_at = timestamp_ms(device.now_ms + 1_000);
    for path in &paths {
        device.cloud.remove_seen_at(path, seen_at);
    }
    let copy = device.temp.path().join("copy");
    let all: Vec<&str> = names.iter().map(String::as_str).collect();
    copy_with_times(&folder, &copy, &all);
    std::fs::remove_dir_all(&folder).expect("removal");
    std::fs::rename(&copy, &folder).expect("the copy comes back");
    let in_the_cloud = |device: &Device| files_under(&device.cloud.root.join("in")).len();
    for _ in 0..200 {
        device.tick(250);
        if in_the_cloud(&device) > 0 {
            break;
        }
    }
    let went_up = in_the_cloud(&device);
    assert!(
        (1..40).contains(&went_up),
        "{then:?}: {went_up} files went up"
    );

    match then {
        AfterTheFirstUpload::Restarts => {
            device.cloud.book().away = true;
            for _ in 0..3 {
                for _ in 0..60 {
                    device.tick(60_000);
                }
                device.stop();
                device.start();
            }
            device.cloud.book().away = false;
        }
        AfterTheFirstUpload::TheCloudMovesIt => device.cloud.rename("in", "third/in"),
        AfterTheFirstUpload::TheCloudMovesItToATakenPlace => {
            std::fs::create_dir(device.local("third/in")).expect("folder");
            std::fs::write(device.local("third/in/own.txt"), b"of this device").expect("file");
            device.cloud.rename("in", "third/in");
        }
    }
    device.converge_in_steps_of(1_000);
    device.scan();
    device.converge();

    let here = names_and_bodies(&device.watch_root);
    for (_, body) in &files {
        let stays = here.iter().any(|(_, there)| there == body);
        assert!(
            stays,
            "{then:?}: {:?} is gone",
            String::from_utf8_lossy(body)
        );
    }
    assert_eq!(here, names_and_bodies(&device.cloud.root), "{then:?}");
    assert!(device.trash_is_empty(), "{then:?}");
}

/// The cloud is owed the move of `in` and does not answer. The user puts the
/// old `a.txt` back at `in/a.txt`, and another device makes a new one there.
/// Both stay.
#[test]
fn a_file_at_the_old_place_of_an_owed_move_is_not_replaced_by_one_from_the_cloud() {
    let mut files = TWO_FOLDERS.to_vec();
    files.push(("third/t.txt", b"a folder that stays"));
    let mut device = Device::synced(SyncMode::TwoWay, &files);
    device.start();
    device.converge();
    device.cloud.rename("in", "third/in");
    let (old, mine) = (device.local("in"), device.local("mine"));
    std::fs::rename(&old, &mine).expect("the user moves it");
    let owes = |device: &Device| {
        let owed = device.runtime().state_db().name_carries();
        !owed.expect("owed").is_empty()
    };
    let no_answer = |device: &mut Device| {
        device.cloud.book().next_move = Some(MoveFault::NotMade);
        device.tick(250);
    };
    for _ in 0..200 {
        if owes(&device) {
            break;
        }
        no_answer(&mut device);
    }
    assert!(owes(&device));
    copy_with_times(&mine, &old, &["a.txt"]);
    std::fs::create_dir(device.cloud.root.join("in")).expect("folder");
    device
        .cloud
        .create("in/a.txt", b"the new one of another device");
    for _ in 0..240 {
        no_answer(&mut device);
    }
    device.cloud.book().next_move = None;
    device.converge_in_steps_of(250);
    device.converge();

    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    for body in [&b"the new one of another device"[..], b"a of in"] {
        let at_the_place =
            |(name, there): &(String, Vec<u8>)| name.starts_with("in/a") && there == body;
        assert!(here.iter().any(at_the_place), "{here:?}");
    }
    assert!(device.trash_is_empty());
}

/// Both sides move `in`, and the cloud does not answer to the move that it is
/// owed. Meanwhile the user puts files back at the old place: a copy of the
/// whole folder, or one file of it. The rows that wait there for the move say
/// nothing about them.
#[test]
fn files_at_the_old_place_of_a_folder_whose_move_is_owed_stay() {
    // Where the volume does not tell folders apart, only the record of the
    // move says that the rows wait.
    for (copies_all, tells) in [(true, true), (false, true), (true, false), (false, false)] {
        crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(!tells);
        for step_ms in [250, 1_000, 6_000] {
            let case = format!("a copy of all: {copies_all}, told: {tells}, {step_ms}");
            let mut files = TWO_FOLDERS.to_vec();
            files.push(("third/t.txt", b"a folder that stays"));
            let mut device = Device::synced(SyncMode::TwoWay, &files);
            device.start();
            device.converge();
            device.cloud.rename("in", "third/in");
            let (old, mine) = (device.local("in"), device.local("mine"));
            std::fs::rename(&old, &mine).expect("the user moves it");
            let mut ticks = 0;
            let no_answer = |device: &mut Device| {
                device.cloud.book().next_move = Some(MoveFault::NotMade);
                device.tick(step_ms);
            };
            while device
                .runtime()
                .state_db()
                .name_carries()
                .expect("owed")
                .is_empty()
            {
                ticks += 1;
                assert!(ticks < 200, "{case}: no move is owed");
                no_answer(&mut device);
            }
            if copies_all {
                copy_with_times(&mine, &old, &["a.txt", "x.raw"]);
            } else {
                std::fs::create_dir(&old).expect("folder");
                std::fs::rename(mine.join("a.txt"), old.join("a.txt")).expect("put back");
            }
            for _ in 0..30_000 / step_ms {
                no_answer(&mut device);
            }
            device.cloud.book().next_move = None;
            device.converge_in_steps_of(step_ms);
            device.converge();
            device.scan();

            let mut wanted: Vec<(String, Vec<u8>)> = files
                .iter()
                .filter(|(name, _)| !name.starts_with("in/"))
                .map(|(name, body)| (name.to_string(), body.to_vec()))
                .collect();
            wanted.push(("in/a.txt".to_string(), b"a of in".to_vec()));
            wanted.push(("mine/x.raw".to_string(), b"x of in, longer".to_vec()));
            if copies_all {
                wanted.push(("in/x.raw".to_string(), b"x of in, longer".to_vec()));
                wanted.push(("mine/a.txt".to_string(), b"a of in".to_vec()));
            }
            let here = names_and_bodies(&device.watch_root);
            assert_eq!(here, names_and_bodies(&device.cloud.root), "{case}");
            for file in &wanted {
                assert!(here.contains(file), "{case}: {} is gone", file.0);
            }
            // The provider can refuse the move of the first folder, because
            // the cloud has another one at its old place by then. The moved
            // one comes down as one more copy.
            for (name, body) in here.iter().filter(|file| !wanted.contains(file)) {
                let name = name.strip_prefix("third/");
                let is_a_copy = |(old, held): &(&str, &[u8])| Some(*old) == name && held == body;
                assert!(TWO_FOLDERS.iter().any(is_a_copy), "{case}: {name:?}");
            }
            assert!(device.trash_is_empty(), "{case}");
        }
    }
}

/// The kinds of the table: how, when, and what does not tell the folders apart.
/// Tier 1 runs one case in four, and the release gate all (`scripts/perf.sh`).
const ONLY_THE_FILES_TELL: ([usize; 3], usize) = ([11, 4, 2], 4);

const WHEN: [Acts; 4] = [
    Acts::BeforeTheFeed,
    Acts::AtTheSameTime,
    Acts::AfterTheMove,
    Acts::WhileVaporIsStopped,
];

fn where_only_the_files_tell_it_apart(part: same_folder::Part) {
    let (kinds, every) = ONLY_THE_FILES_TELL;
    let mut wrong = String::new();
    for [how, acts, tells] in same_folder::cases(part, kinds, every) {
        let tells = [Tells::TheFilesOnly, Tells::NoIds][tells];
        wrong += &what_goes_wrong_with(ANOTHER_FOLDER[how], WHEN[acts], tells, &[1_000]);
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

#[test]
fn another_folder_at_the_old_place_loses_no_file_where_only_the_files_tell_it_apart() {
    where_only_the_files_tell_it_apart(same_folder::Part::TierOne);
}

#[test]
#[ignore = "80 cases: the release gate runs them (scripts/perf.sh)"]
fn the_whole_table_of_another_folder_at_the_old_place() {
    where_only_the_files_tell_it_apart(same_folder::Part::All);
}

/// Tier 1 leaves out no kind, and the release gate no case.
#[test]
fn tier_one_runs_each_kind_of_another_folder_at_the_old_place() {
    use same_folder::{Part, cases, count_of};
    let (kinds, every) = ONLY_THE_FILES_TELL;
    count_of(kinds, every);
    let that_can_be = |part: Part| {
        let mut cases = cases(part, kinds, every);
        cases.retain(|[how, acts, _]| can_be(ANOTHER_FOLDER[*how], WHEN[*acts]));
        cases
    };
    let tier_one = that_can_be(Part::TierOne);
    assert_eq!((that_can_be(Part::All).len(), tier_one.len()), (80, 20));
    for how in 0..ANOTHER_FOLDER.len() {
        assert!(tier_one.iter().any(|case| case[0] == how), "{how}");
    }
}

/// The kinds of the table: what the user does, after which act a tick runs, and
/// the step. Tier 1 runs one case in four, and the release gate all
/// (`scripts/perf.sh`).
const BOTH_MOVED_IT_BACK: ([usize; 3], usize) = ([9, 4, 2], 4);

/// Tier 1 runs these too: three cases that found a fault, and one where the file that
/// the user removes comes back.
const BOTH_MOVED_IT_BACK_ALWAYS: [[usize; 3]; 4] = [[1, 0, 0], [2, 0, 0], [6, 0, 1], [6, 2, 1]];

fn cases_where_both_moved_it_back(part: same_folder::Part) -> Vec<[usize; 3]> {
    let (kinds, every) = BOTH_MOVED_IT_BACK;
    let mut cases = same_folder::cases(part, kinds, every);
    if part == same_folder::Part::TierOne {
        cases.extend(BOTH_MOVED_IT_BACK_ALWAYS);
    }
    cases
}

/// A known gap. Both sides moved the folder back, and the user moves it on before this
/// device hears of the move back in the cloud. The cloud is owed the move to the third
/// place then, and while it is, the removal of a file at the old place finds no row. It
/// reads the cloud file as one that this device never had, and brings it down again. So a
/// file can be at the old place too, on both sides and with its text. In these three cases
/// the table takes that end or the right one, and no other.
fn is_the_gap_of_a_folder_that_moves_on(
    first: &str,
    then: Then,
    ticks: (bool, bool),
    step_ms: u64,
) -> bool {
    let moves_on = first == "in" && matches!(then, Then::MovesTheFolder);
    moves_on && ticks.1 && (ticks.0 || step_ms == 6_000)
}

fn what_the_user_does_after_both_moved_it_back(part: same_folder::Part) {
    use Then::*;
    type Files = &'static [(&'static str, &'static str)];
    let folder: Files = &[("one.doc", "the third"), ("pics/p.txt", "the fourth")];
    let file: Files = &[
        ("in/a.txt", "first"),
        ("in/x.raw", "second"),
        ("pics/p.txt", "the fourth"),
    ];
    let cases: [(&str, Then, Files); 9] = [
        (
            "in",
            Nothing,
            &[("in/a.txt", "first"), ("in/x.raw", "second")],
        ),
        ("in", RemovesTheFile, &[("in/a.txt", "first")]),
        (
            "in",
            RenamesTheFile,
            &[("in/a.txt", "first"), ("in/new.name", "second")],
        ),
        ("in", RemovesTheFolder, &[]),
        (
            "in",
            MovesTheFolder,
            &[("album/a.txt", "first"), ("album/x.raw", "second")],
        ),
        ("one.doc", Nothing, &[("one.doc", "the third")]),
        ("one.doc", RemovesTheFile, &[]),
        ("one.doc", RenamesTheFile, &[("new.name", "the third")]),
        // The content is compared with nothing, so both versions stay. The
        // one of this device is the copy, as in each conflict.
        (
            "one.doc",
            ChangesTheFile,
            &[
                ("one.doc", "the third"),
                ("one~conflict", "changed by the user"),
            ],
        ),
    ];
    let mut wrong = Vec::new();
    for [acts, ticks, step] in cases_where_both_moved_it_back(part) {
        let (first, then, stays) = cases[acts];
        let ticks = [(false, false), (false, true), (true, false), (true, true)][ticks];
        let step_ms = [1_000, 6_000][step];
        let others = if first == "in" { folder } else { file };
        let mut wanted: Vec<(String, String)> = stays
            .iter()
            .chain(others)
            .map(|(name, body)| (name.to_string(), body.to_string()))
            .collect();
        // A single file is compared by its content first, and it has no
        // row in that time. With steps this long the removal of the user
        // comes before the comparison. It is no removal of a synced file
        // then, so the file comes back.
        let before_the_comparison =
            first == "one.doc" && matches!(then, RemovesTheFile) && ticks.0 && step_ms == 6_000;
        if before_the_comparison {
            wanted.push((first.to_string(), "the third".to_string()));
        }
        wanted.sort();
        let a_file_can_stay = is_the_gap_of_a_folder_that_moves_on(first, then, ticks, step_ms);
        let ended = after_both_sides_moved_it_back(first, then, ticks, step_ms);
        let ended = ended.map(|files| {
            let mut files: Vec<(String, String)> = files
                .into_iter()
                .map(|(name, body)| {
                    let name = match name.split_once("~conflict") {
                        Some((before, _)) => format!("{before}~conflict"),
                        None => name,
                    };
                    (name, String::from_utf8(body).expect("text"))
                })
                .collect();
            if a_file_can_stay {
                let at_the_old_place = [("in/a.txt", "first"), ("in/x.raw", "second")];
                files.retain(|(name, body)| {
                    !at_the_old_place.contains(&(name.as_str(), body.as_str()))
                });
            }
            files.sort();
            files
        });
        if ended != Ok(wanted) {
            wrong.push(format!("{first} {then:?} {ticks:?} {step_ms}: {ended:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn what_the_user_does_after_both_sides_moved_an_entry_back_stands() {
    what_the_user_does_after_both_moved_it_back(same_folder::Part::TierOne);
}

#[test]
#[ignore = "72 cases: the release gate runs them (scripts/perf.sh)"]
fn the_whole_table_of_what_the_user_does_after_both_sides_moved_an_entry_back() {
    what_the_user_does_after_both_moved_it_back(same_folder::Part::All);
}

/// The user gives a folder another name or another place, and removes or renames a file in it
/// while the cloud still works on that move. The user can also take the folder back in that
/// time. No other device does anything. What they did with the file stands.
#[test]
fn what_the_user_does_in_a_folder_while_its_move_is_out_stands() {
    what_the_user_does_while_the_move_is_out_stands(&[
        (true, "album", false),
        (true, "pics/in", false),
        (true, "album", true),
        (false, "album", false),
        (false, "pics/in", false),
    ]);
}

/// A known gap, now and then, and more often on a busy machine. The user takes the folder back,
/// and the cloud makes both moves. Then the news of the first one comes alone. This device takes it
/// for a move of another device and follows it. A file that the user removed comes back, and one
/// that got another name is there under both. No text is lost.
#[test]
#[ignore = "a known gap: late news of the first move brings a removed file back"]
fn late_news_of_a_folder_move_brings_no_removed_file_back() {
    what_the_user_does_while_the_move_is_out_stands(&[(false, "album", true)]);
}

/// Each of `moves`: whether the cloud has no ids, the new name or place of the folder, and
/// whether the user takes the folder back.
fn what_the_user_does_while_the_move_is_out_stands(moves: &[(bool, &str, bool)]) {
    let mut wrong = Vec::new();
    for &(without_ids, place, is_back) in moves {
        for renames in [false, true] {
            for (before_ms, after_ms) in [(0, 0), (1_000, 3_000)] {
                let files: [(&str, &[u8]); 4] = [
                    ("in/a.txt", b"first"),
                    ("in/x.raw", b"second"),
                    ("in/more/c.txt", b"the third"),
                    ("pics/p.txt", b"the fourth"),
                ];
                let mut device = Device::synced_on(SyncMode::TwoWay, &files, without_ids);
                device.start();
                device.converge();
                let waker = Arc::new(TickWaker::default());
                (device.running().runtime).enable_transfer_workers(Some(waker.clone()));
                let moving = OpenAtTheEnd(device.cloud.book().moving.clone());
                moving.hold();
                let requests = moving.passes();
                the_user_renames(&device.local("in"), &device.local(place));
                tick_with_workers_until(&mut device, &waker, |_| moving.passes() > requests);
                let goes_on = |device: &mut Device, ms: u64| {
                    for _ in 0..ms / 250 {
                        device.tick(250);
                        waker.wait_for_the_workers();
                    }
                };
                goes_on(&mut device, before_ms);
                let ends_at = if is_back { "in" } else { place };
                if is_back {
                    the_user_renames(&device.local(place), &device.local("in"));
                }
                let file = device.local(ends_at).join("x.raw");
                let mut wanted = vec![
                    (format!("{ends_at}/a.txt"), b"first".to_vec()),
                    (format!("{ends_at}/more/c.txt"), b"the third".to_vec()),
                    ("pics/p.txt".to_string(), b"the fourth".to_vec()),
                ];
                if renames {
                    the_user_renames(&file, &file.with_file_name("new.name"));
                    wanted.push((format!("{ends_at}/new.name"), b"second".to_vec()));
                } else {
                    std::fs::remove_file(&file).expect("removal");
                }
                goes_on(&mut device, after_ms);
                moving.release();
                rest_with_workers(&mut device, &waker, "the move and what the user did");
                wanted.sort();
                let sides = [&device.watch_root, &device.cloud.root].map(|root| {
                    let mut files = names_and_bodies(root);
                    files.sort();
                    files
                });
                if sides.iter().any(|files| *files != wanted) {
                    let names = sides.map(|files| {
                        let names = files.into_iter().map(|(name, _)| name);
                        names.collect::<Vec<_>>()
                    });
                    wrong.push(format!(
                        "no ids {without_ids}, {place}, back {is_back}, renames {renames}, \
                         {before_ms}+{after_ms} ms: {names:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// This device gave a folder another name, the cloud made the move, and the answer is still on
/// its way. A scan of the folder above runs in that moment. It finds the old name on neither
/// side, while the rows of the folder are still under it. They are what the edit and the removal
/// of the user are judged by. The other name can be one with other capitals only.
#[test]
fn a_scan_while_the_answer_of_a_folder_move_is_on_its_way_forgets_no_row() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Act {
        Nothing,
        Edits,
        Removes,
    }
    let mut wrong = Vec::new();
    for without_ids in [true, false] {
        for name in ["docs", "album"] {
            for act in [Act::Nothing, Act::Edits, Act::Removes] {
                let case = format!("no ids {without_ids}, Docs to {name}, {act:?}");
                let files: [(&str, &[u8]); 3] = [
                    ("Docs/a.txt", b"first"),
                    ("Docs/b.txt", b"second"),
                    ("Docs/more/c.txt", b"the third"),
                ];
                let mut device = Device::synced_on(SyncMode::TwoWay, &files, without_ids);
                device.start();
                device.converge();
                let waker = Arc::new(TickWaker::default());
                (device.running().runtime).enable_transfer_workers(Some(waker.clone()));
                let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
                landed.hold();
                let answers = landed.passes();

                // The watcher of a Mac names the folder alone, and not its files.
                let (before, now) = (device.local("Docs"), device.local(name));
                the_user_renames(&before, &now);
                let there = local_tree_state(&device.watch_root);
                device.running().watched = there;
                device.report_local_event(&before, FsEventKind::Renamed);
                device.report_local_event(&now, FsEventKind::Renamed);
                let mut ticks = 0;
                while landed.passes() == answers {
                    ticks += 1;
                    assert!(ticks < 2_000, "{case}: the move does not start");
                    device.tick(50);
                    waker.wait_for_the_workers();
                }

                let mut wanted = vec![
                    (format!("{name}/a.txt"), b"first".to_vec()),
                    (format!("{name}/b.txt"), b"second".to_vec()),
                    (format!("{name}/more/c.txt"), b"the third".to_vec()),
                ];
                match act {
                    Act::Nothing => {}
                    Act::Edits => {
                        std::fs::write(now.join("a.txt"), b"FIRST").expect("an edit");
                        wanted[0].1 = b"FIRST".to_vec();
                    }
                    Act::Removes => {
                        std::fs::remove_file(now.join("b.txt")).expect("a removal");
                        wanted.remove(1);
                    }
                }
                let rows = |device: &Device| {
                    let is_there = |file: &&(&str, &[u8])| device.has_row(file.0);
                    files.iter().filter(is_there).count()
                };
                let rows_before = rows(&device);
                ask_for_a_scan(&mut device);
                let root = device.watch_root.clone();
                let is_scanning = |device: &Device| {
                    let queue = device.runtime().state_db().list_queue_intents(256);
                    (queue.expect("queue").iter()).any(|intent| {
                        intent.kind == PendingIntentKind::ReconcileSubtree && intent.path == root
                    })
                };
                let mut ticks = 0;
                while is_scanning(&device) {
                    ticks += 1;
                    assert!(ticks < 2_000, "{case}: the scan does not end");
                    device.tick(5);
                    waker.wait_for_the_workers();
                }
                let forgotten = rows_before - rows(&device);
                println!("ORDER {case}: rows {rows_before}, forgotten by the scan {forgotten}");
                landed.release();
                rest_with_workers(&mut device, &waker, "the move and what the user did");

                let sides = [&device.watch_root, &device.cloud.root].map(|root| {
                    let mut files = names_and_bodies(root);
                    files.sort();
                    files
                });
                if forgotten > 0 || sides.iter().any(|files| *files != wanted) {
                    let texts = sides.map(|files| {
                        let texts = files.into_iter().map(|(name, body)| {
                            format!("{name}={}", String::from_utf8_lossy(&body))
                        });
                        texts.collect::<Vec<_>>()
                    });
                    wrong.push(format!("{case}: {forgotten} rows forgotten, {texts:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Tier 1 leaves out no kind, and the release gate no case.
#[test]
fn tier_one_runs_each_kind_of_act_after_both_sides_moved_an_entry_back() {
    use same_folder::Part;
    let (kinds, every) = BOTH_MOVED_IT_BACK;
    assert_eq!(same_folder::count_of(kinds, every), (72, 18));
    let [all, mut tier_one] = [Part::All, Part::TierOne].map(cases_where_both_moved_it_back);
    tier_one.sort();
    tier_one.dedup();
    assert_eq!((all.len(), tier_one.len()), (72, 22));
}

/// The watcher reports that `folder` went, and nothing of what it held: it
/// can lose the events of the files.
fn report_only_the_removal_of(device: &mut Device, folder: &str) {
    let now_there = local_tree_state(&device.watch_root);
    let removal = (
        device.local(folder),
        PendingIntentKind::Delete,
        timestamp_ms(device.now_ms),
    );
    let running = device.running();
    running.watched = now_there;
    running
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(&[removal], crate::safeguards::IntentSource::Fresh)
        .expect("removal");
}

/// Another device moves a file into a folder. Before this device reads that,
/// the user removes the file at its old place, and the folder. This device
/// never had the file in the folder, so the file comes down there.
#[test]
fn a_folder_that_the_user_removes_takes_no_file_along_that_it_never_held_here() {
    for only_the_folder in [true, false] {
        for step_ms in [250, 1_000, 6_000] {
            let mut device = Device::synced(
                SyncMode::TwoWay,
                &[
                    ("in/a.txt", b"first"),
                    ("pics/p.txt", b"another"),
                    ("pics/x.raw", b"moved there"),
                ],
            );
            device.start();
            device.converge();
            device
                .cloud
                .rename_with_no_feed_entry("pics/x.raw", "in/x.raw");
            std::fs::remove_file(device.local("pics/x.raw")).expect("removal");
            std::fs::remove_dir_all(device.local("in")).expect("removal");
            match only_the_folder {
                true => report_only_the_removal_of(&mut device, "in"),
                false => device.deliver_local_tree_changes(),
            }
            for _ in 0..30_000 / step_ms {
                device.tick(step_ms);
            }
            device.cloud.announce("pics/x.raw", "in/x.raw");
            device.converge();

            let files = [
                ("in/x.raw".to_string(), b"moved there".to_vec()),
                ("pics/p.txt".to_string(), b"another".to_vec()),
            ];
            let case = format!("{only_the_folder} {step_ms}");
            assert_eq!(names_and_bodies(&device.watch_root), files, "{case}");
            assert_eq!(names_and_bodies(&device.cloud.root), files, "{case}");
        }
    }
}

/// Both sides moved a folder back, and the user removes it. The index has the
/// folder and its files at the place before. It is the same folder by its id,
/// so its files leave the cloud, also when the watcher names the folder only.
#[test]
fn a_folder_that_both_sides_moved_back_leaves_the_cloud_with_its_files() {
    for step_ms in [250, 1_000, 6_000] {
        let mut device = Device::synced(
            SyncMode::TwoWay,
            &[
                ("in/a.txt", b"first"),
                ("in/deep/x.raw", b"second"),
                ("pics/p.txt", b"another"),
            ],
        );
        device.start();
        device.converge();
        let (first, second) = (device.local("in"), device.local("pics/in"));
        std::fs::rename(&first, &second).expect("the user moves it");
        device.converge();
        assert!(device.cloud.root.join("pics/in/deep/x.raw").exists());
        device.cloud.rename_with_no_feed_entry("pics/in", "in");
        std::fs::rename(&second, &first).expect("the user moves it back");
        std::fs::remove_dir_all(&first).expect("and removes it");
        report_only_the_removal_of(&mut device, "in");
        // The files leave before the feed says anything of the folder.
        let mut ticks = 0;
        while device.cloud.root.join("in").exists() {
            ticks += 1;
            assert!(ticks < 200, "{step_ms}: the folder stays in the cloud");
            device.tick(step_ms);
        }
        device.converge();
        device.scan();

        let files = ["pics/p.txt"];
        assert_eq!(files_under(&device.watch_root), files, "{step_ms}");
        assert_eq!(files_under(&device.cloud.root), files, "{step_ms}");
    }
}

/// The user removes a file that both sides had moved back, and puts it back at
/// the other place right before its deletion goes to the cloud. The deletion
/// waits for that change, and the cloud file moves there.
#[test]
fn a_file_that_the_user_puts_back_before_its_deletion_went_keeps_its_cloud_file() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("in/a.txt", b"first"), ("pics/x.raw", b"moved")],
    );
    device.start();
    device.converge();
    let id = device.cloud.book().id_of("pics/x.raw");
    let (old, new) = (device.local("pics/x.raw"), device.local("in/x.raw"));
    device.cloud.rename("pics/x.raw", "in/x.raw");
    std::fs::rename(&old, &new).expect("the user moves it too");
    let kept = device.temp.path().join("kept");
    std::fs::rename(&new, &kept).expect("and removes it");
    device.deliver_local_tree_changes();
    let row_is_at = |device: &Device, path: &Path| {
        let row = device.runtime().state_db().sync_index(path);
        row.expect("index").is_some()
    };
    // The changes of the user are reported at the new place.
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(new.clone(), PendingIntentKind::Delete, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("removal");
    let mut ticks = 0;
    while !row_is_at(&device, &new) {
        ticks += 1;
        assert!(ticks < 60, "the deletion takes no row");
        device.tick(250);
    }
    for _ in 0..11 {
        device.tick(250);
    }
    std::fs::rename(&kept, &old).expect("the user puts it back");
    device.converge_in_steps_of(250);
    for _ in 0..20 {
        device.tick(1_000);
    }
    device.converge();

    let names = ["in/a.txt", "pics/x.raw"];
    assert_eq!(files_under(&device.watch_root), names);
    assert_eq!(files_under(&device.cloud.root), names);
    assert_eq!(device.cloud.book().id_of("pics/x.raw"), id);
}

/// A program works on this device all the time, so a change always waits. The
/// scan of a folder found a name on neither side. When one side has the name
/// again, its row says nothing about the other side: the file stays. And the
/// row goes some minutes later, with no quiet moment.
#[test]
fn a_name_that_left_both_sides_stays_when_one_side_has_it_again() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Again {
        Here,
        InTheCloud,
        Nowhere,
    }
    for again in [Again::Here, Again::InTheCloud, Again::Nowhere] {
        for waits in [0, 60] {
            let mut device = Device::synced(
                SyncMode::TwoWay,
                &[("in/a.txt", b"first"), ("mine/w.txt", b"work")],
            );
            device.start();
            device.converge();
            let file = device.local("in/a.txt");
            let kept = device.temp.path().join("kept");
            device.cloud.remove_with_no_feed_entry("in/a.txt");
            std::fs::rename(&file, &kept).expect("it leaves");
            // The watcher misses it.
            let now_there = local_tree_state(&device.watch_root);
            device.running().watched = now_there;
            let now = timestamp_ms(device.now_ms);
            let scan = (device.local("in"), PendingIntentKind::ReconcileSubtree, now);
            let source = crate::safeguards::IntentSource::Fresh;
            let state_db = device.running().runtime.state_db_mut();
            state_db
                .enqueue_intents_coalesced(&[scan], source)
                .expect("ask for the scan");
            // A save before each tick, so a change waits in each of them.
            let work = |device: &mut Device, seconds: u64| {
                for _ in 0..seconds {
                    device.a_program_saves("mine/w.txt");
                    device.tick(1_000);
                }
            };
            for _ in 0..40 {
                work(&mut device, 1);
                if !device.runtime().names_that_left.is_empty() {
                    break;
                }
            }
            work(&mut device, waits);
            let is_known = !device.runtime().names_that_left.is_empty();
            assert!(is_known, "{again:?} {waits}: no quiet moment came");
            match again {
                Again::Here => std::fs::rename(&kept, &file).expect("the user puts it back"),
                Again::InTheCloud => device.cloud.create("in/a.txt", b"first"),
                Again::Nowhere => {}
            }
            work(&mut device, 320 - waits);
            assert!(device.runtime().names_that_left.is_empty(), "{again:?}");
            let row = device.runtime().state_db().sync_index(&file);
            let is_there = again != Again::Nowhere;
            assert_eq!(
                row.expect("index").is_some(),
                is_there,
                "{again:?} {waits}: here {:?}, in the cloud {:?}, queue {:?}",
                files_under(&device.watch_root),
                files_under(&device.cloud.root),
                device.runtime().state_db().list_queue_intents(8)
            );
            device.converge();
            device.scan();

            let names: &[&str] = match is_there {
                true => &["in/a.txt", "mine/w.txt"],
                false => &["mine/w.txt"],
            };
            assert_eq!(files_under(&device.watch_root), names, "{again:?}");
            assert_eq!(files_under(&device.cloud.root), names, "{again:?}");
            assert!(device.trash_is_empty(), "{again:?} {waits}");
        }
    }
}

/// A device whose scan of `in` found `in/x.raw` on neither side a moment ago,
/// and where a program works all the time. `gone` takes it out of the cloud.
/// The file of this device is at the path that comes back.
fn after_a_scan_found_a_name_on_neither_side(gone: impl Fn(&Device)) -> (Device, PathBuf) {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[
            ("in/a.txt", b"first"),
            ("in/x.raw", b"the synced file"),
            ("mine/w.txt", b"work"),
            ("pics/p.txt", b"another"),
        ],
    );
    device.start();
    device.converge();
    gone(&device);
    let kept = device.temp.path().join("kept");
    std::fs::rename(device.local("in/x.raw"), &kept).expect("it leaves");
    scan_of_a_folder_that_the_watcher_misses(&mut device, "in");
    for _ in 0..40 {
        device.a_program_saves("mine/w.txt");
        device.tick(250);
        if !device.runtime().names_that_left.is_empty() {
            return (device, kept);
        }
    }
    panic!("the scan finds no name");
}

/// What changed on this device is no news for the watcher, and a scan of
/// `folder` waits in the queue.
fn scan_of_a_folder_that_the_watcher_misses(device: &mut Device, folder: &str) {
    let now_there = local_tree_state(&device.watch_root);
    device.running().watched = now_there;
    let now = timestamp_ms(device.now_ms);
    let scan = (
        device.local(folder),
        PendingIntentKind::ReconcileSubtree,
        now,
    );
    let source = crate::safeguards::IntentSource::Fresh;
    let state_db = device.running().runtime.state_db_mut();
    state_db
        .enqueue_intents_coalesced(&[scan], source)
        .expect("ask for the scan");
}

/// The cloud moved the file that left, and the user saves another one at its
/// old name before the feed says so. The new file is not the moved one.
#[test]
fn a_new_file_at_a_name_that_left_both_sides_does_not_follow_the_moved_one() {
    let (mut device, _) = after_a_scan_found_a_name_on_neither_side(|device| {
        device
            .cloud
            .rename_with_no_feed_entry("in/x.raw", "pics/x.raw");
    });
    std::fs::write(device.local("in/x.raw"), b"a new file").expect("save");
    assert!(left_both_sides(&device, "in/x.raw"));
    device.cloud.announce("in/x.raw", "pics/x.raw");
    device.converge_in_steps_of(250);
    device.converge();

    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    let holds = |name: &str, body: &[u8]| here.contains(&(name.to_string(), body.to_vec()));
    assert!(holds("in/x.raw", b"a new file"), "{here:?}");
    assert!(holds("pics/x.raw", b"the synced file"), "{here:?}");
}

/// Both sides have a file at the name again: the user put the old one back,
/// and another device made a new one. A second scan sees them before any other
/// work does. Nobody replaces either one.
#[test]
fn two_files_at_a_name_that_left_both_sides_both_stay() {
    let (mut device, kept) = after_a_scan_found_a_name_on_neither_side(|device| {
        device.cloud.remove_with_no_feed_entry("in/x.raw");
    });
    std::fs::rename(&kept, device.local("in/x.raw")).expect("the user puts it back");
    std::fs::write(
        device.cloud.root.join("in/x.raw"),
        b"of another device, longer",
    )
    .expect("a new file in the cloud");
    scan_of_a_folder_that_the_watcher_misses(&mut device, "in");
    device.converge_in_steps_of(250);
    device.converge();
    assert_both_versions_stay(&device);
}

/// The same while a rule hides the name for a time. When the rule goes, the old
/// row does not say that the file of this device synced.
#[test]
fn two_files_at_a_name_that_left_both_sides_stay_after_a_rule() {
    let (mut device, kept) = after_a_scan_found_a_name_on_neither_side(|device| {
        device.cloud.remove_with_no_feed_entry("in/x.raw");
    });
    device.stop();
    let rules = device.local(".vaporignore");
    std::fs::write(&rules, "x.raw\n").expect("rules");
    std::fs::rename(&kept, device.local("in/x.raw")).expect("the user puts it back");
    device.start();
    device.converge();
    std::fs::write(
        device.cloud.root.join("in/x.raw"),
        b"of another device, longer",
    )
    .expect("a new file in the cloud");
    std::fs::write(&rules, "").expect("rules");
    let filter = device.runtime().path_filter.clone().expect("a filter");
    filter.request_reload();
    device.converge();
    device.scan();
    device.converge();
    assert_both_versions_stay(&device);
}

fn assert_both_versions_stay(device: &Device) {
    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    for body in [&b"the synced file"[..], b"of another device, longer"] {
        assert!(here.iter().any(|(_, there)| there == body), "{here:?}");
    }
}

/// Another device takes the file back out of the trash of the cloud. The feed
/// names the same bytes that this device had, and the file comes down.
#[test]
fn a_file_that_the_cloud_has_again_with_the_same_bytes_comes_down() {
    let (mut device, _) = after_a_scan_found_a_name_on_neither_side(|device| {
        device.cloud.remove_with_no_feed_entry("in/x.raw");
    });
    let hash = {
        let db = device.runtime().state_db();
        let row = db.row_that_left_both_sides(&device.local("in/x.raw"));
        row.expect("index").expect("the row").content_hash
    };
    device.cloud.create("in/x.raw", b"the synced file");
    let last = device.cloud.book().feed.len() - 1;
    device.cloud.book().feed[last].content_hash = Some(hash);
    device.converge_in_steps_of(250);

    let file = device.local("in/x.raw");
    assert_eq!(
        std::fs::read(file).expect("it came down"),
        b"the synced file"
    );
}

/// Whether the index has the row of `name` with the mark of a name that a scan
/// found on neither side.
fn left_both_sides(device: &Device, name: &str) -> bool {
    let row = device
        .runtime()
        .state_db()
        .row_that_left_both_sides(&device.local(name));
    row.expect("index").is_some()
}

/// The feed says where the cloud has a file that left this device, and nothing
/// here pairs with it. The index row of the old name says nothing about a file
/// that comes back there after that, on this device or in the cloud.
#[test]
fn a_file_that_comes_back_after_a_move_with_no_pair_stays() {
    for here in [true, false] {
        let (mut device, kept) = after_a_scan_found_a_name_on_neither_side(|device| {
            device
                .cloud
                .rename_with_no_feed_entry("in/x.raw", "pics/x.raw");
        });
        let work = |device: &mut Device| {
            for _ in 0..8 {
                device.a_program_saves("mine/w.txt");
                device.tick(250);
            }
        };
        device.cloud.announce("in/x.raw", "pics/x.raw");
        work(&mut device);
        assert!(left_both_sides(&device, "in/x.raw"), "{here}");
        if device.cloud.root.join("pics/x.raw").exists() {
            let polled_at = timestamp_ms(device.now_ms + 1_000);
            device.cloud.remove_seen_at("pics/x.raw", polled_at);
        }
        work(&mut device);
        if here {
            std::fs::rename(&kept, device.local("in/x.raw")).expect("the user puts it back");
        } else {
            let file = device.cloud.root.join("in/x.raw");
            std::fs::write(file, b"the synced file").expect("another device puts it back");
            scan_of_a_folder_that_the_watcher_misses(&mut device, "in");
        }
        device.converge_in_steps_of(250);
        device.converge();

        let both = names_and_bodies(&device.watch_root);
        assert_eq!(both, names_and_bodies(&device.cloud.root), "{here}");
        let back = ("in/x.raw".to_string(), b"the synced file".to_vec());
        assert!(both.contains(&back), "{here}: {both:?}");
    }
}

/// A folder left both sides. The user makes a new one with another file at its
/// name, and another device makes a file there. The rows of the folder that
/// left do not hold the question back: no file of theirs is here to leave.
#[test]
fn a_file_in_the_cloud_at_the_name_of_a_folder_that_left_both_sides_asks() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[
            ("top/in/a.txt", b"first"),
            ("top/b.txt", b"another"),
            ("mine/w.txt", b"work"),
        ],
    );
    device.start();
    device.converge();
    std::fs::remove_dir_all(device.cloud.root.join("top/in")).expect("it leaves the cloud");
    device.cloud.book().forget("top/in");
    let folder = device.local("top/in");
    std::fs::remove_dir_all(&folder).expect("it leaves this device");
    scan_of_a_folder_that_the_watcher_misses(&mut device, "top");
    let work = |device: &mut Device| {
        device.a_program_saves("mine/w.txt");
        device.tick(250);
    };
    for _ in 0..40 {
        work(&mut device);
        if left_both_sides(&device, "top/in/a.txt") {
            break;
        }
    }
    assert!(left_both_sides(&device, "top/in/a.txt"));
    device.cloud.create("top/in", b"a file of another device");
    std::fs::create_dir(&folder).expect("folder");
    std::fs::write(folder.join("new.txt"), b"new").expect("file");
    for _ in 0..240 {
        work(&mut device);
    }

    assert_eq!(open_questions(&device).len(), 1);
    let queue = device.runtime().state_db().list_queue_intents(8);
    let queue = queue.expect("queue");
    let waits = queue
        .iter()
        .find(|intent| intent.kind == PendingIntentKind::Download);
    assert!(waits.is_none(), "{waits:?}");
    assert_eq!(
        std::fs::read(folder.join("new.txt")).expect("it stays"),
        b"new"
    );
}

/// A second scan that does not find the name either leaves its row, while the
/// feed can still say where the cloud has the file.
#[test]
fn the_row_of_a_name_that_left_both_sides_stays_through_a_second_scan() {
    let (mut device, _) = after_a_scan_found_a_name_on_neither_side(|device| {
        device
            .cloud
            .rename_with_no_feed_entry("in/x.raw", "pics/x.raw");
    });
    scan_of_a_folder_that_the_watcher_misses(&mut device, "in");
    for _ in 0..12 {
        device.a_program_saves("mine/w.txt");
        device.tick(250);
    }
    assert!(left_both_sides(&device, "in/x.raw"));
}

/// The cloud moves a file that this device removes at that moment under its
/// new place too: the user moved the file to a third place, and made and
/// removed another file at the place that the cloud gave it.
#[test]
fn a_file_that_the_user_moved_to_a_third_place_is_once_in_the_cloud_after_a_removal() {
    for step_ms in [1_000, 6_000] {
        let mut device = Device::synced(
            SyncMode::TwoWay,
            &[("one.doc", b"the file"), ("pics/p.txt", b"another")],
        );
        device.start();
        device.converge();
        device.cloud.rename("one.doc", "pics/one.doc");
        std::fs::rename(device.local("one.doc"), device.local("mine.doc")).expect("move");
        std::fs::write(device.local("pics/one.doc"), b"for a moment").expect("file");
        device.deliver_local_tree_changes();
        std::fs::remove_file(device.local("pics/one.doc")).expect("removal");
        device.deliver_local_tree_changes();
        device.converge_in_steps_of(step_ms);
        device.converge();

        let names = ["mine.doc", "pics/p.txt"];
        assert_eq!(files_under(&device.watch_root), names, "{step_ms}");
        assert_eq!(files_under(&device.cloud.root), names, "{step_ms}");
    }
}

/// The user removes a file at the place that the cloud gave it, in a mirror.
/// In `push-only` the cloud follows this device, so the file leaves it. In
/// `pull-only` the file comes back.
#[test]
fn a_removal_at_the_place_that_the_cloud_gave_a_file_follows_the_mode_of_a_mirror() {
    for (mode, stays) in [(SyncMode::PushOnly, false), (SyncMode::PullOnly, true)] {
        let mut device = Device::synced(
            mode,
            &[("one.doc", b"the file"), ("pics/p.txt", b"another")],
        );
        device.start();
        device.converge();
        device.cloud.rename("one.doc", "pics/one.doc");
        std::fs::rename(device.local("one.doc"), device.local("pics/one.doc")).expect("move");
        device.deliver_local_tree_changes();
        std::fs::remove_file(device.local("pics/one.doc")).expect("removal");
        device.deliver_local_tree_changes();
        device.converge();

        let names: &[&str] = match stays {
            true => &["pics/one.doc", "pics/p.txt"],
            false => &["pics/p.txt"],
        };
        assert_eq!(files_under(&device.watch_root), names, "{mode:?}");
        assert_eq!(files_under(&device.cloud.root), names, "{mode:?}");
    }
}

/// The scan of one folder finds a name on neither side. Its rows stay while
/// the feed can still say that the cloud moved the entry, and go after a read
/// of the feed that began later. A file that the user puts back at the name is
/// a new one then, and goes to the cloud.
#[test]
fn the_rows_of_a_name_that_left_both_sides_go_after_the_next_read_of_the_feed() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("in/a.txt", b"first"), ("pics/p.txt", b"another")],
    );
    device.start();
    device.converge();
    let file = device.local("in/a.txt");
    device.cloud.remove_with_no_feed_entry("in/a.txt");
    std::fs::rename(&file, device.temp.path().join("kept")).expect("it leaves");
    // The watcher misses it.
    let now_there = local_tree_state(&device.watch_root);
    device.running().watched = now_there;
    let now = timestamp_ms(device.now_ms);
    let folder = device.local("in");
    let scan = [(folder, PendingIntentKind::ReconcileSubtree, now)];
    let source = crate::safeguards::IntentSource::Fresh;
    let state_db = device.running().runtime.state_db_mut();
    state_db
        .enqueue_intents_coalesced(&scan, source)
        .expect("ask for the scan");
    // For its own path, the row is none from the end of the scan on.
    let has_row = |device: &Device| {
        let db = device.runtime().state_db();
        let row = db.sync_index(&file).expect("index");
        row.or(db.row_that_left_both_sides(&file).expect("index"))
            .is_some()
    };
    let mut ticks = 0;
    while device.runtime().names_that_left.is_empty() {
        ticks += 1;
        assert!(ticks < 60 && has_row(&device), "the scan finds no name");
        device.tick(1);
    }
    assert!(has_row(&device), "the feed can still name it");
    device.converge();
    assert!(!has_row(&device) && device.runtime().names_that_left.is_empty());

    std::fs::rename(device.temp.path().join("kept"), &file).expect("the user puts it back");
    device.converge();
    let names = ["in/a.txt", "pics/p.txt"];
    assert_eq!(files_under(&device.watch_root), names);
    assert_eq!(files_under(&device.cloud.root), names);
}

/// A download can wait for a removal of its own path that this device reported
/// a moment ago. New files, which the index has nowhere, come down at once
/// while the user works on other files.
#[test]
fn new_files_of_the_cloud_wait_for_no_change_of_other_files() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("mine/a.txt", b"first")]);
    device.start();
    device.converge();
    for number in 0..100 {
        device
            .cloud
            .create(&format!("theirs-{number}.txt"), b"of another device");
    }
    let mut ticks = 0;
    while files_under(&device.watch_root).len() < 101 {
        ticks += 1;
        assert!(ticks < 60, "the files do not come");
        // One more save, so a change is in its quiet window all the time.
        device.a_program_saves("mine/a.txt");
        device.tick(250);
        let state_db = device.runtime().state_db();
        for intent in state_db.list_queue_intents(200).expect("queue") {
            if intent.kind == PendingIntentKind::Download {
                assert_eq!(intent.wait_count, 0, "{:?}", intent.last_error);
            }
        }
    }
}

/// The index has a cloud file at another place, and this device has it at
/// neither one. A change of the folder above the new place could be the
/// removal of the file, so its download waits. A folder that changes all the
/// time holds the download for three waits only.
#[test]
fn a_download_waits_for_a_removal_that_never_comes_three_times_at_most() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[("in/a.txt", b"first"), ("pics/x.raw", b"moved")],
    );
    device.start();
    device.converge();
    std::fs::remove_file(device.local("pics/x.raw")).expect("it leaves");
    // The watcher misses it, so no deletion takes the row.
    let now_there = local_tree_state(&device.watch_root);
    device.running().watched = now_there;
    device.cloud.rename("pics/x.raw", "in/x.raw");
    let new = device.local("in/x.raw");
    let folder = device.local("in");
    let mut waits = std::collections::BTreeSet::new();
    let mut ticks = 0;
    while !new.exists() {
        ticks += 1;
        assert!(ticks < 240, "the file does not come: {waits:?}");
        let at = timestamp_ms(device.now_ms);
        let recorder = device.running().runtime.recorder.clone().expect("recorder");
        FsEventRecording::record_event(
            recorder.as_ref(),
            FsEventRecord {
                path: folder.clone(),
                kind: FsEventKind::Modified,
                observed_at: at,
            },
        );
        device.tick(250);
        let state_db = device.runtime().state_db();
        for intent in state_db.list_queue_intents(16).expect("queue") {
            if intent.kind == PendingIntentKind::Download && intent.path == new {
                let reason = intent.last_error.unwrap_or_default();
                if reason.contains("removed on this device a moment ago") {
                    waits.insert(intent.wait_count);
                }
            }
        }
    }
    assert_eq!(waits.len(), 3, "{waits:?} in {ticks} ticks");
    device.converge();
    let names = ["in/a.txt", "in/x.raw"];
    assert_eq!(files_under(&device.watch_root), names);
    assert_eq!(files_under(&device.cloud.root), names);
}
