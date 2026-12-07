//! The end of a compared deletion in a cloud folder on a disk.
//!
//! A compared deletion moves its file into the trash of the cloud
//! folder, compares what went with what the engine saw, and puts a
//! file that is not the one compared back. A put-back that fails, or a
//! stop in between, leaves the file in the trash, where no listing
//! shows it. So the deletion leaves a record before the move
//! ([`crate::deletion_checks`]), and a changes poll ends the
//! comparison of each record that is left. An object that no listing
//! shows, which the user said goes, leaves the same kind of record,
//! compared with what the question named.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::{
    FilesystemProvider, cloud_trash_root, hex_of, holds_what_was_seen, marker_identity,
    remove_empty_trash_folders, unlisted_object,
};
use crate::deletion_checks::{self, DeletionRecord, OpenCheck};
use crate::{DeleteOutcome, ProviderError, RemoteEntry, RemoteEntryKind, RemotePath};

/// What the daemon stores for one compared deletion of a file, and
/// for one object that no listing shows that the user said goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum DiskDeletion {
    DeletionCheck(TakenOut),
    UnlistedCheck(TakenUnlisted),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TakenOut {
    /// The cloud folder the deletion was in.
    root: String,
    /// The identity in the root marker of that folder, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_id: Option<String>,
    path: String,
    /// Where the file is in the trash, under the cloud folder. Unset
    /// until the file is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place: Option<String>,
    /// What the engine saw: the size, and the modification time in
    /// whole seconds and nanoseconds since the Unix epoch.
    size: u64,
    modified_s: u64,
    modified_ns: u32,
    /// Whether the trash keeps what a deletion removes. With the trash
    /// off, a file that was the one compared is removed from it.
    keep: bool,
    noted_at_ms: u64,
}

/// An object that no listing shows, which a `remove` answer took out
/// of its folder: the name keeps its bytes, which need not be text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TakenUnlisted {
    /// The cloud folder the object was in.
    root: String,
    /// The identity in the root marker of that folder, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root_id: Option<String>,
    /// The sync path of the folder that held the object.
    folder: String,
    /// The bytes of the name, as hex.
    name: String,
    /// The folder of the trash, under the cloud folder, that holds the
    /// object under its name. Unset until the object is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place: Option<String>,
    /// What the question named: the kind, the size of a file, and the
    /// modification time in milliseconds since the Unix epoch.
    directory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    modified_at_ms: u64,
    keep: bool,
    noted_at_ms: u64,
    /// The folder and the name as text, for the log.
    path: String,
}

impl DeletionRecord for DiskDeletion {
    /// Each deletion takes out an object of its own, to a place of its
    /// own in the trash.
    fn object(&self) -> Option<&str> {
        None
    }

    fn path(&self) -> &str {
        match self {
            Self::DeletionCheck(taken) => &taken.path,
            Self::UnlistedCheck(taken) => &taken.path,
        }
    }

    fn noted_at_ms(&self) -> u64 {
        match self {
            Self::DeletionCheck(taken) => taken.noted_at_ms,
            Self::UnlistedCheck(taken) => taken.noted_at_ms,
        }
    }
}

impl DiskDeletion {
    /// The cloud folder of the deletion, and the identity in its root
    /// marker.
    fn root(&self) -> (&str, Option<&str>) {
        match self {
            Self::DeletionCheck(taken) => (&taken.root, taken.root_id.as_deref()),
            Self::UnlistedCheck(taken) => (&taken.root, taken.root_id.as_deref()),
        }
    }

    /// Where the object is in the trash, under the cloud folder.
    fn place(&self) -> Option<&str> {
        match self {
            Self::DeletionCheck(taken) => taken.place.as_deref(),
            Self::UnlistedCheck(taken) => taken.place.as_deref(),
        }
    }
}

impl TakenOut {
    fn seen(&self, path: &RemotePath) -> RemoteEntry {
        RemoteEntry {
            path: path.clone(),
            kind: RemoteEntryKind::File,
            size_bytes: self.size,
            modified_at: SystemTime::UNIX_EPOCH + Duration::new(self.modified_s, self.modified_ns),
            content_hash: None,
            op_id: None,
            id: None,
        }
    }
}

/// Whether the comparison runs in the deletion, or in a poll after a
/// deletion whose comparison did not end.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum When {
    InTheDeletion,
    AfterALostEnd,
}

impl FilesystemProvider {
    /// Opens the check of the compared deletion of the file at `path`
    /// under the cloud folder `root`, before the file leaves its name.
    pub(super) fn open_deletion_check(
        &self,
        root: &Path,
        path: &RemotePath,
        seen: &RemoteEntry,
        keep: bool,
    ) -> io::Result<OpenCheck<DiskDeletion>> {
        let modified = seen
            .modified_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let record = DiskDeletion::DeletionCheck(TakenOut {
            root: root.to_string_lossy().into_owned(),
            root_id: self
                .held_identity
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .found
                .clone(),
            path: path.as_str().to_string(),
            place: None,
            size: seen.size_bytes,
            modified_s: modified.as_secs(),
            modified_ns: modified.subsec_nanos(),
            keep,
            noted_at_ms: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
        });
        OpenCheck::begin(&self.deletions, record).map_err(|error| io::Error::other(error.message))
    }

    /// Notes in the record of `check` where the file is in the trash.
    pub(super) fn note_the_place(check: &mut OpenCheck<DiskDeletion>, root: &Path, taken: &Path) {
        let record = match check.record().clone() {
            DiskDeletion::DeletionCheck(mut record) => {
                record.place = taken
                    .strip_prefix(root)
                    .ok()
                    .map(|place| place.to_string_lossy().into_owned());
                DiskDeletion::DeletionCheck(record)
            }
            // The folder of the trash that holds the object is a sync
            // path under a day of the trash, so it is text. The name
            // is in the record already.
            DiskDeletion::UnlistedCheck(mut record) => {
                record.place = taken
                    .parent()
                    .and_then(|holder| holder.strip_prefix(root).ok())
                    .and_then(Path::to_str)
                    .map(str::to_string);
                DiskDeletion::UnlistedCheck(record)
            }
        };
        check.update(record);
    }

    /// Opens the check of the removal of `named`, an object in the
    /// folder `folder` that no listing shows, before it leaves its
    /// name.
    pub(super) fn open_unlisted_check(
        &self,
        root: &Path,
        folder: &RemotePath,
        named: &crate::UnlistedObject,
        keep: bool,
    ) -> io::Result<OpenCheck<DiskDeletion>> {
        let record = DiskDeletion::UnlistedCheck(TakenUnlisted {
            root: root.to_string_lossy().into_owned(),
            root_id: self
                .held_identity
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .found
                .clone(),
            folder: folder.as_str().to_string(),
            name: named.id.clone(),
            place: None,
            directory: named.folder,
            size: named.size,
            modified_at_ms: named.modified_at_ms,
            keep,
            noted_at_ms: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
            path: format!("{}/{}", folder.as_str(), named.name),
        });
        OpenCheck::begin(&self.deletions, record).map_err(|error| io::Error::other(error.message))
    }

    /// Gives the file at `taken` its name `resolved` back, and
    /// replaces nothing. When a newer file has the name, the file
    /// becomes a copy next to it, as a version that a write replaced
    /// unseen does.
    pub(super) fn put_back(
        &self,
        taken: &Path,
        resolved: &Path,
        when: When,
    ) -> io::Result<DeleteOutcome> {
        if let Some(folder) = resolved.parent() {
            // The folder can be gone by now: it held this one file.
            fs::create_dir_all(folder)?;
        }
        match vapor_platform::fs_ops::atomic_noclobber_rename(taken, resolved) {
            Ok(()) => crate::logging::info(
                match when {
                    When::InTheDeletion => {
                        "Put a cloud file back: it is not the file that the deletion compared"
                    }
                    When::AfterALostEnd => {
                        "Put a cloud file back after a deletion whose comparison did not end: it is not the file that the deletion compared"
                    }
                },
                &[("path", resolved.display().to_string())],
            ),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let kept_at = super::keep_replaced_version(taken, resolved, self.caps.as_ref())?;
                crate::logging::info(
                    "Kept a cloud file that a deletion took out and did not compare as a copy next to its name: a newer file has the name",
                    &[
                        ("path", resolved.display().to_string()),
                        ("kept_at", kept_at.display().to_string()),
                    ],
                );
            }
            Err(error) => return Err(error),
        }
        Ok(DeleteOutcome::NotAsSeen)
    }

    /// The day folders of the trash of the cloud folder `root` that
    /// hold a file whose comparison did not end. A purge of the trash
    /// keeps them until it ends: the file can be a version that goes
    /// back.
    pub(super) fn trash_days_in_use(&self, root: &Path) -> BTreeSet<String> {
        days_of(root, &self.trash_places_in_use(root))
    }

    /// The files in the trash of the cloud folder `root` whose
    /// comparison did not end.
    pub(super) fn trash_places_in_use(&self, root: &Path) -> BTreeSet<PathBuf> {
        let checks = deletion_checks::lock(&self.deletions);
        checks
            .records()
            .filter(|record| self.is_of_the_root(record, root))
            .filter_map(|record| place_of(root, record))
            .collect()
    }

    /// Ends the comparison of each deletion whose end was lost, up to
    /// the budget of one poll, in the cloud root `root` that the poll
    /// read. A changes poll calls it, on a worker.
    pub(super) fn settle_deletion_checks(&self, root: &Path) {
        deletion_checks::settle(&self.deletions, |record| {
            self.end_a_lost_comparison(record, root)
        });
    }

    /// Whether the deletion of `record` was in the cloud folder at
    /// `root`. The provider follows a root whose name got other
    /// capitals, so one folder can have two spellings: when the paths
    /// differ, the identity in the root marker decides.
    fn is_of_the_root(&self, record: &DiskDeletion, root: &Path) -> bool {
        let held = self
            .held_identity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .found
            .clone();
        is_of_the_root(record, root, held.as_deref())
    }

    fn end_a_lost_comparison(
        &self,
        record: &DiskDeletion,
        root: &Path,
    ) -> Result<(), ProviderError> {
        let taken_out = match record {
            DiskDeletion::DeletionCheck(taken_out) => taken_out,
            DiskDeletion::UnlistedCheck(taken) => {
                return self.end_a_lost_removal(record, taken, root);
            }
        };
        if !self.is_of_the_root(record, root) {
            // The file is outside the cloud folder that the profile
            // syncs now, and Vapor writes nothing there.
            deletion_checks::log_left_in_the_trash(
                &taken_out.path,
                "the profile syncs another cloud folder now",
            );
            return Ok(());
        }
        let Some(place) = &taken_out.place else {
            deletion_checks::log_left_in_the_trash(
                &taken_out.path,
                "the daemon stopped before it noted where in the trash the file went",
            );
            return Ok(());
        };
        let failed = |error: io::Error| lost_end_error(root, &taken_out.path, &error);
        let taken = root.join(place);
        match fs::symlink_metadata(&taken) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !holds_the_trash_of_the_deletion(root, taken_out.root_id.as_deref())? {
                    return Err(ProviderError::cloud_root_unavailable(format!(
                        "the folder at {} is not the cloud folder of the deletion of {}; the comparison waits for it",
                        root.display(),
                        taken_out.path
                    )));
                }
                deletion_checks::log_gone_for_good(&taken_out.path);
                return Ok(());
            }
            Err(error) => return Err(failed(error)),
            Ok(_) => {}
        }
        let path = RemotePath::new(&taken_out.path).map_err(|error| {
            ProviderError::permanent(format!("{} is no sync path: {error}", taken_out.path))
        })?;
        if holds_what_was_seen(&taken, &taken_out.seen(&path)) {
            if !taken_out.keep {
                match fs::remove_file(&taken) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(failed(error));
                    }
                    _ => remove_empty_trash_folders(root, &taken),
                }
            }
            return Ok(());
        }
        let resolved = self.resolve_under(&path, root)?;
        self.put_back(&taken, &resolved, When::AfterALostEnd)
            .map_err(failed)?;
        if !taken_out.keep {
            remove_empty_trash_folders(root, &taken);
        }
        Ok(())
    }

    /// The end of a lost comparison for `taken`, an object that no
    /// listing shows: it stays in the trash when it is what the
    /// question named, and else goes back to its name.
    fn end_a_lost_removal(
        &self,
        record: &DiskDeletion,
        taken: &TakenUnlisted,
        root: &Path,
    ) -> Result<(), ProviderError> {
        if !self.is_of_the_root(record, root) {
            deletion_checks::log_left_in_the_trash(
                &taken.path,
                "the profile syncs another cloud folder now",
            );
            return Ok(());
        }
        let Some(place) = &taken.place else {
            deletion_checks::log_left_in_the_trash(
                &taken.path,
                "the daemon stopped before it noted where in the trash the object went",
            );
            return Ok(());
        };
        let failed = |error: io::Error| lost_end_error(root, &taken.path, &error);
        let in_the_trash = match named_in(&root.join(place), &taken.name) {
            Ok(Some(in_the_trash)) => in_the_trash,
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(failed(error)),
            _ => {
                if !holds_the_trash_of_the_deletion(root, taken.root_id.as_deref())? {
                    return Err(ProviderError::cloud_root_unavailable(format!(
                        "the folder at {} is not the cloud folder of the removal of {}; the comparison waits for it",
                        root.display(),
                        taken.path
                    )));
                }
                deletion_checks::log_gone_for_good(&taken.path);
                return Ok(());
            }
        };
        let metadata = fs::symlink_metadata(&in_the_trash).map_err(failed)?;
        let name = in_the_trash.file_name().unwrap_or_default();
        let now = unlisted_object(name, &metadata);
        if now.folder == taken.directory
            && now.size == taken.size
            && now.modified_at_ms == taken.modified_at_ms
        {
            if !taken.keep {
                match vapor_platform::fs_ops::remove_on_one_volume(&in_the_trash) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(failed(error));
                    }
                    _ => remove_empty_trash_folders(root, &in_the_trash),
                }
            }
            return Ok(());
        }
        let folder = RemotePath::new(&taken.folder).map_err(|error| {
            ProviderError::permanent(format!("{} is no sync path: {error}", taken.folder))
        })?;
        let resolved = self.resolve_under(&folder, root)?.join(name);
        self.put_back(&in_the_trash, &resolved, When::AfterALostEnd)
            .map_err(failed)?;
        if !taken.keep {
            remove_empty_trash_folders(root, &in_the_trash);
        }
        Ok(())
    }
}

/// The entry of the folder `holder` whose name has the bytes of
/// `name_hex`, or `None`.
fn named_in(holder: &Path, name_hex: &str) -> io::Result<Option<std::path::PathBuf>> {
    for entry in fs::read_dir(holder)? {
        let entry = entry?;
        if hex_of(entry.file_name().as_encoded_bytes()) == name_hex {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

/// Whether the folder at `root` is the cloud folder that the deletion
/// took its object out of: a folder, with the root marker `root_id`
/// that it had then. A disk that is not mounted can leave an empty
/// folder at its mount point, and the check of the root makes a folder
/// at a path that is gone. Neither holds the object, which is still on
/// the disk.
fn holds_the_trash_of_the_deletion(
    root: &Path,
    root_id: Option<&str>,
) -> Result<bool, ProviderError> {
    if !root.is_dir() {
        return Ok(false);
    }
    let Some(root_id) = root_id else {
        return Ok(true);
    };
    Ok(marker_identity(root)?.as_deref() == Some(root_id))
}

/// What a failed step of the end of a lost comparison means. A cloud
/// folder that is not there, a full volume, and a disk that does not
/// answer in time spend no try of the check.
fn lost_end_error(root: &Path, path: &str, error: &io::Error) -> ProviderError {
    let message = format!("cannot end the comparison of the deletion of {path}: {error}");
    if !root.is_dir() {
        return ProviderError::cloud_root_unavailable(message);
    }
    match error.kind() {
        io::ErrorKind::StorageFull => ProviderError::storage_full(message),
        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            ProviderError::transient(message)
        }
        _ => ProviderError::permanent(message),
    }
}

/// [`FilesystemProvider::trash_places_in_use`] for the records that
/// the engine stored for a profile with no runtime. No provider holds
/// the root, so `identity` is the one in the root marker of `root` now.
/// A record of another provider is none of these.
pub(super) fn trash_places_in_use_of_records(
    root: &Path,
    identity: Option<&str>,
    records: &[String],
) -> BTreeSet<PathBuf> {
    records
        .iter()
        .filter_map(|text| serde_json::from_str::<DiskDeletion>(text).ok())
        .filter(|record| is_of_the_root(record, root, identity))
        .filter_map(|record| place_of(root, &record))
        .collect()
}

/// Whether the deletion of `record` was in the cloud folder at
/// `root`, whose root marker holds `identity`. One folder can have two
/// spellings when its name got other capitals: when the paths differ,
/// the identity decides.
fn is_of_the_root(record: &DiskDeletion, root: &Path, identity: Option<&str>) -> bool {
    let (recorded, root_id) = record.root();
    recorded == root.to_string_lossy() || root_id.is_some_and(|root_id| identity == Some(root_id))
}

/// Where the file of `record` is in the cloud folder `root`, when the
/// record has its place.
fn place_of(root: &Path, record: &DiskDeletion) -> Option<PathBuf> {
    Some(root.join(record.place()?))
}

/// The day folders of the trash of the cloud folder `root` that hold
/// one of `places`.
pub(super) fn days_of(root: &Path, places: &BTreeSet<PathBuf>) -> BTreeSet<String> {
    let trash = cloud_trash_root(root);
    places
        .iter()
        .filter_map(
            |place| match place.strip_prefix(&trash).ok()?.components().next()? {
                Component::Normal(day) => Some(day.to_string_lossy().into_owned()),
                _ => None,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FollowUpChange, Provider};

    struct Cloud {
        _dir: tempfile::TempDir,
        root: PathBuf,
        provider: FilesystemProvider,
        keep: bool,
    }

    /// A provider of the cloud folder `folder` whose feed the test
    /// drives, so that a poll needs no watcher of the host.
    fn provider_on(folder: &Path) -> FilesystemProvider {
        let caps = std::sync::Arc::new(
            vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host(),
        );
        FilesystemProvider::with_manual_feed(folder, caps)
            .expect("provider")
            .0
    }

    fn cloud(keep: bool) -> Cloud {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let folder = dir.path().join("cloud");
        fs::create_dir_all(&folder).expect("cloud folder");
        // The engine adopts each cloud folder at its first contact.
        crate::root_marker::adopt(&folder, "device-test", SystemTime::now()).expect("adopt");
        let provider = provider_on(&folder);
        if keep {
            provider.set_deleted_retention(Some(Duration::from_secs(30 * 86_400)));
        }
        let root = vapor_shared::paths::canonicalize(&folder).expect("root");
        Cloud {
            _dir: dir,
            root,
            provider,
            keep,
        }
    }

    fn remote(path: &str) -> RemotePath {
        RemotePath::new(path).expect("path")
    }

    /// Writes `bytes` to `path` with a modification time `seconds`
    /// after the epoch, so that two writes of one size differ.
    fn write(cloud: &Cloud, path: &str, bytes: &[u8], seconds: u64) {
        let file = cloud.root.join(path);
        fs::write(&file, bytes).expect("write");
        fs::File::options()
            .write(true)
            .open(&file)
            .expect("open")
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
            .expect("a time");
    }

    fn seen(cloud: &Cloud, path: &str) -> RemoteEntry {
        cloud
            .provider
            .stat(&remote(path))
            .expect("stat")
            .expect("a file")
    }

    /// The records that the daemon holds after it stored what
    /// `provider` reported.
    fn records_left(provider: &FilesystemProvider) -> Vec<String> {
        let mut held = Vec::new();
        for change in provider.take_follow_up_changes() {
            match change {
                FollowUpChange::Started(record) => held.push(record),
                FollowUpChange::Finished(record) => held.retain(|kept| kept != &record),
            }
        }
        held
    }

    /// Takes the file at `path` out to the trash as a compared deletion
    /// does, and stops before the comparison, as a daemon that stops
    /// there does. The answer is the record that it left.
    fn take_out_and_stop(cloud: &Cloud, path: &str, seen: &RemoteEntry) -> String {
        take_out_on_and_stop(cloud, path, seen, SystemTime::now())
    }

    /// [`take_out_and_stop`] into the day of the trash of `day`.
    fn take_out_on_and_stop(
        cloud: &Cloud,
        path: &str,
        seen: &RemoteEntry,
        day: SystemTime,
    ) -> String {
        let mut check = cloud
            .provider
            .open_deletion_check(&cloud.root, &remote(path), seen, cloud.keep)
            .expect("open");
        let taken = cloud
            .provider
            .move_to_trash(&cloud.root, &cloud.root.join(path), day)
            .expect("taken out");
        FilesystemProvider::note_the_place(&mut check, &cloud.root, &taken);
        drop(check);
        let mut records = records_left(&cloud.provider);
        assert_eq!(records.len(), 1, "the deletion leaves one record");
        records.remove(0)
    }

    /// `record` with the cloud folder `root` and the identity
    /// `root_id` in place of its own.
    fn with_root(record: &str, root: &str, root_id: Option<&str>) -> String {
        let mut json: serde_json::Value = serde_json::from_str(record).expect("a record");
        let taken_out = json["deletionCheck"].as_object_mut().expect("a check");
        taken_out.insert("root".into(), root.into());
        match root_id {
            Some(root_id) => taken_out.insert("rootId".into(), root_id.into()),
            None => taken_out.remove("rootId"),
        };
        json.to_string()
    }

    fn poll(provider: &FilesystemProvider) {
        provider.poll_changes(None, 100).expect("poll");
    }

    /// The files of the trash, by their content.
    fn in_the_trash(cloud: &Cloud) -> Vec<Vec<u8>> {
        fn walk(folder: &Path, found: &mut Vec<Vec<u8>>) {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                if entry.path().is_dir() {
                    walk(&entry.path(), found);
                } else {
                    found.push(fs::read(entry.path()).expect("a file"));
                }
            }
        }
        let mut found = Vec::new();
        walk(&super::super::cloud_trash_root(&cloud.root), &mut found);
        found
    }

    fn copies_of(cloud: &Cloud, stem: &str) -> Vec<Vec<u8>> {
        fs::read_dir(&cloud.root)
            .expect("listing")
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{stem}~conflict-replaced-"))
            })
            .map(|entry| fs::read(entry.path()).expect("a copy"))
            .collect()
    }

    /// The object `name` of the folder `folder`, as a question names it.
    #[cfg(unix)]
    fn named(cloud: &Cloud, folder: &str, name: &str) -> crate::UnlistedObject {
        let place = cloud.root.join(folder).join(name);
        unlisted_object(
            std::ffi::OsStr::new(name),
            &fs::symlink_metadata(place).expect("an object"),
        )
    }

    /// Takes the object `name` of the folder `folder` out to the trash
    /// as the answer to a question that named `named` does, and stops
    /// before the comparison. The answer is the record that it left.
    #[cfg(unix)]
    fn take_unlisted_out_and_stop(
        cloud: &Cloud,
        folder: &str,
        name: &str,
        named: &crate::UnlistedObject,
    ) -> String {
        let mut check = cloud
            .provider
            .open_unlisted_check(&cloud.root, &remote(folder), named, cloud.keep)
            .expect("open");
        let taken = cloud
            .provider
            .move_to_trash(
                &cloud.root,
                &cloud.root.join(folder).join(name),
                SystemTime::now(),
            )
            .expect("taken out");
        FilesystemProvider::note_the_place(&mut check, &cloud.root, &taken);
        drop(check);
        let mut records = records_left(&cloud.provider);
        assert_eq!(records.len(), 1, "the removal leaves one record");
        records.remove(0)
    }

    #[cfg(unix)]
    #[test]
    fn a_removed_object_that_is_not_the_one_named_goes_back_at_the_next_daemon() {
        for keep in [true, false] {
            let cloud = cloud(keep);
            fs::create_dir_all(cloud.root.join("docs")).expect("folder");
            write(&cloud, "docs/a\\b", b"one", 1_000);
            let asked = named(&cloud, "docs", "a\\b");
            write(&cloud, "docs/a\\b", b"two", 2_000);
            let record = take_unlisted_out_and_stop(&cloud, "docs", "a\\b", &asked);
            assert!(!cloud.root.join("docs/a\\b").exists());

            let next = provider_on(&cloud.root);
            if keep {
                next.set_deleted_retention(Some(Duration::from_secs(30 * 86_400)));
            }
            assert_eq!(
                next.resume_follow_ups(vec![record.clone()]),
                Vec::<String>::new()
            );
            poll(&next);

            assert_eq!(
                fs::read(cloud.root.join("docs/a\\b")).expect("back"),
                b"two",
                "keep {keep}"
            );
            assert_eq!(in_the_trash(&cloud), Vec::<Vec<u8>>::new(), "keep {keep}");
            assert_eq!(
                next.take_follow_up_changes(),
                vec![FollowUpChange::Finished(record)]
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_object_that_was_named_stays_in_the_trash_and_leaves_with_the_trash_off() {
        for keep in [true, false] {
            let cloud = cloud(keep);
            fs::create_dir_all(cloud.root.join("docs")).expect("folder");
            write(&cloud, "docs/a\\b", b"one", 1_000);
            let asked = named(&cloud, "docs", "a\\b");
            let record = take_unlisted_out_and_stop(&cloud, "docs", "a\\b", &asked);

            poll(&cloud.provider);

            assert!(!cloud.root.join("docs/a\\b").exists());
            let kept = if keep {
                vec![b"one".to_vec()]
            } else {
                Vec::new()
            };
            assert_eq!(in_the_trash(&cloud), kept, "keep {keep}");
            assert_eq!(
                cloud.provider.take_follow_up_changes(),
                vec![FollowUpChange::Finished(record)]
            );
        }
    }

    #[test]
    fn a_file_that_is_not_the_one_compared_goes_back_at_the_next_poll() {
        let cloud = cloud(true);
        write(&cloud, "a.txt", b"one", 1_000);
        let look = seen(&cloud, "a.txt");
        write(&cloud, "a.txt", b"two", 2_000);
        let record = take_out_and_stop(&cloud, "a.txt", &look);
        assert!(!cloud.root.join("a.txt").exists());

        poll(&cloud.provider);

        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"two");
        assert_eq!(
            cloud.provider.take_follow_up_changes(),
            vec![FollowUpChange::Finished(record)]
        );
    }

    #[test]
    fn a_record_that_a_stop_left_is_ended_by_the_next_daemon() {
        let cloud = cloud(true);
        write(&cloud, "a.txt", b"one", 1_000);
        let look = seen(&cloud, "a.txt");
        write(&cloud, "a.txt", b"two", 2_000);
        let record = take_out_and_stop(&cloud, "a.txt", &look);

        let next = provider_on(&cloud.root);
        assert_eq!(
            next.resume_follow_ups(vec![record.clone()]),
            Vec::<String>::new()
        );
        poll(&next);

        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"two");
        assert_eq!(
            next.take_follow_up_changes(),
            vec![FollowUpChange::Finished(record)]
        );
    }

    #[test]
    fn a_newer_file_under_the_name_makes_the_version_a_copy_next_to_it() {
        for keep in [true, false] {
            let cloud = cloud(keep);
            write(&cloud, "a.txt", b"one", 1_000);
            let look = seen(&cloud, "a.txt");
            write(&cloud, "a.txt", b"two", 2_000);
            take_out_and_stop(&cloud, "a.txt", &look);
            write(&cloud, "a.txt", b"newer", 3_000);

            poll(&cloud.provider);

            assert_eq!(fs::read(cloud.root.join("a.txt")).expect("name"), b"newer");
            assert_eq!(copies_of(&cloud, "a"), vec![b"two".to_vec()], "keep {keep}");
            assert_eq!(in_the_trash(&cloud), Vec::<Vec<u8>>::new(), "keep {keep}");
        }
    }

    #[test]
    fn the_file_that_was_compared_stays_in_the_trash_and_leaves_with_the_trash_off() {
        for keep in [true, false] {
            let cloud = cloud(keep);
            write(&cloud, "a.txt", b"one", 1_000);
            let look = seen(&cloud, "a.txt");
            let record = take_out_and_stop(&cloud, "a.txt", &look);

            poll(&cloud.provider);

            assert!(!cloud.root.join("a.txt").exists());
            let kept = if keep {
                vec![b"one".to_vec()]
            } else {
                Vec::new()
            };
            assert_eq!(in_the_trash(&cloud), kept, "keep {keep}");
            assert_eq!(
                cloud.provider.take_follow_up_changes(),
                vec![FollowUpChange::Finished(record)]
            );
        }
    }

    #[test]
    fn a_record_ends_when_its_file_left_the_trash_or_its_cloud_folder_is_another() {
        let cloud = cloud(true);
        write(&cloud, "a.txt", b"one", 1_000);
        let look = seen(&cloud, "a.txt");
        write(&cloud, "a.txt", b"two", 2_000);
        let record = take_out_and_stop(&cloud, "a.txt", &look);

        // A record of another cloud folder moves nothing: one with
        // another identity, and one that has none.
        for root_id in [Some("another-identity"), None] {
            let elsewhere = with_root(&record, "/another/cloud", root_id);
            let next = provider_on(&cloud.root);
            assert_eq!(
                next.resume_follow_ups(vec![elsewhere.clone()]),
                Vec::<String>::new()
            );
            poll(&next);
            assert!(!cloud.root.join("a.txt").exists(), "{root_id:?}");
            assert_eq!(in_the_trash(&cloud), vec![b"two".to_vec()], "{root_id:?}");
            assert_eq!(
                next.take_follow_up_changes(),
                vec![FollowUpChange::Finished(elsewhere)]
            );
        }

        // The user emptied the trash.
        fs::remove_dir_all(super::super::cloud_trash_root(&cloud.root)).expect("emptied");
        poll(&cloud.provider);
        assert!(!cloud.root.join("a.txt").exists());
        assert_eq!(
            cloud.provider.take_follow_up_changes(),
            vec![FollowUpChange::Finished(record)]
        );
    }

    #[test]
    fn a_record_of_the_cloud_folder_under_another_spelling_is_ended_in_it() {
        let cloud = cloud(true);
        write(&cloud, "a.txt", b"one", 1_000);
        let look = seen(&cloud, "a.txt");
        write(&cloud, "a.txt", b"two", 2_000);
        let three_days_ago = SystemTime::now() - Duration::from_secs(3 * 86_400);
        let record = take_out_on_and_stop(&cloud, "a.txt", &look, three_days_ago);
        let json: serde_json::Value = serde_json::from_str(&record).expect("a record");
        let root_id = json["deletionCheck"]["rootId"]
            .as_str()
            .expect("the identity of the cloud folder");
        // The name of the cloud folder got other capitals since.
        let respelled = with_root(
            &record,
            &cloud.root.with_file_name("CLOUD").to_string_lossy(),
            Some(root_id),
        );

        let next = provider_on(&cloud.root);
        next.set_deleted_retention(Some(Duration::from_secs(86_400)));
        assert_eq!(
            next.resume_follow_ups(vec![respelled.clone()]),
            Vec::<String>::new()
        );
        // The day of the record is past the retention, and stays.
        assert_eq!(next.purge_trash(SystemTime::now()), 0);
        poll(&next);

        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"two");
        assert_eq!(
            next.take_follow_up_changes(),
            vec![FollowUpChange::Finished(respelled)]
        );
    }

    #[test]
    fn a_purge_of_the_trash_keeps_each_file_whose_comparison_did_not_end() {
        let cloud = cloud(true);
        cloud
            .provider
            .set_deleted_retention(Some(Duration::from_secs(86_400)));
        let three_days_ago = SystemTime::now() - Duration::from_secs(3 * 86_400);
        // More files than one poll ends.
        let names: Vec<String> = (0..=deletion_checks::PER_POLL)
            .map(|number| format!("f{number}.txt"))
            .collect();
        for name in &names {
            write(&cloud, name, b"one", 1_000);
            let look = seen(&cloud, name);
            write(&cloud, name, b"two", 2_000);
            take_out_on_and_stop(&cloud, name, &look, three_days_ago);
        }

        // The first poll ends all the comparisons but one, whose file
        // is still in the day.
        poll(&cloud.provider);
        assert_eq!(cloud.provider.purge_trash(SystemTime::now()), 0);
        poll(&cloud.provider);

        for name in &names {
            assert_eq!(fs::read(cloud.root.join(name)).expect(name), b"two");
        }
    }

    #[test]
    fn a_cloud_folder_that_is_not_there_keeps_the_record_and_spends_no_try() {
        let cloud = cloud(true);
        write(&cloud, "a.txt", b"one", 1_000);
        let look = seen(&cloud, "a.txt");
        write(&cloud, "a.txt", b"two", 2_000);
        let record = take_out_and_stop(&cloud, "a.txt", &look);

        // The disk of the cloud folder is not mounted.
        let away = cloud.root.with_file_name("away");
        fs::rename(&cloud.root, &away).expect("away");
        for _ in 0..25 {
            let _ = cloud.provider.poll_changes(None, 100);
        }
        // An empty folder stays at its mount point, or the check of
        // the root makes one.
        fs::create_dir(&cloud.root).expect("an empty folder");
        for _ in 0..25 {
            let _ = cloud.provider.poll_changes(None, 100);
        }
        assert_eq!(cloud.provider.take_follow_up_changes(), Vec::new());

        fs::remove_dir(&cloud.root).expect("no folder");
        fs::rename(&away, &cloud.root).expect("back");
        poll(&cloud.provider);
        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"two");
        assert_eq!(
            cloud.provider.take_follow_up_changes(),
            vec![FollowUpChange::Finished(record)]
        );
    }

    #[test]
    fn a_failure_of_the_end_spends_a_try_only_when_the_cloud_folder_can_answer() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let kind_of = |root: &Path, kind: io::ErrorKind| {
            lost_end_error(root, "a.txt", &io::Error::from(kind)).kind
        };
        let root = dir.path();
        assert_eq!(
            kind_of(root, io::ErrorKind::StorageFull),
            vapor_shared::ProviderErrorKind::StorageFull
        );
        for kind in [
            io::ErrorKind::Interrupted,
            io::ErrorKind::TimedOut,
            io::ErrorKind::WouldBlock,
        ] {
            assert_eq!(
                kind_of(root, kind),
                vapor_shared::ProviderErrorKind::Transient,
                "{kind:?}"
            );
        }
        assert_eq!(
            kind_of(root, io::ErrorKind::PermissionDenied),
            vapor_shared::ProviderErrorKind::Permanent
        );
        assert_eq!(
            kind_of(&root.join("not-there"), io::ErrorKind::PermissionDenied),
            vapor_shared::ProviderErrorKind::CloudRootUnavailable
        );
    }

    #[test]
    fn a_deletion_that_ends_leaves_no_record_and_a_mirror_writes_none() {
        let cloud = cloud(true);
        write(&cloud, "a.txt", b"one", 1_000);
        let look = seen(&cloud, "a.txt");
        write(&cloud, "a.txt", b"two", 2_000);
        assert_eq!(
            cloud
                .provider
                .delete(&remote("a.txt"), "op-1", Some(&look))
                .expect("delete"),
            DeleteOutcome::NotAsSeen
        );
        assert_eq!(records_left(&cloud.provider), Vec::<String>::new());

        assert_eq!(
            cloud
                .provider
                .delete(&remote("a.txt"), "op-2", None)
                .expect("delete"),
            DeleteOutcome::Removed
        );
        assert_eq!(cloud.provider.take_follow_up_changes(), Vec::new());
    }
}
