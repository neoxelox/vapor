//! Loop-prevention self-write cache.
//!
//! Bidirectional sync must not react to its own writes: an upload echoes
//! back through the remote changes feed, and a downloaded file echoes
//! back through the local fs watcher. The daemon keeps two instances of
//! this cache: one keyed by remote path (suppressing feed echoes of
//! uploads / remote deletes) and one keyed by local path (suppressing
//! watcher echoes of downloads / local applies).
//!
//! Correlation follows `data-flow.md §Loop prevention`: the op-id tag is
//! the primary correlator; content hash is the fallback (with a cheap
//! size pre-check so the fallback never hashes a file that obviously
//! diverged). Eviction is LRU-on-insert; TTL expiry runs on the same 1s
//! cadence as throttle sampling. Bounds come from
//! `constants::self_write_cache` and may be tightened under memory
//! pressure but never below the documented floors:
//! loop-prevention is a safety guarantee, not an opportunistic feature.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_platform::fs_ops;
use vapor_shared::constants;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelfWriteKind {
    /// The daemon wrote content at this path (upload or local apply).
    Write,
    /// The daemon deleted this path (remote delete or local apply).
    Delete,
}

#[derive(Clone, Debug)]
struct SelfWriteRecord {
    kind: SelfWriteKind,
    op_id: Option<String>,
    content_hash: Option<String>,
    size_bytes: Option<u64>,
    modified_at: Option<SystemTime>,
    /// When anything of the file changed last, as the daemon left it
    /// ([`SelfWriteCache::note_as_left`]).
    changed_at: Option<SystemTime>,
    /// What tells the file from another one with its size and its date, from the
    /// same look.
    number: Option<u64>,
    expires_at: SystemTime,
}

/// A rename that the daemon made on this device: a file or a folder
/// that went from `from` to `to` in one step. The record ends one
/// debounce window after the watcher reported both paths, when what it
/// reports of the files in a folder is in, and at the latest at
/// `OWN_RENAME_MAX_MILLIS`. Memory pressure does not shorten it: a
/// rename is one record however many files the folder holds.
#[derive(Clone, Debug)]
struct OwnRename {
    from: PathBuf,
    to: PathBuf,
    from_reported: bool,
    to_reported: bool,
    /// The paths at and under `to` that were seen empty since. What is there
    /// now came later, and the rename did not put it there.
    left: BTreeSet<PathBuf>,
    ends_at: SystemTime,
}

/// A folder that the daemon removed on this device. No clock ends the record,
/// because a device that is busy or asleep reports the removal late: it ends one
/// debounce window after the watcher reported the path, or when something is at
/// the path again.
#[derive(Clone, Debug)]
struct OwnFolderRemoval {
    path: PathBuf,
    ends_at: Option<SystemTime>,
}

/// The most folders that the daemon removed and the watcher did not report yet. A
/// folder that leaves the list counts as removed by the user when its report comes.
const OWN_FOLDER_REMOVALS_MAX: usize = 1_000;

/// The most renames of the daemon that are remembered at one time. A
/// rename is one record however many files the folder holds.
const OWN_RENAMES_MAX: usize = 256;

#[derive(Debug)]
pub struct SelfWriteCache {
    entries: BTreeMap<String, SelfWriteRecord>,
    insertion_order: VecDeque<String>,
    /// The renames the daemon made on this device, oldest first. A
    /// watcher reports a rename of a folder as the folder that left
    /// and the folder that came, and some report each file in it.
    renames: VecDeque<OwnRename>,
    /// The folders that the daemon removed, oldest first.
    folder_removals: VecDeque<OwnFolderRemoval>,
    ttl: Duration,
    max_entries: usize,
    recorded_count: u64,
    suppressed_count: u64,
}

impl Default for SelfWriteCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SelfWriteCache {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            insertion_order: VecDeque::new(),
            renames: VecDeque::new(),
            folder_removals: VecDeque::new(),
            ttl: Duration::from_millis(constants::self_write_cache::DEFAULT_TTL_MILLIS),
            max_entries: constants::self_write_cache::MAX_ENTRIES,
            recorded_count: 0,
            suppressed_count: 0,
        }
    }

    /// Adjusts TTL and capacity (memory-pressure reaction).
    /// Values are clamped to the documented floors so loop prevention
    /// never degrades below its safety guarantee.
    pub fn set_bounds(&mut self, ttl: Duration, max_entries: usize) {
        let floor_ttl = Duration::from_millis(constants::self_write_cache::MIN_TTL_MILLIS);
        let ceiling_ttl = Duration::from_millis(constants::self_write_cache::DEFAULT_TTL_MILLIS);
        self.ttl = ttl.clamp(floor_ttl, ceiling_ttl);
        self.max_entries = max_entries.clamp(
            constants::self_write_cache::MIN_ENTRIES,
            constants::self_write_cache::MAX_ENTRIES,
        );
        while self.entries.len() > self.max_entries {
            self.evict_oldest();
        }
    }

    pub fn record_write(
        &mut self,
        key: impl Into<String>,
        op_id: Option<String>,
        content_hash: Option<String>,
        size_bytes: Option<u64>,
        modified_at: Option<SystemTime>,
        now: SystemTime,
    ) {
        self.insert(
            key.into(),
            SelfWriteRecord {
                kind: SelfWriteKind::Write,
                op_id,
                content_hash,
                size_bytes,
                modified_at,
                changed_at: None,
                number: None,
                expires_at: now + self.ttl,
            },
        );
    }

    /// Adds to the record of a write on this device the time of the last change
    /// of the file and its number, for a write that is over. A program that
    /// writes into the file right after it can set the old modification time,
    /// and not this one. A program that puts another file there gives it
    /// another number.
    pub fn note_as_left(&mut self, key: &str, file: &Path) {
        if let Some(record) = self.entries.get_mut(key) {
            let metadata = std::fs::symlink_metadata(file).ok();
            record.changed_at = (metadata.as_ref()).and_then(fs_ops::change_time);
            record.number = (metadata.as_ref()).and_then(fs_ops::number_of_a_file);
        }
    }

    pub fn record_delete(&mut self, key: impl Into<String>, now: SystemTime) {
        self.insert(
            key.into(),
            SelfWriteRecord {
                kind: SelfWriteKind::Delete,
                op_id: None,
                content_hash: None,
                size_bytes: None,
                modified_at: None,
                changed_at: None,
                number: None,
                expires_at: now + self.ttl,
            },
        );
    }

    /// Records that the daemon removed the folder `path` on this device.
    pub fn record_folder_removal(&mut self, path: &Path, now: SystemTime) {
        self.record_delete(path.to_string_lossy(), now);
        self.folder_removals.retain(|removal| removal.path != path);
        if self.folder_removals.len() >= OWN_FOLDER_REMOVALS_MAX {
            self.folder_removals.pop_front();
        }
        self.folder_removals.push_back(OwnFolderRemoval {
            path: path.to_path_buf(),
            ends_at: None,
        });
    }

    /// Whether the report that nothing is at `path` can be the one of a folder that
    /// the daemon removed, however late it comes. The caller knows whether something
    /// synced there since: then the report is about that.
    pub fn removed_the_folder(&mut self, path: &Path, now: SystemTime) -> bool {
        let window = Duration::from_millis(constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS);
        self.folder_removals
            .retain(|removal| removal.ends_at.is_none_or(|end| end > now));
        let mut removals = self.folder_removals.iter_mut();
        let Some(removal) = removals.find(|removal| removal.path == path) else {
            return false;
        };
        removal.ends_at.get_or_insert(now + window);
        true
    }

    /// Whether an observed write-shaped change at `key` is an echo of a
    /// write the daemon performed. Op-id equality is the primary
    /// correlator; content hash the fallback. A `None` observation on
    /// both correlators never matches: suppression must be positive
    /// evidence, not absence of evidence.
    pub fn matches_write(
        &mut self,
        key: &str,
        observed_op_id: Option<&str>,
        observed_content_hash: Option<&str>,
        now: SystemTime,
    ) -> bool {
        self.matches_write_checked(key, observed_op_id, observed_content_hash, None, None, now)
    }

    /// [`Self::matches_write`] with the observed object's size and
    /// mtime. An op-id tag survives an in-place edit (an append, a
    /// same-size rewrite), so the op-id alone says the object was once
    /// ours, not that it still holds what we wrote: when the record
    /// and the observation both carry a size or an mtime, they have to
    /// agree, at the millisecond the sync index keeps.
    pub fn matches_write_checked(
        &mut self,
        key: &str,
        observed_op_id: Option<&str>,
        observed_content_hash: Option<&str>,
        observed_size: Option<u64>,
        observed_modified_at: Option<SystemTime>,
        now: SystemTime,
    ) -> bool {
        let Some(record) = self.live_record(key, now) else {
            return false;
        };
        if record.kind != SelfWriteKind::Write {
            return false;
        }

        let size_agrees = match (record.size_bytes, observed_size) {
            (Some(recorded), Some(observed)) => recorded == observed,
            _ => true,
        };
        let mtime_agrees = match (record.modified_at, observed_modified_at) {
            (Some(recorded), Some(observed)) => same_millisecond(recorded, observed),
            _ => true,
        };
        let op_id_match = match (record.op_id.as_deref(), observed_op_id) {
            (Some(recorded), Some(observed)) => recorded == observed && size_agrees && mtime_agrees,
            _ => false,
        };
        // Another hash is another text, also with the tag, the size, and the date
        // of ours: a program can set them all.
        let matched = match (record.content_hash.as_deref(), observed_content_hash) {
            (Some(recorded), Some(observed)) => recorded == observed,
            _ => op_id_match,
        };
        if matched {
            self.suppressed_count += 1;
        }
        matched
    }

    /// Whether the row of the file at `key` holds the content that the daemon wrote
    /// there. When it holds another one, another file or another version had the name
    /// since, and the record says nothing about what is there now, also when it looks
    /// the same. With a hash that is not known, in the record or in the row (an empty
    /// one), the answer is no: the change gets a look, and that look records the hash.
    pub fn is_of_the_row(&self, key: &str, content_hash_of_the_row: &str) -> bool {
        let recorded = self.entries.get(key);
        let hash = recorded.and_then(|record| record.content_hash.as_deref());
        hash.is_some_and(|hash| !hash.is_empty() && hash == content_hash_of_the_row)
    }

    /// Whether the file at `key`, with `metadata`, is still what the daemon
    /// wrote there: by the size and the modification time that the write
    /// recorded, and no read of the file. A record without a modification time
    /// never matches, and neither does another file. The number is known for
    /// each volume here: one that keeps it for some seconds only is good enough.
    /// `was_written`: a report says that somebody wrote into the file, so the
    /// time of the last change counts too. A tag changes that time and no
    /// content.
    pub fn is_as_written(
        &self,
        key: &str,
        metadata: &std::fs::Metadata,
        was_written: bool,
        now: SystemTime,
    ) -> bool {
        let changed_at = fs_ops::change_time(metadata);
        let number = fs_ops::number_of_a_file(metadata);
        self.live_record(key, now).is_some_and(|record| {
            let is_another_file =
                (record.number.zip(number)).is_some_and(|(known, found)| known != found);
            record.kind == SelfWriteKind::Write
                && !is_another_file
                && record.size_bytes == Some(metadata.len())
                && matches!(
                    (record.modified_at, metadata.modified().ok()),
                    (Some(recorded), Some(observed)) if same_millisecond(recorded, observed)
                )
                && (!was_written || record.changed_at.is_none() || record.changed_at == changed_at)
        })
    }

    /// [`Self::is_as_written`] for a report of the watcher, which counts.
    pub fn suppresses_a_report(
        &mut self,
        key: &str,
        metadata: &std::fs::Metadata,
        was_written: bool,
        now: SystemTime,
    ) -> bool {
        let matched = self.is_as_written(key, metadata, was_written, now);
        if matched {
            self.suppressed_count += 1;
        }
        matched
    }

    /// The expected size of the daemon's own write at `key`, when a
    /// live write record exists. Callers use it as the cheap pre-check
    /// before paying for a content hash in the fallback path.
    pub fn expected_write_size(&self, key: &str, now: SystemTime) -> Option<u64> {
        let record = self.entries.get(key)?;
        if record.expires_at <= now || record.kind != SelfWriteKind::Write {
            return None;
        }
        record.size_bytes
    }

    /// Whether a live write record exists for `key` at all (used to
    /// decide whether the hash fallback is worth computing).
    pub fn has_write_record(&self, key: &str, now: SystemTime) -> bool {
        self.entries
            .get(key)
            .is_some_and(|record| record.expires_at > now && record.kind == SelfWriteKind::Write)
    }

    /// Whether an observed deletion at `key` is an echo of a delete the
    /// daemon performed. Deletes correlate by path + recency: the
    /// deleted object no longer exists, so there is nothing to read an
    /// op-id from.
    pub fn matches_delete(&mut self, key: &str, now: SystemTime) -> bool {
        let Some(record) = self.live_record(key, now) else {
            return false;
        };
        let matched = record.kind == SelfWriteKind::Delete;
        if matched {
            self.suppressed_count += 1;
        }
        matched
    }

    /// Drops the delete record of `key`, if it has one. The caller saw
    /// the path present again: whoever made it is not the daemon's
    /// delete, so a later removal of it is a real one. A delete record
    /// that stayed would match that removal for the rest of its life.
    pub fn forget_delete(&mut self, key: &str) {
        self.forget(key, SelfWriteKind::Delete);
        self.folder_removals
            .retain(|removal| removal.path != Path::new(key));
    }

    /// The daemon put a file or a folder at `path`, so each folder above it is there too.
    /// A deletion that the daemon made at one of these names is over. The watcher can tell
    /// of the new folder and of its removal by the user in one report, and nobody sees the
    /// folder in between.
    pub fn note_put(&mut self, path: &Path) {
        for place in path.ancestors() {
            self.forget_delete(&place.to_string_lossy());
        }
    }

    /// The daemon put a whole folder at `path`. What it removed before in the folder that
    /// had this name is over where the new folder has the same path. The other records
    /// stay: the report of such a removal can still come.
    fn note_put_with_all_in_it(&mut self, path: &Path) {
        self.note_put(path);
        let is_there = |path: &Path| {
            std::fs::symlink_metadata(path).is_ok() && crate::name_collision::exactly_present(path)
        };
        self.forget_all_under(&path.to_string_lossy(), |key, kind| {
            kind == SelfWriteKind::Delete && is_there(Path::new(key))
        });
        self.folder_removals
            .retain(|removal| !(removal.path.starts_with(path) && is_there(&removal.path)));
    }

    /// Drops each record under the folder `key` that `is_over`.
    fn forget_all_under(&mut self, key: &str, is_over: impl Fn(&str, SelfWriteKind) -> bool) {
        let under = format!("{key}{}", std::path::MAIN_SEPARATOR);
        let over: Vec<String> = (self.entries.range(under.clone()..))
            .take_while(|(key, _)| key.starts_with(&under))
            .filter(|(key, record)| is_over(key, record.kind))
            .map(|(key, _)| key.clone())
            .collect();
        if over.is_empty() {
            return;
        }
        for key in &over {
            self.entries.remove(key);
        }
        (self.insertion_order).retain(|key| self.entries.contains_key(key));
    }

    /// The caller saw that nothing is at `path` any more, so nothing is under it
    /// either. What comes there later is no write and no rename of the daemon,
    /// also when it looks the same: a file that the user puts back from the trash
    /// has its old size and date.
    pub fn note_left(&mut self, path: &Path) {
        let key = path.to_string_lossy();
        self.forget(&key, SelfWriteKind::Write);
        self.forget_all_under(&key, |_, kind| kind == SelfWriteKind::Write);
        for rename in &mut self.renames {
            if path.starts_with(&rename.to) {
                rename.left.insert(path.to_path_buf());
            } else if rename.to.starts_with(path) {
                rename.left.insert(rename.to.clone());
            }
        }
    }

    fn forget(&mut self, key: &str, kind: SelfWriteKind) {
        if (self.entries.get(key)).is_some_and(|record| record.kind == kind) {
            self.entries.remove(key);
            self.insertion_order.retain(|recorded| recorded != key);
        }
    }

    /// Records that the daemon renamed the file or the folder `from`
    /// to `to` on this device.
    pub fn record_rename(&mut self, from: &Path, to: &Path, now: SystemTime) {
        self.recorded_count += 1;
        self.note_put_with_all_in_it(to);
        if self.renames.len() >= OWN_RENAMES_MAX {
            self.renames.pop_front();
        }
        self.renames.push_back(OwnRename {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            from_reported: false,
            to_reported: false,
            left: BTreeSet::new(),
            ends_at: now
                + Duration::from_millis(constants::self_write_cache::OWN_RENAME_MAX_MILLIS),
        });
    }

    /// Notes that the watcher reported `path`. A rename whose two paths
    /// were both reported ends one debounce window later.
    pub fn note_reported(&mut self, path: &Path, now: SystemTime) {
        let window = Duration::from_millis(constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS);
        for rename in self
            .renames
            .iter_mut()
            .filter(|rename| rename.ends_at > now)
        {
            rename.from_reported |= path == rename.from;
            rename.to_reported |= path == rename.to;
            if rename.from_reported && rename.to_reported {
                rename.ends_at = rename.ends_at.min(now + window);
            }
        }
    }

    /// Whether the daemon made a rename that is still remembered.
    pub fn remembers_a_rename(&self) -> bool {
        !self.renames.is_empty()
    }

    /// Where `path` is now, when a rename of the daemon took it away:
    /// `path` is the old path of such a rename, or lies under it. The
    /// newest rename answers.
    pub fn new_path_after_own_rename(&self, path: &Path, now: SystemTime) -> Option<PathBuf> {
        self.renames
            .iter()
            .rev()
            .filter(|rename| rename.ends_at > now)
            .find_map(|rename| {
                let below = path.strip_prefix(&rename.from).ok()?;
                Some(if below.as_os_str().is_empty() {
                    rename.to.clone()
                } else {
                    rename.to.join(below)
                })
            })
    }

    /// The new path of a rename of the daemon that `path` is, or lies
    /// under. `None` when that place was seen empty since. The caller decides
    /// whether what is there now is still what the rename put there.
    pub fn own_rename_that_made(&self, path: &Path, now: SystemTime) -> Option<&Path> {
        self.renames
            .iter()
            .rev()
            .find(|rename| rename.ends_at > now && path.starts_with(&rename.to))
            .filter(|rename| !path.ancestors().any(|above| rename.left.contains(above)))
            .map(|rename| rename.to.as_path())
    }

    /// Counts one event that was dropped as the report of a rename the
    /// daemon made.
    pub fn note_suppressed(&mut self) {
        self.suppressed_count += 1;
    }

    /// TTL sweep; runs on the 1s throttle-sampling cadence.
    pub fn purge_expired(&mut self, now: SystemTime) {
        self.renames.retain(|rename| rename.ends_at > now);
        let expired: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, record)| record.expires_at <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            self.entries.remove(&key);
        }
        self.insertion_order
            .retain(|key| self.entries.contains_key(key));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn recorded_count(&self) -> u64 {
        self.recorded_count
    }

    /// Total suppressions performed: surfaced in diagnostics so loop
    /// prevention is observable (`data-flow.md §Loop prevention`).
    pub fn suppressed_count(&self) -> u64 {
        self.suppressed_count
    }

    fn live_record(&self, key: &str, now: SystemTime) -> Option<&SelfWriteRecord> {
        self.entries
            .get(key)
            .filter(|record| record.expires_at > now)
    }

    fn insert(&mut self, key: String, record: SelfWriteRecord) {
        self.recorded_count += 1;
        if self.entries.insert(key.clone(), record).is_none() {
            self.insertion_order.push_back(key);
        } else {
            // Refresh recency for LRU-on-insert semantics.
            self.insertion_order.retain(|existing| existing != &key);
            self.insertion_order.push_back(key);
        }
        while self.entries.len() > self.max_entries {
            self.evict_oldest();
        }
    }

    fn evict_oldest(&mut self) {
        if let Some(oldest) = self.insertion_order.pop_front() {
            self.entries.remove(&oldest);
        }
    }
}

/// Mtimes compare at the millisecond, the precision the sync index
/// stores; a raw comparison would fail on the nanoseconds a
/// filesystem keeps and a serialized record drops.
fn same_millisecond(left: SystemTime, right: SystemTime) -> bool {
    let millis = |time: SystemTime| {
        time.duration_since(SystemTime::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .ok()
    };
    millis(left).is_some() && millis(left) == millis(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(1_750_000_000_000 + ms)
    }

    /// The clock ends no record of a folder that the daemon removed: a device that slept
    /// reports it late. The report does, and so does anything that is there again.
    #[test]
    fn the_removal_of_a_folder_is_known_until_it_is_reported() {
        let folder = Path::new("/home/sam/Sync/odd");
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let mut cache = SelfWriteCache::new();
        cache.record_folder_removal(folder, at(0));
        cache.purge_expired(at(40_000));
        assert!(!cache.removed_the_folder(Path::new("/home/sam/Sync/other"), at(40_000)));
        assert!(
            cache.removed_the_folder(folder, at(40_000)),
            "a late report"
        );
        assert!(
            cache.removed_the_folder(folder, at(40_001)),
            "the same burst"
        );
        assert!(
            !cache.removed_the_folder(folder, at(40_100)),
            "a later removal"
        );

        for there_again in [folder.to_path_buf(), folder.join("sub/new.txt")] {
            cache.record_folder_removal(folder, at(50_000));
            cache.note_put(&there_again);
            assert!(
                !cache.removed_the_folder(folder, at(50_001)),
                "{there_again:?} was there"
            );
        }

        let temp = tempfile::TempDir::new().expect("temp dir");
        let [taken, gone] = ["pack/sub", "pack/old"].map(|name| temp.path().join(name));
        std::fs::create_dir_all(&taken).expect("folders");
        for removed in [&taken, &gone] {
            cache.record_folder_removal(removed, at(50_000));
        }
        cache.record_rename(
            &temp.path().join("later"),
            &temp.path().join("pack"),
            at(50_001),
        );
        assert!(
            !cache.removed_the_folder(&taken, at(50_002)),
            "a renamed folder brought it"
        );
        assert!(
            cache.removed_the_folder(&gone, at(50_002)),
            "its report can still come"
        );

        for count in 0..=OWN_FOLDER_REMOVALS_MAX {
            cache.record_folder_removal(&folder.join(count.to_string()), at(60_000));
        }
        assert!(
            !cache.removed_the_folder(&folder.join("0"), at(60_000)),
            "the oldest"
        );
        assert!(cache.removed_the_folder(&folder.join("1"), at(60_000)));
    }

    #[test]
    fn op_id_is_the_primary_write_correlator() {
        let mut cache = SelfWriteCache::new();
        cache.record_write(
            "docs/a.txt",
            Some("op-1".into()),
            None,
            Some(10),
            None,
            ts(0),
        );

        assert!(cache.matches_write("docs/a.txt", Some("op-1"), None, ts(100)));
        assert!(!cache.matches_write("docs/a.txt", Some("op-other"), None, ts(100)));
        assert_eq!(cache.suppressed_count(), 1);
    }

    #[test]
    fn content_hash_is_the_fallback_correlator() {
        let mut cache = SelfWriteCache::new();
        cache.record_write(
            "docs/a.txt",
            Some("op-1".into()),
            Some("hash-x".into()),
            None,
            None,
            ts(0),
        );

        // Third-party tool rewrote the same bytes: no op-id, same hash.
        assert!(cache.matches_write("docs/a.txt", None, Some("hash-x"), ts(100)));
        assert!(!cache.matches_write("docs/a.txt", None, Some("hash-y"), ts(100)));
    }

    #[test]
    fn op_id_match_needs_the_size_and_mtime_to_agree() {
        let mut cache = SelfWriteCache::new();
        cache.record_write(
            "docs/a.txt",
            Some("op-1".into()),
            Some("hash-1".into()),
            Some(10),
            Some(ts(0)),
            ts(0),
        );
        assert!(cache.matches_write_checked(
            "docs/a.txt",
            Some("op-1"),
            None,
            Some(10),
            Some(ts(0)),
            ts(100)
        ));
        // An append kept the tag and grew the object.
        assert!(!cache.matches_write_checked(
            "docs/a.txt",
            Some("op-1"),
            None,
            Some(14),
            Some(ts(0)),
            ts(100)
        ));
        // A same-size rewrite kept the tag and moved the mtime.
        assert!(!cache.matches_write_checked(
            "docs/a.txt",
            Some("op-1"),
            None,
            Some(10),
            Some(ts(50)),
            ts(100)
        ));
        // A feed without metadata still matches on the op-id alone.
        assert!(cache.matches_write_checked("docs/a.txt", Some("op-1"), None, None, None, ts(100)));
        // Another hash is another text, whatever else agrees.
        for (hash, is_ours) in [("hash-1", true), ("hash-2", false)] {
            let (size, date) = (Some(10), Some(ts(0)));
            let found = cache.matches_write_checked(
                "docs/a.txt",
                Some("op-1"),
                Some(hash),
                size,
                date,
                ts(100),
            );
            assert_eq!(found, is_ours, "{hash}");
        }
    }

    #[test]
    fn absence_of_evidence_never_suppresses() {
        let mut cache = SelfWriteCache::new();
        cache.record_write(
            "docs/a.txt",
            Some("op-1".into()),
            Some("hash-x".into()),
            None,
            None,
            ts(0),
        );
        assert!(!cache.matches_write("docs/a.txt", None, None, ts(100)));
        assert_eq!(cache.suppressed_count(), 0);
    }

    #[test]
    fn a_delete_record_goes_when_the_path_is_seen_again_and_a_write_record_stays() {
        let mut cache = SelfWriteCache::new();
        cache.record_delete("gone.txt", ts(0));
        assert!(cache.matches_delete("gone.txt", ts(1_000)));
        // Seen again: the next removal at this path is not the daemon's.
        cache.forget_delete("gone.txt");
        assert!(!cache.matches_delete("gone.txt", ts(2_000)));
        assert!(cache.is_empty());

        cache.record_write(
            "kept.txt",
            Some("op-1".to_string()),
            None,
            Some(4),
            None,
            ts(0),
        );
        cache.forget_delete("kept.txt");
        assert!(cache.has_write_record("kept.txt", ts(1_000)));
    }

    #[test]
    fn a_write_record_goes_when_the_path_is_seen_empty_and_a_delete_record_stays() {
        let mut cache = SelfWriteCache::new();
        let folder = Path::new("in");
        let key = |name: &str| folder.join(name).to_string_lossy().into_owned();
        for name in ["put-back.txt", &key("a.txt"), "in.txt"] {
            cache.record_write(name, None, None, Some(4), Some(ts(1)), ts(0));
        }
        cache.record_delete("gone.txt", ts(0));
        cache.record_delete(key("gone.txt"), ts(0));
        for left in ["put-back.txt", "gone.txt", "in"] {
            cache.note_left(Path::new(left));
        }
        assert!(!cache.has_write_record("put-back.txt", ts(1_000)));
        assert!(cache.matches_delete("gone.txt", ts(1_000)));
        // Nothing is under a folder that left, and a name that only starts like
        // the folder is another entry.
        assert!(!cache.has_write_record(&key("a.txt"), ts(1_000)));
        assert!(cache.matches_delete(&key("gone.txt"), ts(1_000)));
        assert!(cache.has_write_record("in.txt", ts(1_000)));
    }

    #[test]
    fn deletes_match_by_path_within_ttl() {
        let mut cache = SelfWriteCache::new();
        cache.record_delete("docs/gone.txt", ts(0));
        assert!(cache.matches_delete("docs/gone.txt", ts(100)));
        assert!(!cache.matches_delete("docs/other.txt", ts(100)));
        // A write record must not suppress a delete observation.
        cache.record_write("docs/w.txt", Some("op".into()), None, None, None, ts(0));
        assert!(!cache.matches_delete("docs/w.txt", ts(100)));
    }

    #[test]
    fn ttl_expiry_stops_suppression() {
        let mut cache = SelfWriteCache::new();
        cache.record_write("docs/a.txt", Some("op-1".into()), None, None, None, ts(0));

        let past_ttl = ts(constants::self_write_cache::DEFAULT_TTL_MILLIS + 1);
        assert!(!cache.matches_write("docs/a.txt", Some("op-1"), None, past_ttl));

        cache.purge_expired(past_ttl);
        assert!(cache.is_empty());
    }

    #[test]
    fn lru_eviction_keeps_the_cache_bounded() {
        let mut cache = SelfWriteCache::new();
        cache.set_bounds(
            Duration::from_millis(constants::self_write_cache::DEFAULT_TTL_MILLIS),
            constants::self_write_cache::MIN_ENTRIES,
        );
        for index in 0..(constants::self_write_cache::MIN_ENTRIES + 5) {
            cache.record_write(
                format!("f-{index}"),
                Some(format!("op-{index}")),
                None,
                None,
                None,
                ts(0),
            );
        }
        assert_eq!(cache.len(), constants::self_write_cache::MIN_ENTRIES);
        // The oldest entries were evicted.
        assert!(!cache.matches_write("f-0", Some("op-0"), None, ts(1)));
        let newest = format!("f-{}", constants::self_write_cache::MIN_ENTRIES + 4);
        let newest_op = format!("op-{}", constants::self_write_cache::MIN_ENTRIES + 4);
        assert!(cache.matches_write(&newest, Some(&newest_op), None, ts(1)));
    }

    #[test]
    fn bounds_clamp_to_documented_floors() {
        let mut cache = SelfWriteCache::new();
        cache.set_bounds(Duration::from_millis(1), 1);
        cache.record_write("a", Some("op".into()), None, None, None, ts(0));
        // Even with an aggressive request, the floor TTL keeps the
        // record alive within MIN_TTL_MILLIS.
        assert!(cache.matches_write(
            "a",
            Some("op"),
            None,
            ts(constants::self_write_cache::MIN_TTL_MILLIS - 1)
        ));
    }

    #[test]
    fn a_rename_of_the_daemon_answers_for_its_two_paths_until_its_report_is_in() {
        let mut cache = SelfWriteCache::new();
        let (old_path, new_path) = (Path::new("/root/Photos"), Path::new("/root/Pictures"));
        cache.record_rename(old_path, new_path, ts(0));

        assert_eq!(
            cache.new_path_after_own_rename(old_path, ts(1)),
            Some(new_path.to_path_buf())
        );
        assert_eq!(
            cache.new_path_after_own_rename(Path::new("/root/Photos/2026/a.jpg"), ts(1)),
            Some(PathBuf::from("/root/Pictures/2026/a.jpg"))
        );
        assert_eq!(
            cache.own_rename_that_made(Path::new("/root/Pictures/2026/a.jpg"), ts(1)),
            Some(new_path)
        );
        // A name that only starts like the folder is another entry.
        assert_eq!(
            cache.new_path_after_own_rename(Path::new("/root/Photos.txt"), ts(1)),
            None
        );
        assert_eq!(
            cache.own_rename_that_made(Path::new("/root/Pictures.txt"), ts(1)),
            None
        );

        // A watcher can report a rename late: with no report, the record
        // outlives a write record.
        let late = constants::self_write_cache::DEFAULT_TTL_MILLIS + 1;
        assert_eq!(
            cache.new_path_after_own_rename(old_path, ts(late)),
            Some(new_path.to_path_buf())
        );
        // It ends one debounce window after the watcher reported both
        // paths, and not after one of them.
        let window = constants::engine::MAX_DEBOUNCE_WINDOW_MILLIS;
        cache.note_reported(old_path, ts(late));
        assert_eq!(
            cache.own_rename_that_made(new_path, ts(late + window)),
            Some(new_path)
        );
        cache.note_reported(new_path, ts(late));
        assert_eq!(
            cache.own_rename_that_made(new_path, ts(late + window - 1)),
            Some(new_path)
        );
        assert_eq!(
            cache.new_path_after_own_rename(old_path, ts(late + window)),
            None
        );
        cache.purge_expired(ts(late + window));
        assert!(cache.renames.is_empty());
    }

    #[test]
    fn a_folder_that_takes_a_name_ends_the_deletions_of_the_paths_that_it_has() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let folder = temp.path().join("pack");
        std::fs::create_dir_all(folder.join("sub")).expect("folders");
        std::fs::write(folder.join("sub/a.txt"), b"a").expect("file");
        let mut cache = SelfWriteCache::new();
        let key = |name: &str| {
            let path: std::path::PathBuf = name.split('/').collect();
            temp.path().join(path).to_string_lossy().into_owned()
        };
        // Of the folder that had the name, and of one whose name begins alike.
        let removed = ["pack", "pack/sub", "pack/sub/a.txt", "pack/sub/old.txt"];
        for name in removed.into_iter().chain(["pack-2"]) {
            cache.record_delete(key(name), ts(0));
        }

        cache.record_rename(&temp.path().join("later"), &folder, ts(1));

        let still_vapors = |name: &&str| cache.matches_delete(&key(name), ts(2));
        let left: Vec<_> = removed.into_iter().filter(still_vapors).collect();
        assert_eq!(left, ["pack/sub/old.txt"], "its report can still come");
        assert!(cache.matches_delete(&key("pack-2"), ts(2)));
    }

    #[test]
    fn what_comes_to_a_place_that_was_seen_empty_is_no_rename_of_the_daemon() {
        let folder = Path::new("/root/Pictures");
        let (old_path, year) = (Path::new("/root/Photos"), folder.join("2026"));
        for (left, still_the_daemons) in [
            (
                year.as_path(),
                vec![folder.to_path_buf(), folder.join("b.jpg")],
            ),
            (folder, vec![]),
            (Path::new("/root"), vec![]),
        ] {
            let mut cache = SelfWriteCache::new();
            cache.record_rename(old_path, folder, ts(0));
            cache.note_left(left);
            for path in [folder, &folder.join("b.jpg"), &year, &year.join("a.jpg")] {
                assert_eq!(
                    cache.own_rename_that_made(path, ts(1)).is_some(),
                    still_the_daemons.iter().any(|own| own == path),
                    "{left:?} left: {path:?}"
                );
            }
            // A late word about the old name still finds the new one.
            assert_eq!(
                cache.new_path_after_own_rename(old_path, ts(1)).as_deref(),
                Some(folder)
            );
            // The next rename of the daemon to the same place is its own again.
            cache.record_rename(Path::new("/root/Other"), folder, ts(2));
            assert_eq!(cache.own_rename_that_made(&year, ts(3)), Some(folder));
        }
    }

    #[test]
    fn a_rename_whose_report_never_comes_ends_at_the_cap() {
        let mut cache = SelfWriteCache::new();
        // Memory pressure shortens the life of a write record, not the
        // one of a rename.
        cache.set_bounds(
            Duration::from_millis(constants::self_write_cache::MIN_TTL_MILLIS),
            constants::self_write_cache::MIN_ENTRIES,
        );
        let (old_path, new_path) = (Path::new("/root/Photos"), Path::new("/root/Pictures"));
        cache.record_rename(old_path, new_path, ts(0));
        cache.note_reported(new_path, ts(1));

        let cap = constants::self_write_cache::OWN_RENAME_MAX_MILLIS;
        assert_eq!(
            cache.own_rename_that_made(new_path, ts(cap - 1)),
            Some(new_path)
        );
        assert_eq!(cache.new_path_after_own_rename(old_path, ts(cap)), None);
    }

    #[test]
    fn size_precheck_helper_reports_expected_write_size() {
        let mut cache = SelfWriteCache::new();
        cache.record_write(
            "docs/a.txt",
            Some("op".into()),
            None,
            Some(1234),
            None,
            ts(0),
        );
        assert_eq!(cache.expected_write_size("docs/a.txt", ts(1)), Some(1234));
        assert!(cache.has_write_record("docs/a.txt", ts(1)));
        assert_eq!(cache.expected_write_size("docs/missing.txt", ts(1)), None);
    }
}
